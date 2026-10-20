//! Removal of stale crossing orders, shared by every order-by-order recorder
//! and its replay.
//!
//! An order-by-order venue occasionally loses the event that took an order
//! off its book, and the order then rests in the recorded book forever. A
//! later event at price P proves some of those orders are gone:
//!
//! | Incoming event at P | Removes            |
//! | ------------------- | ------------------ |
//! | Trade               | Bids above P and asks below P |
//! | New ask             | Bids above P       |
//! | New bid             | Asks below P       |
//!
//! Comparisons are strict, a cancellation proves nothing, and the event's own
//! order is never removed by it. Each venue applies the rule to its book before
//! the event and emits [`stale_order_removal`] for each order it removes, so
//! book snapshots, checkpoints, the live stream, and replay all see the same
//! uncrossed book. The rule limits stale depth but does not recover the lost
//! event.
use algo_mm_core::{InstrumentId, Side};
use algo_mm_engine::{
    ChangeOrderUpdate, GenericSourceEventType, MarketDataUpdate, MarketDataUpdatePayload,
    MarketUpdateHeader, OrderUpdate, SourceEventType,
};
use algo_mm_feed::OrderBookUpdate;

/// What one event proves about the orders resting against it.
#[derive(Clone, Debug)]
pub(crate) struct CrossingEvidence<K, P> {
    /// `None` for a trade, else the side the new order rests on.
    placed: Option<Side>,
    price: P,
    /// The event's own order, if it names one that can rest in the book.
    order: Option<K>,
}

impl<K: Ord, P: PartialOrd> CrossingEvidence<K, P> {
    /// A trade at `price`, against `order` when it filled a resting order.
    pub(crate) fn trade(price: P, order: Option<K>) -> Self {
        Self {
            placed: None,
            price,
            order,
        }
    }

    /// `order` now rests on `side` at `price`. Only an order left resting is
    /// evidence: one filled in full on arrival may have taken only part of
    /// the depth it crossed.
    pub(crate) fn placed(side: Side, price: P, order: K) -> Self {
        Self {
            placed: Some(side),
            price,
            order: Some(order),
        }
    }

    /// Whether the event proves `order`, resting on `side` at `price`, gone.
    pub(crate) fn invalidates(&self, order: &K, side: Side, price: &P) -> bool {
        if self.placed == Some(side) || self.order.as_ref() == Some(order) {
            return false;
        }
        match side {
            Side::Buy => *price > self.price,
            Side::Sell => *price < self.price,
        }
    }

    /// The orders the event proves gone, in key order so removals are emitted
    /// deterministically whatever map the book keeps.
    pub(crate) fn stale_orders<'a>(
        &self,
        orders: impl IntoIterator<Item = (K, Side, &'a P)>,
    ) -> Vec<K>
    where
        P: 'a,
    {
        let mut stale: Vec<K> = orders
            .into_iter()
            .filter(|(order, side, price)| self.invalidates(order, *side, price))
            .map(|(order, _, _)| order)
            .collect();
        stale.sort();
        stale
    }
}

/// The update for one removed order: `delta` takes it to zero
/// (`order_qty_after = 0`). It is a book change rather than a cancellation,
/// since no source event cancelled the order.
pub(crate) fn stale_order_removal(
    instrument: impl Into<InstrumentId>,
    delta: OrderBookUpdate,
) -> MarketDataUpdate {
    MarketDataUpdate::new(
        MarketUpdateHeader::new(
            delta.book_update.timestamp,
            instrument,
            SourceEventType::Generic(GenericSourceEventType::LevelUpdate),
        ),
        MarketDataUpdatePayload::Order(OrderUpdate::Change(ChangeOrderUpdate::BookUpdate(delta))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book() -> Vec<(u64, Side, u64)> {
        vec![
            (5, Side::Buy, 101),
            (1, Side::Buy, 100),
            (2, Side::Buy, 99),
            (6, Side::Sell, 99),
            (3, Side::Sell, 100),
            (4, Side::Sell, 101),
        ]
    }

    fn stale(evidence: &CrossingEvidence<u64, u64>) -> Vec<u64> {
        let orders = book();
        evidence.stale_orders(orders.iter().map(|(id, side, price)| (*id, *side, price)))
    }

    #[test]
    fn trade_removes_bids_above_and_asks_below_its_price() {
        assert_eq!(stale(&CrossingEvidence::trade(100, None)), vec![5, 6]);
    }

    #[test]
    fn new_order_removes_only_opposite_orders_through_its_price() {
        assert_eq!(
            stale(&CrossingEvidence::placed(Side::Sell, 100, 9)),
            vec![5]
        );
        assert_eq!(stale(&CrossingEvidence::placed(Side::Buy, 100, 9)), vec![6]);
    }

    #[test]
    fn comparisons_are_strict() {
        assert_eq!(stale(&CrossingEvidence::trade(101, None)), vec![3, 6]);
        assert_eq!(stale(&CrossingEvidence::trade(99, None)), vec![1, 5]);
    }

    #[test]
    fn the_events_own_order_stays() {
        assert_eq!(stale(&CrossingEvidence::trade(100, Some(5))), vec![6]);
        assert_eq!(
            stale(&CrossingEvidence::placed(Side::Buy, 100, 6)),
            Vec::<u64>::new()
        );
    }
}
