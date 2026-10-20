use algo_mm_core::{InstrumentId, Side, Timestamp};
use algo_mm_engine::{
    BookSnapshot, DrakeAddOrderUpdate, DrakeCancelOrderUpdate, DrakeChangeOrderUpdate,
    DrakeTradeOrderUpdate, MarketDataUpdate,
};
use algo_mm_feed::{
    BlockchainAttrs, BookOrder, BookUpdate, FeedBookLevel, OrderBookUpdate, TradeUpdate,
};
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};

use super::types::{DrakeOrder, DrakeRawEvent, DrakeRawEventKind};
use crate::stale_orders::{CrossingEvidence, stale_order_removal};

#[derive(Default)]
pub(super) struct DrakeOrderBookState {
    orders: HashMap<u64, DrakeOrder>,
    /// Orders removed as stale, until an event removes or replaces them, so a
    /// later fill of one still prints its trade.
    stale_orders: HashSet<u64>,
}

impl DrakeOrderBookState {
    pub(super) fn apply_to_updates(
        &mut self,
        event: DrakeRawEvent,
        instrument: InstrumentId,
    ) -> Result<Vec<MarketDataUpdate>> {
        let timestamp =
            Timestamp::try_from(event.timestamp_ns).context("market-data timestamp is negative")?;
        let mut updates = match crossing_evidence(&event.kind) {
            Some(evidence) => self.remove_stale_orders(&evidence, timestamp, &event, &instrument),
            None => Vec::new(),
        };
        updates.extend(self.apply_event(event, timestamp, instrument)?);
        Ok(updates)
    }

    /// Remove the resting orders `evidence` proves gone, as recording did.
    fn remove_stale_orders(
        &mut self,
        evidence: &CrossingEvidence<u64, f64>,
        timestamp: Timestamp,
        event: &DrakeRawEvent,
        instrument: &InstrumentId,
    ) -> Vec<MarketDataUpdate> {
        let stale = evidence.stale_orders(
            self.orders
                .values()
                .map(|order| (order.order_id, order.side, &order.price)),
        );
        let mut updates = Vec::with_capacity(stale.len());
        for order_id in stale {
            let order = self.orders.remove(&order_id).expect("stale order rests");
            self.stale_orders.insert(order_id);
            let qty_after = self.quantity_at(order.side, order.price);
            updates.push(stale_order_removal(
                instrument.clone(),
                order_book_update(
                    timestamp,
                    order.side,
                    order.price,
                    qty_after + order.size,
                    qty_after,
                    order_id,
                    0.0,
                    event.blockchain_attrs.clone(),
                    None,
                ),
            ));
        }
        updates
    }

