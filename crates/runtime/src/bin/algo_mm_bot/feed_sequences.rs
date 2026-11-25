//! Feed validity read from the live stream's envelopes: messages lost on the
//! way here, publisher session changes, and the recorder book snapshots a
//! seeded feed drops.

use super::*;
use algo_mm_engine::MarketDataUpdate;

/// How long a session change holds a feed waiting for the new session's book
/// snapshot, on a venue that sends a whole book only when it is subscribed
/// to (Coinbase, OKX, Lighter, and any venue without a variant), before it
/// falls back to releasing it as a gap's hold would. That snapshot comes
/// well inside it, so it only runs out when the one snapshot was lost on the
/// way. The same 10 s as a gap: what a lost snapshot leaves a level book is
/// what lost messages leave it, and the level updates that follow repair it
/// the same way.
pub(super) const SESSION_RESEED_TIMEOUT_NS: u64 = FEED_GAP_HOLD_NS;

/// The same for a feed that gets a whole book at least every minute
/// (`SourceExchange::instrument_gets_minute_books`): order-by-order
/// recorders, which publish a snapshot as they start and then at each minute
/// boundary (`onchain/engine.rs`), and Binance, Kraken, and Bybit's minute
/// images. An order-keyed book is repaired by nothing else, so releasing
/// before the next one would quote a book known to be wrong for up to a
/// minute. It waits through two minute boundaries, covering one lost
/// snapshot (a new session can begin just after a boundary, and the next one
/// can be lost), plus 10 s for a recorder's lag behind its source. Past that
/// the recorder is not publishing snapshots at all, and the error says so.
pub(super) const MINUTE_BOOK_RESEED_TIMEOUT_NS: u64 = 130_000_000_000;

/// How long a session change on `instrument`'s feed waits for its snapshot.
fn reseed_timeout_ns(instrument: &InstrumentId) -> u64 {
    match SourceExchange::instrument_gets_minute_books(instrument) {
        true => MINUTE_BOOK_RESEED_TIMEOUT_NS,
        false => SESSION_RESEED_TIMEOUT_NS,
    }
}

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
/// Until that snapshot is applied, or its timeout passes (`reseed_timeout_ns`), the
/// feed is held invalid, as for a gap: its book followed a stream that has
/// ended, and a new session is also what a forged envelope would claim to
/// swap in a whole book, so the change cancels open orders and is logged
/// rather than passing silently.
#[derive(Debug, Default)]
pub(super) struct FeedSequences {
    pub(super) feeds: BTreeMap<InstrumentId, FeedSequence>,
    /// Feeds the strategy reads whose publisher session changed, until a
    /// book snapshot re-seeds them.
    pub(super) reseeding: BTreeSet<InstrumentId>,
    /// Feeds [`without_seeded_recorder_snapshots`] just let a re-seeding
    /// snapshot through for, for [`Self::release_reseeded`].
    pub(super) reseeded: Vec<InstrumentId>,
    /// Error lines to log, drained by [`report_feed_errors`].
    pub(super) errors: Vec<String>,
    /// Feeds already reported for a venue book snapshot they cannot have.
    unexpected_snapshots: BTreeSet<InstrumentId>,
    /// A packet whose every update [`without_seeded_recorder_snapshots`]
    /// dropped, the first being its recorder's snapshot of a seeded feed:
    /// what the feed's age check reads instead. Taken by
    /// [`Self::take_dropped_for_age`] after every packet.
    dropped_for_age: Option<MarketDataPacket>,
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
    /// While a session change holds this feed for its new session's book
    /// snapshot: when it stops waiting (`reseed_timeout_ns`).
    pub(super) reseed_deadline_ns: Option<u64>,
}

