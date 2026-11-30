//! Market trades for the ladders' Trades column.
//!
//! Snapshots go out at most 5 times a second and carry the book as it is, so
//! a trade between two of them would never reach the page. The server keeps,
//! for each instrument, a total per side and price instead: each trade adds to
//! its level and restarts the level's fade, and a level that has gone
//! [`TRADE_FADE`] without a trade starts again from zero. The page fades each
//! level from its last trade, so every tab shows the same totals however late
//! it opened.

use algo_mm_core::Side;
use algo_mm_engine::{MarketDataPacket, MarketDataUpdatePayload};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// How long a level keeps showing after its last trade. The page fades it
/// over the same time.
pub(crate) const TRADE_FADE: Duration = Duration::from_secs(3);

/// A trade as the ladder places it: at the price of the order it filled, on
/// the side that order rested on.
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
                side: resting_side(trade.side),
                price,
                quantity: trade.size,
            })
        })
        .filter(|trade| {
            trade.price.is_finite() && trade.quantity.is_finite() && trade.quantity > 0.0
        })
        .collect()
}

fn resting_side(aggressor: Side) -> Side {
    match aggressor {
        Side::Buy => Side::Sell,
        Side::Sell => Side::Buy,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct ViewerTradeLevel {
    /// The side the traded orders rested on: `buy` for a bid row.
    pub(crate) side: &'static str,
    pub(crate) price: f64,
    /// Traded since the level last went [`TRADE_FADE`] without a trade.
    pub(crate) quantity: f64,
    pub(crate) count: u64,
    /// When the viewer server received the latest of them.
    pub(crate) last_trade_unix_ms: u128,
}

#[derive(Default)]
pub(crate) struct RecentTrades {
    levels: BTreeMap<String, BTreeMap<(&'static str, u64), ViewerTradeLevel>>,
}

impl RecentTrades {
    pub(crate) fn record(&mut self, trades: &[LadderTrade], now_unix_ms: u128) {
        for trade in trades {
            let levels = self.levels.entry(trade.instrument.clone()).or_default();
            let level = levels
                .entry((trade.side.as_str(), trade.price.to_bits()))
                .or_insert_with(|| ViewerTradeLevel {
                    side: trade.side.as_str(),
                    price: trade.price,
                    quantity: 0.0,
                    count: 0,
                    last_trade_unix_ms: now_unix_ms,
                });
            if faded(level, now_unix_ms) {
                level.quantity = 0.0;
                level.count = 0;
            }
            level.quantity += trade.quantity;
            level.count += 1;
            level.last_trade_unix_ms = now_unix_ms;
        }
        for levels in self.levels.values_mut() {
            levels.retain(|_, level| !faded(level, now_unix_ms));
        }
        self.levels.retain(|_, levels| !levels.is_empty());
    }

    /// The instrument's levels still showing at `now_unix_ms`.
    pub(crate) fn levels(&self, instrument: &str, now_unix_ms: u128) -> Vec<ViewerTradeLevel> {
        self.levels
            .get(instrument)
            .into_iter()
            .flat_map(BTreeMap::values)
            .filter(|level| !faded(level, now_unix_ms))
            .cloned()
            .collect()
    }

    pub(crate) fn retain_instruments(&mut self, instruments: &BTreeSet<String>) {
        self.levels
            .retain(|instrument, _| instruments.contains(instrument));
    }
}

fn faded(level: &ViewerTradeLevel, now_unix_ms: u128) -> bool {
    now_unix_ms.saturating_sub(level.last_trade_unix_ms) >= TRADE_FADE.as_millis()
}
