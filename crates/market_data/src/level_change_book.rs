//! Fills in what a level venue leaves out of a level change.
//!
//! Binance, Bybit, OKX, Coinbase and Lighter send each level's new quantity
//! and nothing more. Replay and the live stream pass those on as sent, with
//! `qty_before` zero and no level index, and a strategy's feed needs neither.
//! A tool that shows each level change keeps a `LevelChangeBook` to work both
//! out. It holds every level of every level venue book it sees, so only such
//! tools construct one: `feed_replay` and the signal sampling trace.

use crate::level_events::Level;
use algo_mm_core::{InstrumentId, Side};
use algo_mm_engine::{
    LevelUpdate, MarketDataUpdate, MarketDataUpdatePayload, SnapshotUpdate, is_level_venue,
};
use algo_mm_feed::{BookUpdate, FeedBookLevel};
use std::cmp::Ordering;
use std::collections::HashMap;

#[derive(Default)]
pub struct LevelChangeBook {
    books: HashMap<InstrumentId, Book>,
}

impl LevelChangeBook {
    /// Applies `update` to its instrument's book and fills in the quantity
    /// before and the level index of each level change it carries. A venue
    /// snapshot replaces the book. Updates from order-by-order venues are left
    /// as they are: theirs carry both already.
    pub fn fill(&mut self, update: &mut MarketDataUpdate) {
        let MarketDataUpdate { header, payload } = update;
        if !is_level_venue(&header.instrument) {
            return;
        }
        let changes = match payload {
            MarketDataUpdatePayload::Snapshot(SnapshotUpdate::BookSnapshot(snapshot)) => {
                let book = Book::from_snapshot(&snapshot.bids, &snapshot.asks);
                self.books.insert(header.instrument.clone(), book);
                return;
            }
            MarketDataUpdatePayload::Level(LevelUpdate::MultiLevelBookUpdate(update)) => {
                update.updates.as_mut_slice()
            }
            MarketDataUpdatePayload::Level(LevelUpdate::BookUpdate(update)) => {
                std::slice::from_mut(update)
            }
            _ => return,
        };
        let book = match self.books.get_mut(&header.instrument) {
            Some(book) => book,
            None => self.books.entry(header.instrument.clone()).or_default(),
        };
        for change in changes {
            book.apply(change);
        }
    }
}

/// One instrument's levels, each side in book order with one level per price.
#[derive(Default)]
struct Book {
    bids: Vec<Level>,
    asks: Vec<Level>,
}

impl Book {
    fn from_snapshot(bids: &[FeedBookLevel], asks: &[FeedBookLevel]) -> Self {
        Self {
            bids: sorted_levels(Side::Buy, bids),
            asks: sorted_levels(Side::Sell, asks),
        }
    }

    fn apply(&mut self, change: &mut BookUpdate) {
        let qty_before = self.size_at(change.side, change.price);
        let level_before = self.search(change.side, change.price).ok();
        self.set_level(change.side, change.price, change.qty_after);
        change.qty_before = qty_before;
        // A removal reports the level the price held before it went.
        change.level = if change.qty_after > 0.0 {
            self.search(change.side, change.price).ok()
        } else {
            level_before
        };
    }

    fn levels(&self, side: Side) -> &Vec<Level> {
        match side {
            Side::Buy => &self.bids,
            Side::Sell => &self.asks,
        }
    }

    /// Where `price` sits on a side: `Ok` is the level resting there, `Err`
    /// the index it would be inserted at. Each side stays in book order with
    /// one level per price, so this is a binary search and its `Ok` index is
    /// also the level index.
    fn search(&self, side: Side, price: f64) -> Result<usize, usize> {
        self.levels(side)
            .binary_search_by(|level| level_order(side, level.price, price))
    }

    fn size_at(&self, side: Side, price: f64) -> f64 {
        match self.search(side, price) {
            Ok(index) => self.levels(side)[index].size,
            Err(_) => 0.0,
        }
    }

    fn set_level(&mut self, side: Side, price: f64, size: f64) {
        let found = self.search(side, price);
        let levels = match side {
            Side::Buy => &mut self.bids,
            Side::Sell => &mut self.asks,
        };
        match found {
            // A price keeps its place when only its size changes, so neither
            // branch has to re-sort the side.
            Ok(index) if size <= 0.0 => {
                levels.remove(index);
            }
            Ok(index) => levels[index].size = size,
            Err(_) if size <= 0.0 => {}
            Err(index) => levels.insert(index, Level { price, size }),
        }
    }
}

/// A venue snapshot's side in book order. A price listed twice is summed into
/// one level, as the feed does.
fn sorted_levels(side: Side, levels: &[FeedBookLevel]) -> Vec<Level> {
    let mut sorted = levels
        .iter()
        .map(|level| Level {
            price: level.price,
            size: level.quantity(),
        })
        .collect::<Vec<_>>();
    sorted.sort_by(|left, right| level_order(side, left.price, right.price));
    sorted.dedup_by(|later, earlier| {
        if earlier.price != later.price {
            return false;
        }
        earlier.size += later.size;
        true
    });
    sorted
}

/// Book order for one side: bids from the highest price down, asks from the
/// lowest price up.
fn level_order(side: Side, left: f64, right: f64) -> Ordering {
    let order = match side {
        Side::Buy => right.partial_cmp(&left),
        Side::Sell => left.partial_cmp(&right),
    };
    order.unwrap_or(Ordering::Equal)
}

#[cfg(test)]
#[path = "level_change_book_tests.rs"]
mod tests;