impl FeedSequences {
    /// Account for `envelope` on its own feed, holding it invalid when its
    /// sequence skipped or its session changed. `None` when nothing changed,
    /// which is the case for every envelope that follows the last one.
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
                    reseed_deadline_ns: None,
                },
            );
            return None;
        };
        let restarted = tracked.session.as_deref() != session;
        let last_sequence = tracked.last_sequence;
        let mut previous_session = None;
        if restarted {
            previous_session = std::mem::replace(&mut tracked.session, session.map(str::to_owned));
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
        // An instrument the strategy does not read has no feed to hold or
        // re-seed.
        let seeded = market_data
            .feeds
            .get(instrument)
            .map(|feed| feed.is_valid())?;
        // A feed not yet seeded already holds the strategy and has no book to
        // distrust: it waits for the new session's snapshot like any other,
        // with no hold of its own and nothing to cancel.
        if restarted && missing == 0 && !seeded {
            self.reseeding.insert(instrument.clone());
            tracked.reseed_deadline_ns = Some(now_ns.saturating_add(reseed_timeout_ns(instrument)));
            return None;
        }
        market_data.set_feed_gapped(instrument, true);
        let reseed_clause = match restarted {
            true => {
                self.reseeding.insert(instrument.clone());
                tracked.reseed_deadline_ns =
                    Some(now_ns.saturating_add(reseed_timeout_ns(instrument)));
                " and until a book snapshot from the new session re-seeds it"
            }
            false => "",
        };
        if missing == 0 {
            return Some(FeedHold {
                message: format!(
                    "feed {instrument} began publisher_session_id {}{}; cancelling open \
                     orders and holding until a book snapshot from the new session \
                     re-seeds it (at most {}s)",
                    session.unwrap_or("none"),
                    previous_session
                        .as_deref()
                        .map_or(String::new(), |previous| format!(" (was {previous})")),
                    reseed_timeout_ns(instrument) / 1_000_000_000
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

    /// Release the feeds whose new session's book snapshot
    /// [`without_seeded_recorder_snapshots`] has just let through, before the
    /// packet carrying it is applied, so the cycle that packet runs prices
    /// against the re-seeded book. A feed still inside a gap's timed hold
    /// stays held until that runs out. Touches only those feeds, and the
    /// loop calls it only when there are some.
    pub(super) fn release_reseeded(&mut self, market_data: &mut MarketDataEngine) -> Vec<FeedHold> {
        let mut released = Vec::new();
        for instrument in std::mem::take(&mut self.reseeded) {
            let Some(tracked) = self.feeds.get_mut(&instrument) else {
                continue;
            };
            if tracked.reseed_deadline_ns.take().is_none()
                || tracked.hold_until_ns.is_some()
                || !market_data.set_feed_gapped(&instrument, false)
            {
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

    /// When the next hold runs out, a gap's or a session change's, so the
    /// loop wakes for it.
    pub(super) fn next_hold_expiry_ns(&self) -> Option<u64> {
        self.feeds
            .values()
            .flat_map(|tracked| [tracked.hold_until_ns, tracked.reseed_deadline_ns])
            .flatten()
            .min()
    }

    /// Release every feed whose hold has run out. Driven by the live loop's
    /// own clock rather than by arriving data, so a feed that went quiet right
    /// after its gap is still released on time. A session change whose book
    /// snapshot never came falls back to this too, logged as an error, and
    /// stops re-seeding: the feed then prices on its old book and the new
    /// session's updates, as after a gap, and a snapshot that comes later is
    /// treated as any other on a seeded feed (a recorder's is dropped), never
    /// as a re-seed that would replace the book with no hold.
    pub(super) fn release_expired(
        &mut self,
        market_data: &mut MarketDataEngine,
        now_ns: u64,
    ) -> Vec<FeedHold> {
        let mut released = Vec::new();
        for (instrument, tracked) in &mut self.feeds {
            let gap_ran_out = tracked.hold_until_ns.is_some_and(|until| now_ns >= until);
            let reseed_ran_out = tracked
                .reseed_deadline_ns
                .is_some_and(|until| now_ns >= until);
            if !gap_ran_out && !reseed_ran_out {
                continue;
            }
            if gap_ran_out {
                tracked.hold_until_ns = None;
            }
            if reseed_ran_out {
                tracked.reseed_deadline_ns = None;
                self.reseeding.remove(instrument);
            }
            let still_held =
                tracked.hold_until_ns.is_some() || tracked.reseed_deadline_ns.is_some();
            let released_now = !still_held && market_data.set_feed_gapped(instrument, false);
            if reseed_ran_out {
                let after = match (released_now, still_held) {
                    (true, _) => ", so it prices on its old book and the new session's updates",
                    (false, true) => "; it stays held for lost messages",
                    (false, false) => "",
                };
                self.errors.push(format!(
                    "feed {instrument} got no book snapshot from publisher_session_id {} \
                     within {}s of its session change; no longer waiting for one{after}",
                    tracked.session.as_deref().unwrap_or("none"),
                    reseed_timeout_ns(instrument) / 1_000_000_000
                ));
            }
            if !released_now {
                continue;
            }
            self.release_cycle_due = true;
            released.push(FeedHold {
                message: match reseed_ran_out {
                    true => format!(
                        "feed {instrument} valid again after {}s without a book snapshot \
                         from its new publisher session",
                        reseed_timeout_ns(instrument) / 1_000_000_000
                    ),
                    false => format!(
                        "feed {instrument} valid again after its {}s hold for lost messages",
                        FEED_GAP_HOLD_NS / 1_000_000_000
                    ),
                },
                holds: false,
                trigger: ActionTriggerType::FeedGap,
            });
        }
        released
    }
}

/// Print and write to the strategy log, as errors, what [`FeedSequences`]
/// found that holds nothing: a re-seed it gave up waiting for, or a book
/// snapshot it dropped. Free when there is none.
/// Whether there were any.
pub(super) fn report_feed_errors(
    sequences: &mut FeedSequences,
    label: &str,
    strategy_log: &mut strategy_control::StrategyLog,
    status_dirty: &mut bool,
    now_ns: u64,
) -> bool {
    if sequences.errors.is_empty() {
        return false;
    }
    for message in sequences.errors.drain(..) {
        println!("{label} {message}");
        strategy_log.error(now_ns, message);
    }
    *status_dirty = true;
    true
}

impl FeedSequences {
    /// What the age check reads for a packet the snapshot filter dropped
    /// whole: its recorder's snapshot, which says how old the feed's data is
    /// though the book does not need it. `None` for every other packet, and
    /// for one dropped as a snapshot not from its recorder, which says
    /// nothing true about the feed's age.
    pub(super) fn take_dropped_for_age(&mut self) -> Option<MarketDataPacket> {
        self.dropped_for_age.take()
    }
}

/// Drop recorders' book snapshots for feeds that are already seeded; `None` if
/// nothing is left. An order-by-order recorder publishes a book snapshot every
/// minute; a live strategy seeds from the first and then follows incremental
/// updates only, since re-applying each one is a blind resync and recovering
/// from missed messages belongs with detecting them, which the live loop does
/// not do yet. Venue snapshots (whole books Binance's images, Hyperliquid,
/// and others send) are applied.
///
/// The exception is a feed in `reseeding`, whose publisher session changed:
/// its book followed a stream that has ended, so the new session's first
/// recorder book snapshot replaces it. A recorder that restarted lost what
/// arrived while it was down, and the proposed channel starts a new session
/// to replace a book an abandoned proposal changed. A venue snapshot re-seeds
/// such a feed too. Either ends its `reseeding` and is noted in `reseeded`,
/// and [`FeedSequences::release_reseeded`] then releases the hold the session
/// change put on it.
///
/// An order-by-order feed never gets a venue snapshot: its recorders publish
/// their own, typed by venue (`MarketDataUpdate::is_recorder_book_snapshot`).
/// One that arrives anyway, once the feed is seeded, did not come from its
/// recorder, so it is dropped, never re-seeds, and is logged as an error once
/// per feed. Before seeding nothing is lost by applying one: a forger could as
/// well mark its snapshot a recorder's, which seeds an unseeded feed too.
pub(super) fn without_seeded_recorder_snapshots(
    packet: MarketDataPacket,
    market_data: &MarketDataEngine,
    sequences: &mut FeedSequences,
) -> Option<MarketDataPacket> {
    // Every envelope's updates pass through here. With nothing re-seeding,
    // a packet whose book snapshots are all a level venue's leaves before
    // any lookup: it is how Binance's images, Hyperliquid, HelloTrade, and
    // Databento send every book message. Only a recorder snapshot or an
    // order-by-order venue's instrument, both read off the update itself,
    // goes on to the feed lookups, and only one with something to drop or
    // re-seed allocates.
    let needs_a_look = |update: &MarketDataUpdate| {
        update.as_book_snapshot().is_some()
            && (!sequences.reseeding.is_empty()
                || update.is_recorder_book_snapshot()
                || SourceExchange::instrument_is_order_by_order(update.instrument()))
    };
    if !packet.updates().iter().any(needs_a_look) {
        return Some(packet);
    }
    let snapshot_action = |update: &MarketDataUpdate, sequences: &FeedSequences| {
        let instrument = update.instrument();
        let recorder = update.is_recorder_book_snapshot();
        if !recorder && market_data.feed_is_seeded_order_by_order(instrument) {
            SnapshotAction::DropUnexpected
        } else if sequences.reseeding.contains(instrument) {
            SnapshotAction::Reseed
        } else if recorder && market_data.feed_is_valid(instrument) {
            SnapshotAction::Drop
        } else {
            SnapshotAction::Apply
        }
    };
    if !packet.updates().iter().any(|update| {
        update.as_book_snapshot().is_some()
            && snapshot_action(update, sequences) != SnapshotAction::Apply
    }) {
        return Some(packet);
    }
    let mut kept = Vec::with_capacity(packet.updates().len());
    let mut first_dropped = None;
    for (index, update) in packet.into_updates().into_iter().enumerate() {
        if update.as_book_snapshot().is_some() {
            match snapshot_action(&update, sequences) {
                SnapshotAction::Apply => {}
                SnapshotAction::Drop => {
                    if index == 0 {
                        first_dropped = Some(update);
                    }
                    continue;
                }
                SnapshotAction::Reseed => {
                    let instrument = update.instrument().clone();
                    sequences.reseeding.remove(&instrument);
                    sequences.reseeded.push(instrument);
                }
                SnapshotAction::DropUnexpected => {
                    let instrument = update.instrument();
                    if sequences.unexpected_snapshots.insert(instrument.clone()) {
                        sequences.errors.push(format!(
                            "feed {instrument} dropped a venue book snapshot: an \
                             order-by-order feed takes book snapshots only from its \
                             recorder, so this one came from elsewhere (logged once per \
                             feed)"
                        ));
                    }
                    continue;
                }
            }
        }
        kept.push(update);
    }
    if kept.is_empty() {
        sequences.dropped_for_age = first_dropped.map(MarketDataPacket::single);
        return None;
    }
    Some(MarketDataPacket::new(kept))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SnapshotAction {
    Apply,
    Drop,
    DropUnexpected,
    Reseed,
}
