//! Feed validity read from the live stream's envelopes: messages lost on the
//! way here, publisher session changes, and the recorder book snapshots a
//! seeded feed drops.

use super::*;

/// Watches every feed's publisher sequence for messages lost between the
/// recorder and here.
///
/// Each recorder numbers its envelopes per instrument from zero, one up per
/// envelope, so a jump means Core NATS dropped something: best effort, with no
/// redelivery. The book is then missing an update and nothing resyncs it, so
/// the feed is held invalid for `FEED_GAP_HOLD_NS` rather than quoted against.
/// Holding rather than waiting for a repair is the point: most gaps are one
/// message in a busy book, which later updates to the same levels supersede,
/// and a book still wrong after the hold shows up as crossed or stale.
///
/// This is venue-agnostic: every recorder numbers its envelopes the same way,
/// so one tracker covers every feed a strategy reads.
///
/// A publisher session that changes is a recorder that restarted, which starts
/// its numbering again from zero, or the proposed channel replacing a book it
/// got wrong. That restarts the tracking, and the feed re-seeds from the new
/// session's first book snapshot (see [`without_seeded_recorder_snapshots`]).
/// Until that snapshot is applied the feed is held invalid, as for a gap: its
/// book followed a stream that has ended, and a new session is also what a
/// forged envelope would claim to swap in a whole book, so the change cancels
/// open orders and is logged rather than passing silently.
#[derive(Debug, Default)]
pub(super) struct FeedSequences {
    pub(super) feeds: BTreeMap<InstrumentId, FeedSequence>,
    /// Feeds whose publisher session changed, until the new session's first
    /// book snapshot re-seeds them.
    pub(super) reseeding: BTreeSet<InstrumentId>,
    /// Set when a hold is released, until the loop runs the strategy cycle
    /// that prices against the feed again.
    pub(super) release_cycle_due: bool,
}

#[derive(Debug)]
pub(super) struct FeedSequence {
    pub(super) session: Option<String>,
    pub(super) last_sequence: u64,
    /// When the hold a gap put on this feed runs out, while it is held.
    pub(super) hold_until_ns: Option<u64>,
    /// Whether a session change holds this feed until it re-seeds.
    pub(super) held_for_reseed: bool,
}

impl FeedSequences {
    /// Account for `envelope` on its own feed, holding it invalid when its
    /// sequence skipped. `None` when nothing changed, which is the case for
    /// every envelope that follows the last one.
    pub(super) fn observe(
        &mut self,
        market_data: &mut MarketDataEngine,
        envelope: &EnvelopeMeta,
        now_ns: u64,
    ) -> Option<FeedHold> {
        // Every envelope passes through here, so nothing allocates until a
        // gap is actually found.
        let sequence = envelope.publisher_sequence?;
        let session = envelope.publisher_session_id.as_deref();
        let instrument = &envelope.instrument;
        let Some(tracked) = self.feeds.get_mut(instrument) else {
            // Nothing to compare the first envelope against.
            self.feeds.insert(
                instrument.clone(),
                FeedSequence {
                    session: session.map(str::to_owned),
                    last_sequence: sequence,
                    hold_until_ns: None,
                    held_for_reseed: false,
                },
            );
            return None;
        };
        let restarted = tracked.session.as_deref() != session;
        let last_sequence = tracked.last_sequence;
        let mut previous_session = None;
        if restarted {
            previous_session = std::mem::replace(&mut tracked.session, session.map(str::to_owned));
            self.reseeding.insert(instrument.clone());
        }
        // A repeat or a reordering leaves the furthest sequence standing; a
        // restart starts again from wherever the new session has got to.
        tracked.last_sequence = match restarted {
            true => sequence,
            false => last_sequence.max(sequence),
        };
        // A new session numbers from zero, so one whose first envelope here is
        // later lost the ones before it: for the proposed channel's resync,
        // the very snapshot that re-seeds the feed.
        let (missing, from) = match restarted {
            true => (sequence, None),
            false if sequence <= last_sequence => return None,
            false => (sequence - last_sequence - 1, Some(last_sequence)),
        };
        if missing == 0 && !restarted {
            return None;
        }
        // An instrument the strategy does not read has no feed to hold.
        if !market_data.feeds.contains_key(instrument) {
            return None;
        }
        market_data.set_feed_gapped(instrument, true);
        let reseed_clause = match restarted {
            true => {
                tracked.held_for_reseed = true;
                " and until a book snapshot from the new session re-seeds it"
            }
            false => "",
        };
        if missing == 0 {
            return Some(FeedHold {
                message: format!(
                    "feed {instrument} began publisher_session_id {}{}; cancelling open \
                     orders and holding until a book snapshot from the new session \
                     re-seeds it",
                    session.unwrap_or("none"),
                    previous_session
                        .as_deref()
                        .map_or(String::new(), |previous| format!(" (was {previous})")),
                ),
                holds: true,
                trigger: ActionTriggerType::FeedGap,
            });
        }
        // Every gap is reported, including one that lands while the feed is
        // already held: it is its own loss, and it pushes the hold out.
        tracked.hold_until_ns = Some(now_ns.saturating_add(FEED_GAP_HOLD_NS));
        Some(FeedHold {
            message: format!(
                "feed {instrument} lost {missing} message{}: publisher_sequence {} \
                 {sequence}{}; cancelling open orders and holding for {}s{reseed_clause}",
                if missing == 1 { "" } else { "s" },
                match from {
                    Some(last) => format!("went from {last} to"),
                    None => "began a new session at".to_owned(),
                },
                session_clause(session),
                FEED_GAP_HOLD_NS / 1_000_000_000
            ),
            holds: true,
            trigger: ActionTriggerType::FeedGap,
        })
    }