    fn apply_event(
        &mut self,
        event: DrakeRawEvent,
        timestamp: Timestamp,
        instrument: InstrumentId,
    ) -> Result<Vec<MarketDataUpdate>> {
        match &event.kind {
            DrakeRawEventKind::Snapshot { .. } => self.stale_orders.clear(),
            DrakeRawEventKind::LimitOrderCreated(DrakeOrder { order_id, .. })
            | DrakeRawEventKind::RemoveOrder { order_id, .. } => {
                self.stale_orders.remove(order_id);
            }
            DrakeRawEventKind::LimitOrderModified { .. }
            | DrakeRawEventKind::MakerOrderMatched { .. }
            | DrakeRawEventKind::TakerOrderExecuted => {}
        }
        match event.kind {
            DrakeRawEventKind::Snapshot { bids, asks } => {
                self.orders = bids
                    .into_iter()
                    .chain(asks)
                    .map(|order| (order.order_id, order))
                    .collect();
                Ok(vec![MarketDataUpdate::drake_order_book_snapshot(
                    BookSnapshot::new(
                        timestamp,
                        instrument,
                        self.feed_levels(Side::Buy),
                        self.feed_levels(Side::Sell),
                    ),
                )])
            }
            DrakeRawEventKind::LimitOrderCreated(order) => Ok(vec![self.upsert_order(
                timestamp,
                instrument,
                order,
                DrakeOrderUpdateKind::Add,
                event.blockchain_attrs,
            )]),
            DrakeRawEventKind::LimitOrderModified {
                order_id,
                portfolio,
                side,
                price_raw,
                price,
                size_raw,
                size,
            } => {
                let Some(previous) = self.orders.get(&order_id).cloned() else {
                    return Ok(Vec::new());
                };
                let order = DrakeOrder {
                    order_id,
                    portfolio: portfolio.or(previous.portfolio),
                    side: side.unwrap_or(previous.side),
                    price_raw,
                    price,
                    size_raw,
                    size,
                };
                Ok(vec![self.upsert_order(
                    timestamp,
                    instrument,
                    order,
                    DrakeOrderUpdateKind::Change,
                    event.blockchain_attrs,
                )])
            }
            DrakeRawEventKind::RemoveOrder {
                order_id,
                side,
                source_event_type,
            } => {
                let Some(order) = self.orders.remove(&order_id) else {
                    return Ok(Vec::new());
                };
                if side.is_some_and(|side| side != order.side) {
                    self.orders.insert(order_id, order);
                    return Ok(Vec::new());
                }
                let qty_after = self.quantity_at(order.side, order.price);
                let order_book_update = order_book_update(
                    timestamp,
                    order.side,
                    order.price,
                    qty_after + order.size,
                    qty_after,
                    order.order_id,
                    0.0,
                    event.blockchain_attrs,
                    None,
                );
                Ok(vec![MarketDataUpdate::drake_cancel_order(
                    instrument,
                    source_event_type,
                    DrakeCancelOrderUpdate {
                        order_book_update,
                        order_id: order.order_id,
                        portfolio: order.portfolio,
                        side: order.side,
                        price_raw: order.price_raw,
                        price: order.price,
                        size_raw: order.size_raw,
                        size: order.size,
                    },
                )])
            }
            DrakeRawEventKind::MakerOrderMatched {
                order_id,
                portfolio,
                side,
                price_raw,
                price,
                size_raw,
                size,
                remaining_size_raw,
                remaining_size,
            } => {
                let Some(previous) = self.orders.get(&order_id).cloned() else {
                    // A fill of an order removed as stale still prints its
                    // trade; the book has already dropped the order.
                    if !self.stale_orders.contains(&order_id) {
                        return Ok(Vec::new());
                    }
                    let trade = TradeUpdate::new(timestamp, opposite_side(side), price, size);
                    return Ok(vec![MarketDataUpdate::trade_update(instrument, trade)]);
                };
                let remaining_size =
                    remaining_size.unwrap_or_else(|| (previous.size - size).max(0.0));
                let remaining_order = DrakeOrder {
                    size: remaining_size,
                    size_raw: remaining_size_raw
                        .clone()
                        .unwrap_or_else(|| previous.size_raw.clone()),
                    ..previous
                };
                let order_book_update = self.upsert_order_book_update(
                    timestamp,
                    remaining_order,
                    event.blockchain_attrs,
                );
                let taker_side = opposite_side(side);
                Ok(vec![MarketDataUpdate::drake_maker_order_matched(
                    instrument,
                    DrakeTradeOrderUpdate {
                        order_book_update,
                        trade_update: TradeUpdate::new(timestamp, taker_side, price, size),
                        order_id,
                        portfolio,
                        maker_side: side,
                        taker_side,
                        price_raw,
                        price,
                        filled_size_raw: size_raw,
                        filled_size: size,
                        remaining_size_raw,
                        remaining_size: Some(remaining_size),
                    },
                )])
            }
            DrakeRawEventKind::TakerOrderExecuted => Ok(Vec::new()),
        }
    }

    fn upsert_order(
        &mut self,
        timestamp: Timestamp,
        instrument: InstrumentId,
        order: DrakeOrder,
        kind: DrakeOrderUpdateKind,
        attrs: Option<BlockchainAttrs>,
    ) -> MarketDataUpdate {
        let order_book_update = self.upsert_order_book_update(timestamp, order.clone(), attrs);
        match kind {
            DrakeOrderUpdateKind::Add => MarketDataUpdate::drake_add_order(
                instrument,
                DrakeAddOrderUpdate {
                    order_book_update,
                    order_id: order.order_id,
                    portfolio: order.portfolio,
                    side: order.side,
                    price_raw: order.price_raw,
                    price: order.price,
                    size_raw: order.size_raw,
                    size: order.size,
                },
            ),
            DrakeOrderUpdateKind::Change => MarketDataUpdate::drake_change_order(
                instrument,
                DrakeChangeOrderUpdate {
                    order_book_update,
                    order_id: order.order_id,
                    portfolio: order.portfolio,
                    side: order.side,
                    price_raw: order.price_raw,
                    price: order.price,
                    size_raw: order.size_raw,
                    size: order.size,
                },
            ),
        }
    }

    fn upsert_order_book_update(
        &mut self,
        timestamp: Timestamp,
        order: DrakeOrder,
        attrs: Option<BlockchainAttrs>,
    ) -> OrderBookUpdate {
        let previous = self.orders.get(&order.order_id).cloned();
        let qty_before = self.quantity_at(order.side, order.price);
        let previous_location = previous.as_ref().and_then(|previous| {
            (previous.side != order.side || previous.price != order.price)
                .then_some((previous.side, previous.price))
        });
        if order.size > 0.0 {
            self.orders.insert(order.order_id, order.clone());
        } else {
            self.orders.remove(&order.order_id);
        }
        let qty_after = self.quantity_at(order.side, order.price);
        order_book_update(
            timestamp,
            order.side,
            order.price,
            qty_before,
            qty_after,
            order.order_id,
            order.size,
            attrs,
            previous_location,
        )
    }

