//! Market trades for the ladders' Trades column.
//!
//! Snapshots go out at most 5 times a second and carry the book as it is, so
//! a trade between two of them would never reach the page. The server keeps,
//! for each instrument, a total per aggressor side and price instead: each
//! trade adds to its level and restarts the level's fade, and a level that has
//! gone [`TRADE_FADE`] without a trade starts again from zero. A trade on the
//! other side at the price ends the total at once, so a price shows one side. The page fades
//! each level from its last trade, so every tab shows the same totals however
//! late it opened.
//!
//! Trades at prices inside the spread, whose levels have left the book, go
//! to one row instead of a row each: [`RecentTrades::inside_spread`].

use algo_mm_core::Side;
use algo_mm_engine::{MarketDataPacket, MarketDataUpdatePayload};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

/// How long a level keeps showing after its last trade. The page fades it
/// over the same time.
pub(crate) const TRADE_FADE: Duration = Duration::from_secs(3);

/// A trade as the ladder places it: at the price of the order it filled, with
/// the side of its aggressor, so a buy lifted an offer.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LadderTrade {
    pub(crate) instrument: String,
    pub(crate) side: Side,
    pub(crate) price: f64,
    pub(crate) quantity: f64,
}

/// The market's trades in a packet. Our own account's trades come from the
/// strategy, not the market data stream, so account trades are left out.
pub(crate) fn ladder_trades(packet: &MarketDataPacket) -> Vec<LadderTrade> {
    packet
        .updates()
        .iter()
        .filter_map(|update| {
            let price = match &update.payload {
                MarketDataUpdatePayload::PublicTrade(_) => update.as_trade_update()?.price,
                // A fill that carries its maker's book change traded at the
                // maker's price, the ladder row it took from; its print can
                // differ.
                MarketDataUpdatePayload::TradeOrder(_) => update
                    .as_order_book_update()
                    .map(|order| order.book_update.price)
                    .or_else(|| update.as_trade_update().map(|trade| trade.price))?,
                _ => return None,
            };
            let trade = update.as_trade_update()?;
            Some(LadderTrade {
                instrument: update.instrument().to_string(),
                side: trade.side,
                price,
                quantity: trade.size,
            })
        })
        .filter(|trade| {
            trade.price.is_finite() && trade.quantity.is_finite() && trade.quantity > 0.0
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct ViewerTradeLevel {
    /// The aggressor's side: `buy` for trades that lifted an offer.
    pub(crate) side: &'static str,
    pub(crate) price: f64,
    /// Traded since the level last went [`TRADE_FADE`] without a trade.
    pub(crate) quantity: f64,
    pub(crate) count: u64,
    /// When the viewer server received the latest of them.
    pub(crate) last_trade_unix_ms: u128,
}

/// The trades at prices inside the spread, shown on the ladder as one row
/// with no price: only the latest side's, since a trade on the other side
/// there ends the previous total.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct ViewerSpreadTrades {
    /// The aggressor's side of the latest trade inside the spread.
    pub(crate) side: &'static str,
    pub(crate) quantity: f64,
    pub(crate) count: u64,
    pub(crate) last_trade_unix_ms: u128,
}

/// Past this many trades in one level's run, the oldest are kept only as a
/// total; see [`TradeLevel::since`].
const RUN_CAPACITY: usize = 4096;

struct TradeLevel {
    view: ViewerTradeLevel,
    /// Order of the level's latest trade among every trade recorded.
    last_sequence: u64,
    /// The trades in the level's total, oldest first, as (sequence,
    /// quantity), to total those after a trade on the other side.
    run: VecDeque<(u64, f64)>,
    /// Trades dropped from the front of a long `run`: the latest one's
    /// sequence, their quantity, and their count.
    folded: Option<(u64, f64, u64)>,
}

impl TradeLevel {
    /// The quantity and count of the level's trades after `sequence`. Once
    /// a run passes [`RUN_CAPACITY`], its oldest trades count whole when any
    /// of them is after `sequence`.
    fn since(&self, sequence: u64) -> (f64, u64) {
        let mut total = match self.folded {
            Some((latest, quantity, count)) if latest > sequence => (quantity, count),
            _ => (0.0, 0),
        };
        for &(at, quantity) in &self.run {
            if at > sequence {
                total.0 += quantity;
                total.1 += 1;
            }
        }
        total
    }
}

#[derive(Default)]
pub(crate) struct RecentTrades {
    levels: InstrumentLevels,
    sequence: u64,
    /// Per instrument, the latest buy and sell (by sequence) a snapshot has
    /// found inside the spread. Kept after they fade, so a total they ended
    /// does not come back.
    inside_latest: BTreeMap<String, [u64; 2]>,
}

impl RecentTrades {
    pub(crate) fn record(&mut self, trades: &[LadderTrade], now_unix_ms: u128) {
        for trade in trades {
            self.sequence += 1;
            let levels = self.levels.entry(trade.instrument.clone()).or_default();
            // A price shows one side's total: a trade there on the other
            // side ends it at once.
            let other = match trade.side {
                Side::Buy => Side::Sell,
                Side::Sell => Side::Buy,
            };
            levels.remove(&(other.as_str(), trade.price.to_bits()));
            let level = levels
                .entry((trade.side.as_str(), trade.price.to_bits()))
                .or_insert_with(|| TradeLevel {
                    view: ViewerTradeLevel {
                        side: trade.side.as_str(),
                        price: trade.price,
                        quantity: 0.0,
                        count: 0,
                        last_trade_unix_ms: now_unix_ms,
                    },
                    last_sequence: 0,
                    run: VecDeque::new(),
                    folded: None,
                });
            if faded(&level.view, now_unix_ms) {
                level.view.quantity = 0.0;
                level.view.count = 0;
                level.run.clear();
                level.folded = None;
            }
            level.view.quantity += trade.quantity;
            level.view.count += 1;
            level.view.last_trade_unix_ms = now_unix_ms;
            level.last_sequence = self.sequence;
            level.run.push_back((self.sequence, trade.quantity));
            if level.run.len() > RUN_CAPACITY {
                let (at, quantity) = level.run.pop_front().expect("run is not empty");
                let (_, folded_quantity, folded_count) = level.folded.unwrap_or_default();
                level.folded = Some((at, folded_quantity + quantity, folded_count + 1));
            }
        }
        for levels in self.levels.values_mut() {
            levels.retain(|_, level| !faded(&level.view, now_unix_ms));
        }
        self.levels.retain(|_, levels| !levels.is_empty());
    }

    /// The instrument's levels still showing at `now_unix_ms`.
    pub(crate) fn levels(&self, instrument: &str, now_unix_ms: u128) -> Vec<ViewerTradeLevel> {
        showing(&self.levels, instrument, now_unix_ms)
            .map(|level| level.view.clone())
            .collect()
    }

    /// The trades still showing at prices strictly between `best_bid` and
    /// `best_ask`, totalled for the side that traded there last. A trade on
    /// the other side there ends the total: only the trades after the other
    /// side's latest there count, even once that one has faded.
    pub(crate) fn inside_spread(
        &mut self,
        instrument: &str,
        best_bid: f64,
        best_ask: f64,
        now_unix_ms: u128,
    ) -> Option<ViewerSpreadTrades> {
        let inside: Vec<&TradeLevel> = showing(&self.levels, instrument, now_unix_ms)
            .filter(|level| level.view.price > best_bid && level.view.price < best_ask)
            .collect();
        let latest = self.inside_latest.entry(instrument.to_owned()).or_default();
        for level in &inside {
            let slot = &mut latest[side_index(level.view.side)];
            *slot = (*slot).max(level.last_sequence);
        }
        let last = inside.iter().max_by_key(|level| level.last_sequence)?;
        let side = last.view.side;
        let since = latest[1 - side_index(side)];
        let mut total = ViewerSpreadTrades {
            side,
            quantity: 0.0,
            count: 0,
            last_trade_unix_ms: last.view.last_trade_unix_ms,
        };
        for level in inside.iter().filter(|level| level.view.side == side) {
            let (quantity, count) = level.since(since);
            total.quantity += quantity;
            total.count += count;
        }
        (total.count > 0).then_some(total)
    }

    pub(crate) fn retain_instruments(&mut self, instruments: &BTreeSet<String>) {
        self.levels
            .retain(|instrument, _| instruments.contains(instrument));
        self.inside_latest
            .retain(|instrument, _| instruments.contains(instrument));
    }
}

type InstrumentLevels = BTreeMap<String, BTreeMap<(&'static str, u64), TradeLevel>>;

/// The instrument's levels still showing at `now_unix_ms`.
fn showing<'a>(
    levels: &'a InstrumentLevels,
    instrument: &str,
    now_unix_ms: u128,
) -> impl Iterator<Item = &'a TradeLevel> {
    levels
        .get(instrument)
        .into_iter()
        .flat_map(BTreeMap::values)
        .filter(move |level| !faded(&level.view, now_unix_ms))
}

fn side_index(side: &str) -> usize {
    usize::from(side == "sell")
}

fn faded(level: &ViewerTradeLevel, now_unix_ms: u128) -> bool {
    now_unix_ms.saturating_sub(level.last_trade_unix_ms) >= TRADE_FADE.as_millis()
}
