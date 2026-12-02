//! A feed whose recorder has stopped publishing sends nothing, so nothing
//! arrives to be measured as old: without a check on the wall clock, the
//! strategy would keep quoting around a book that stopped moving when the
//! recorder died. This marks such a feed stale, through the same hold a late
//! packet puts on it, once it has gone longer than its limit without an
//! envelope.
//!
//! Any envelope for the instrument counts as hearing from its recorder, with
//! or without a packet: a recorder publishes every envelope it numbers, even
//! one that normalizes to no update. What a quiet but healthy feed still sends:
//!
//! - An off-chain venue's recorder publishes each stream message it receives,
//!   and the venue streams a strategy reads keep sending while the market
//!   trades. The limit is the same 30 s that marks arriving data stale.
//! - An on-chain recorder publishes only the blocks that touch the market, so
//!   a quiet market can send nothing for minutes, but it also publishes the
//!   whole book every minute of block time. The limit is that minute plus the
//!   same 30 s of slack.
//!
//! See docs/architecture/feed-validity.md.
use super::*;

/// How long an off-chain venue's feed may go without an envelope.
const OFFCHAIN_FEED_SILENCE_LIMIT_NS: u64 = STALE_FEED_AGE_NS;

/// How long an on-chain feed may go without an envelope: the minute between
/// its recorder's book snapshots, plus `STALE_FEED_AGE_NS`.
const ONCHAIN_FEED_SILENCE_LIMIT_NS: u64 = 60_000_000_000 + STALE_FEED_AGE_NS;

/// When each of the strategy's feeds was last heard from, by this process's
/// clock.
#[derive(Debug, Default)]
pub(super) struct FeedSilence {
    /// Per-run limits from `max_feed_silence_seconds`, in nanoseconds.
    limits_ns: BTreeMap<InstrumentId, u64>,
    feeds: BTreeMap<InstrumentId, HeardFeed>,
}

#[derive(Debug)]
struct HeardFeed {
    last_heard_ns: u64,
    limit_ns: u64,
    /// Whether the feed has outlasted its limit since it was last heard from,
    /// so it is reported once rather than on every check.
    silent: bool,
}

impl FeedSilence {
    pub(super) fn from_config(config: &RuntimeConfig) -> Self {
        Self {
            limits_ns: config
                .max_feed_silence_seconds
                .iter()
                .map(|(instrument, seconds)| (instrument.clone(), (seconds * 1e9) as u64))
                .collect(),
            feeds: BTreeMap::new(),
        }
    }

    /// The longest `instrument`'s feed may go without an envelope.
    pub(super) fn limit_ns(&self, instrument: &InstrumentId) -> u64 {
        self.limits_ns.get(instrument).copied().unwrap_or_else(|| {
            if SourceExchange::from_instrument(instrument).is_onchain() {
                ONCHAIN_FEED_SILENCE_LIMIT_NS
            } else {
                OFFCHAIN_FEED_SILENCE_LIMIT_NS
            }
        })
    }

    /// An envelope for `instrument` arrived at `now_ns`. Watching a feed
    /// starts with its first envelope: until then it is unseeded, which holds
    /// the strategy already.
    pub(super) fn heard(
        &mut self,
        market_data: &MarketDataEngine,
        instrument: &InstrumentId,
        now_ns: u64,
    ) {
        if let Some(feed) = self.feeds.get_mut(instrument) {
            feed.last_heard_ns = now_ns;
            feed.silent = false;
            return;
        }
        // An instrument the strategy does not read has no feed to hold.
        if !market_data.feeds.contains_key(instrument) {
            return;
        }
        let limit_ns = self.limit_ns(instrument);
        self.feeds.insert(
            instrument.clone(),
            HeardFeed {
                last_heard_ns: now_ns,
                limit_ns,
                silent: false,
            },
        );
    }

    /// When the next feed outlasts its limit, so the loop wakes to check.
    pub(super) fn next_check_ns(&self) -> Option<u64> {
        self.feeds
            .values()
            .filter(|feed| !feed.silent)
            .map(|feed| {
                feed.last_heard_ns
                    .saturating_add(feed.limit_ns)
                    .saturating_add(1)
            })
            .min()
    }

    /// Mark stale every feed that has gone longer than its limit without an
    /// envelope by `now_ns`. Returns a hold for each one this newly made
    /// stale; a feed already stale from late data is left as it is. Nothing
    /// here releases a feed: like one marked stale by late data, it is fresh
    /// again once data arrives under `FRESH_FEED_AGE_NS` old.
    pub(super) fn hold_silent(
        &mut self,
        market_data: &mut MarketDataEngine,
        now_ns: u64,
    ) -> Vec<FeedHold> {
        let mut holds = Vec::new();
        for (instrument, feed) in &mut self.feeds {
            let silence_ns = now_ns.saturating_sub(feed.last_heard_ns);
            if feed.silent || silence_ns <= feed.limit_ns {
                continue;
            }
            feed.silent = true;
            if !market_data.set_feed_stale(instrument, true) {
                continue;
            }
            holds.push(FeedHold {
                message: format!(
                    "feed {instrument} stale: nothing arrived for {:.1}s (limit {}s); cancelling open orders and holding until it is fresh",
                    silence_ns as f64 / 1e9,
                    feed.limit_ns as f64 / 1e9,
                ),
                holds: true,
                trigger: ActionTriggerType::StaleFeed,
            });
        }
        holds
    }
}