    /// Release every feed a session change held whose new session's book
    /// snapshot [`without_seeded_recorder_snapshots`] has just let through,
    /// before the packet carrying it is applied, so the cycle that packet
    /// runs prices against the re-seeded book. A feed still inside a gap's
    /// timed hold stays held until that runs out. Only called while some feed
    /// is re-seeding.
    pub(super) fn release_reseeded(&mut self, market_data: &mut MarketDataEngine) -> Vec<FeedHold> {
        let mut released = Vec::new();
        for (instrument, tracked) in &mut self.feeds {
            if !tracked.held_for_reseed || self.reseeding.contains(instrument) {
                continue;
            }
            tracked.held_for_reseed = false;
            if tracked.hold_until_ns.is_some() || !market_data.set_feed_gapped(instrument, false) {
                continue;
            }
            released.push(FeedHold {
                message: format!(
                    "feed {instrument} re-seeded from publisher_session_id {}'s book \
                     snapshot; valid again",
                    tracked.session.as_deref().unwrap_or("none")
                ),
                holds: false,
                trigger: ActionTriggerType::FeedGap,
            });
        }
        released
    }

    /// When the next hold runs out, so the loop wakes for it.
    pub(super) fn next_hold_expiry_ns(&self) -> Option<u64> {
        self.feeds
            .values()
            .filter_map(|tracked| tracked.hold_until_ns)
            .min()
    }

    /// Release every feed whose hold has run out. Driven by the live loop's
    /// own clock rather than by arriving data, so a feed that went quiet right
    /// after its gap is still released on time.
    pub(super) fn release_expired(
        &mut self,
        market_data: &mut MarketDataEngine,
        now_ns: u64,
    ) -> Vec<FeedHold> {
        let mut released = Vec::new();
        for (instrument, tracked) in &mut self.feeds {
            if tracked.hold_until_ns.is_none_or(|until| now_ns < until) {
                continue;
            }
            tracked.hold_until_ns = None;
            // A session change still waiting for its snapshot keeps holding.
            if tracked.held_for_reseed || !market_data.set_feed_gapped(instrument, false) {
                continue;
            }
            self.release_cycle_due = true;
            released.push(FeedHold {
                message: format!(
                    "feed {instrument} valid again after its {}s hold for lost messages",
                    FEED_GAP_HOLD_NS / 1_000_000_000
                ),
                holds: false,
                trigger: ActionTriggerType::FeedGap,
            });
        }
        released
    }
}

/// Drop recorders' book snapshots for feeds that are already seeded; `None` if
/// nothing is left. An order-by-order recorder publishes a book snapshot every
/// minute; a live strategy seeds from the first and then follows incremental
/// updates only, since re-applying each one is a blind resync and recovering
/// from missed messages belongs with detecting them, which the live loop does
/// not do yet. Venue snapshots (Binance sends every book update as one) are
/// always applied.
///
/// The exception is a feed in `reseeding`, whose publisher session changed:
/// its book followed a stream that has ended, so the new session's first
/// recorder book snapshot replaces it. A recorder that restarted lost what
/// arrived while it was down, and the proposed channel starts a new session
/// to replace a book an abandoned proposal changed. A venue snapshot, always
/// applied, re-seeds such a feed too. Either ends its `reseeding`, and
/// [`FeedSequences::release_reseeded`] then releases the hold the session
/// change put on it.
pub(super) fn without_seeded_recorder_snapshots(
    packet: MarketDataPacket,
    market_data: &MarketDataEngine,
    reseeding: &mut BTreeSet<InstrumentId>,
) -> Option<MarketDataPacket> {
    // Every envelope's updates pass through here, so nothing allocates unless
    // the packet holds a recorder book snapshot, or a book snapshot while a
    // feed is re-seeding, which only follows a publisher session change.
    if !packet
        .updates()
        .iter()
        .any(|update| update.is_recorder_book_snapshot())
        && (reseeding.is_empty()
            || !packet
                .updates()
                .iter()
                .any(|update| update.as_book_snapshot().is_some()))
    {
        return Some(packet);
    }
    let mut reseeded = Vec::new();
    let mut kept = Vec::with_capacity(packet.updates().len());
    for update in packet.into_updates() {
        if update.as_book_snapshot().is_some() {
            let instrument = update.instrument();
            if reseeding.contains(instrument) {
                reseeded.push(instrument.clone());
            } else if update.is_recorder_book_snapshot() && market_data.feed_is_valid(instrument) {
                continue;
            }
        }
        kept.push(update);
    }
    for instrument in reseeded {
        reseeding.remove(&instrument);
    }
    (!kept.is_empty()).then(|| MarketDataPacket::new(kept))
}