    fn quantity_at(&self, side: Side, price: f64) -> f64 {
        self.orders
            .values()
            .filter(|order| order.side == side && order.price == price)
            .map(|order| order.size)
            .sum()
    }

    fn feed_levels(&self, side: Side) -> Vec<FeedBookLevel> {
        let mut levels: Vec<FeedBookLevel> = Vec::new();
        for order in self.orders.values().filter(|order| order.side == side) {
            if let Some(level) = levels.iter_mut().find(|level| level.price == order.price) {
                level
                    .orders
                    .push(BookOrder::new(order.order_id.to_string(), order.size));
            } else {
                levels.push(FeedBookLevel::new(
                    order.price,
                    vec![BookOrder::new(order.order_id.to_string(), order.size)],
                ));
            }
        }
        match side {
            Side::Buy => levels.sort_by(|left, right| {
                right
                    .price
                    .partial_cmp(&left.price)
                    .unwrap_or(std::cmp::Ordering::Equal)
            }),
            Side::Sell => levels.sort_by(|left, right| {
                left.price
                    .partial_cmp(&right.price)
                    .unwrap_or(std::cmp::Ordering::Equal)
            }),
        }
        levels
    }
}

/// What an event proves about the orders resting against it: a creation
/// that leaves an order resting, or a maker fill.
fn crossing_evidence(kind: &DrakeRawEventKind) -> Option<CrossingEvidence<u64, f64>> {
    match kind {
        DrakeRawEventKind::LimitOrderCreated(order) if order.size > 0.0 => Some(
            CrossingEvidence::placed(order.side, order.price, order.order_id),
        ),
        DrakeRawEventKind::MakerOrderMatched {
            order_id, price, ..
        } => Some(CrossingEvidence::trade(*price, Some(*order_id))),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum DrakeOrderUpdateKind {
    Add,
    Change,
}

fn order_book_update(
    timestamp: Timestamp,
    side: Side,
    price: f64,
    qty_before: f64,
    qty_after: f64,
    order_id: u64,
    order_qty_after: f64,
    attrs: Option<BlockchainAttrs>,
    previous_location: Option<(Side, f64)>,
) -> OrderBookUpdate {
    let book_update = BookUpdate::new(timestamp, side, price, qty_before, qty_after);
    let mut update = OrderBookUpdate::new(book_update, order_id.to_string(), order_qty_after);
    if let Some((previous_side, previous_price)) = previous_location {
        update = update.with_previous_order_location(previous_side, previous_price);
    }
    if let Some(attrs) = attrs {
        update = update.with_blockchain_attrs(attrs);
    }
    update
}

fn opposite_side(side: Side) -> Side {
    match side {
        Side::Buy => Side::Sell,
        Side::Sell => Side::Buy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use algo_mm_engine::{DrakeSourceEventType, SourceEventType};

    fn order(order_id: u64, side: Side, price: f64, size: f64) -> DrakeOrder {
        DrakeOrder {
            order_id,
            portfolio: Some("0x0756f14d38e449c86cb653afe9dd0b5a5d28b73b".to_string()),
            side,
            price_raw: "1800000000".to_string(),
            price,
            size_raw: "100".to_string(),
            size,
        }
    }

    #[test]
    fn removals_emit_semantic_cancel_updates() {
        let mut book = DrakeOrderBookState::default();
        let instrument = InstrumentId::from("DRAKE.ETHAUSDP");
        let snapshot = DrakeRawEvent {
            timestamp_ns: 1,
            blockchain_attrs: None,
            chain_position: None,
            kind: DrakeRawEventKind::Snapshot {
                bids: vec![order(39, Side::Buy, 1800.0, 0.01)],
                asks: Vec::new(),
            },
        };
        let updates = book.apply_to_updates(snapshot, instrument.clone()).unwrap();
        assert_eq!(
            updates[0].header.source_event_type,
            SourceEventType::Drake(DrakeSourceEventType::OrderBookSnapshot)
        );
        let snapshot = updates[0].as_book_snapshot().unwrap();
        assert_eq!(
            snapshot.bids[0].orders[0]
                .order_id
                .as_ref()
                .map(|order_id| order_id.to_string()),
            Some("39".to_string())
        );

        let cancel = DrakeRawEvent {
            timestamp_ns: 2,
            blockchain_attrs: Some(BlockchainAttrs::new(87838525, 4, 60)),
            chain_position: None,
            kind: DrakeRawEventKind::RemoveOrder {
                order_id: 39,
                side: Some(Side::Buy),
                source_event_type: DrakeSourceEventType::OrderCancelled,
            },
        };
        let updates = book.apply_to_updates(cancel, instrument.clone()).unwrap();
        assert_eq!(
            updates[0].header.source_event_type,
            SourceEventType::Drake(DrakeSourceEventType::OrderCancelled)
        );
        let order_update = updates[0].as_order_book_update().unwrap();
        assert_eq!(order_update.order_id.to_string(), "39");
        assert_eq!(order_update.order_qty_after, 0.0);
        assert!(book.orders.is_empty());

        let snapshot = DrakeRawEvent {
            timestamp_ns: 3,
            blockchain_attrs: None,
            chain_position: None,
            kind: DrakeRawEventKind::Snapshot {
                bids: vec![order(40, Side::Buy, 1799.0, 0.02)],
                asks: Vec::new(),
            },
        };
        book.apply_to_updates(snapshot, instrument.clone()).unwrap();
        let state_change_removal = DrakeRawEvent {
            timestamp_ns: 4,
            blockchain_attrs: Some(BlockchainAttrs::new(87852760, 2, 1)),
            chain_position: None,
            kind: DrakeRawEventKind::RemoveOrder {
                order_id: 40,
                side: Some(Side::Buy),
                source_event_type: DrakeSourceEventType::OrderCancelled,
            },
        };
        let updates = book
            .apply_to_updates(state_change_removal, instrument)
            .unwrap();
        assert_eq!(
            updates[0].header.source_event_type,
            SourceEventType::Drake(DrakeSourceEventType::OrderCancelled)
        );
        let order_update = updates[0].as_order_book_update().unwrap();
        assert_eq!(order_update.order_id.to_string(), "40");
        assert_eq!(order_update.order_qty_after, 0.0);
        assert!(book.orders.is_empty());
    }

    #[test]
    fn crossing_evidence_removes_stale_orders_before_the_event() {
        let mut book = DrakeOrderBookState::default();
        let instrument = InstrumentId::from("DRAKE.ETHAUSDP");
        let at = |timestamp_ns, kind| DrakeRawEvent {
            timestamp_ns,
            blockchain_attrs: Some(BlockchainAttrs::new(1, 0, timestamp_ns as u64)),
            chain_position: None,
            kind,
        };
        let snapshot = DrakeRawEventKind::Snapshot {
            bids: vec![order(1, Side::Buy, 1801.0, 0.01)],
            asks: vec![
                order(2, Side::Sell, 1799.0, 0.02),
                order(3, Side::Sell, 1802.0, 0.03),
            ],
        };
        book.apply_to_updates(at(1, snapshot), instrument.clone())
            .unwrap();

        // A sell filling bid 1 at 1801 proves the 1799 ask gone.
        let fill = DrakeRawEventKind::MakerOrderMatched {
            order_id: 1,
            portfolio: None,
            side: Side::Buy,
            price_raw: "1801".to_string(),
            price: 1801.0,
            size_raw: "1".to_string(),
            size: 0.005,
            remaining_size_raw: None,
            remaining_size: None,
        };
        let updates = book
            .apply_to_updates(at(2, fill), instrument.clone())
            .unwrap();
        assert_eq!(updates.len(), 2);
        assert_eq!(
            updates[0].header.source_event_type,
            SourceEventType::Generic(algo_mm_engine::GenericSourceEventType::LevelUpdate)
        );
        let removal = updates[0].as_order_book_update().unwrap();
        assert_eq!(removal.order_id.to_string(), "2");
        assert_eq!(removal.order_qty_after, 0.0);
        assert_eq!(
            (
                removal.book_update.qty_before,
                removal.book_update.qty_after
            ),
            (0.02, 0.0)
        );
        assert!(book.orders.contains_key(&1));
        assert!(!book.orders.contains_key(&2));

        // A new ask at 1800 proves the 1801 bid gone.
        let ask = DrakeRawEventKind::LimitOrderCreated(order(4, Side::Sell, 1800.0, 0.01));
        let updates = book.apply_to_updates(at(3, ask), instrument).unwrap();
        assert_eq!(
            updates[0]
                .as_order_book_update()
                .unwrap()
                .order_id
                .to_string(),
            "1"
        );
        assert_eq!(book.orders.len(), 2);
    }

    #[test]
    fn taker_order_executed_does_not_emit_trade() {
        let mut book = DrakeOrderBookState::default();
        let updates = book
            .apply_to_updates(
                DrakeRawEvent {
                    timestamp_ns: 1,
                    blockchain_attrs: None,
                    chain_position: None,
                    kind: DrakeRawEventKind::TakerOrderExecuted,
                },
                InstrumentId::from("DRAKE.ETHAUSDP"),
            )
            .unwrap();

        assert!(updates.is_empty());
    }
}
