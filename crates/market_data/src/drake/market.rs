use super::*;
use crate::live_publish::live_updates_from_market_data_updates;
use algo_mm_core::{InstrumentId, Side as CoreSide, Timestamp};
use algo_mm_engine::{
    DrakeAddOrderUpdate, DrakeCancelOrderUpdate, DrakeChangeOrderUpdate, DrakeSourceEventType,
    DrakeTradeOrderUpdate, MarketDataUpdate,
};
use algo_mm_feed::{BlockchainAttrs, BookUpdate, OrderBookUpdate, TradeUpdate};

pub(super) struct MarketRuntime {
    pub(super) config: MarketConfig,
    pub(super) publisher: BestEffortNatsPublisher,
    pub(super) publisher_session_id: String,
    pub(super) live_sequence_number: i64,
    pub(super) orders: HashMap<u64, ActiveOrder>,
    pub(super) next_queue_sequence: u64,
    pub(super) last_position: Option<PersistedPosition>,
    pub(super) last_snapshot_minute_ns: Option<i64>,
    pub(super) event_writer: RotatingAvroWriter,
    pub(super) snapshot_writer: RotatingAvroWriter,
}

impl MarketRuntime {
    pub(super) fn next_snapshot_boundary(&mut self, target_minute_ns: i64) -> bool {
        let next = self
            .last_snapshot_minute_ns
            .unwrap_or(target_minute_ns - MINUTE_NS)
            + MINUTE_NS;
        if next <= target_minute_ns {
            self.last_snapshot_minute_ns = Some(next);
            return true;
        }
        false
    }

    pub(super) fn publish_live_updates(
        &mut self,
        timestamp_ns: i64,
        received_timestamp_ns: i64,
        updates: Vec<LiveMarketDataUpdate>,
    ) {
        let sequence_number = self.live_sequence_number;
        self.live_sequence_number += 1;
        let meta = LiveEnvelopeMeta::new(
            "DRAKE",
            self.config.symbol.clone(),
            sequence_number,
            &self.publisher_session_id,
            timestamp_ns,
            received_timestamp_ns,
        )
        .with_market_type("perp");
        self.publisher.publish_envelope(meta, updates);
    }

    pub(super) fn publish_live_snapshot(&mut self, snapshot_time_ns: i64) {
        match self.live_snapshot_update() {
            Ok(update) => self.publish_live_updates(
                snapshot_time_ns,
                live_received_timestamp_ns(snapshot_time_ns),
                vec![update],
            ),
            Err(error) => eprintln!(
                "failed to build Drake live market-data snapshot for {}: {error:#}",
                self.config.symbol
            ),
        }
    }

    pub(super) fn live_event_updates(
        &self,
        event: &DecodedEvent,
    ) -> Result<Vec<LiveMarketDataUpdate>> {
        match &event.payload {
            EventPayload::LimitOrderCreated(created) => {
                if created.posted_size_raw.is_zero() {
                    return Ok(Vec::new());
                }
                let Some(side) = created.side.known() else {
                    return Ok(Vec::new());
                };
                let size =
                    scaled_biguint_to_f64(&created.posted_size_raw, &self.config.size_scale)?;
                let price =
                    scaled_biguint_to_f64(&created.limit_price_raw, &self.config.price_scale)?;
                let qty_before = self.quantity_at(venue_side(side), price)?;
                let previous_order = self.orders.get(&created.order_id).filter(|previous| {
                    previous.side != venue_side(side)
                        || previous.price_raw != created.limit_price_raw
                });
                let previous_order_price = previous_order
                    .map(|previous| {
                        scaled_biguint_to_f64(&previous.price_raw, &self.config.price_scale)
                    })
                    .transpose()?;
                let previous_location =
                    previous_order.and_then(|_| previous_order_price.map(|price| (side, price)));
                let previous_same_location_size = self
                    .orders
                    .get(&created.order_id)
                    .filter(|previous| {
                        previous.side == venue_side(side)
                            && previous.price_raw == created.limit_price_raw
                    })
                    .map(|previous| {
                        scaled_biguint_to_f64(&previous.size_raw, &self.config.size_scale)
                    })
                    .transpose()?
                    .unwrap_or(0.0);
                let qty_after = (qty_before - previous_same_location_size + size).max(0.0);
                let order_book_update = order_book_update(
                    event.timestamp_ns,
                    side,
                    price,
                    qty_before,
                    qty_after,
                    created.order_id,
                    size,
                    previous_location,
                    blockchain_attrs_from_event(event),
                )?;
                Ok(live_updates_from_market_data_updates(vec![
                    MarketDataUpdate::drake_add_order(
                        self.instrument_id(),
                        DrakeAddOrderUpdate {
                            order_book_update,
                            order_id: created.order_id,
                            portfolio: Some(address_hex(&created.portfolio)),
                            side: core_side(side),
                            price_raw: created.limit_price_raw.to_string(),
                            price,
                            size_raw: created.posted_size_raw.to_string(),
                            size,
                        },
                    ),
                ]))
            }
            EventPayload::LimitOrderModified(modified) => {
                let Some(order) = self.orders.get(&modified.order_id) else {
                    return Ok(Vec::new());
                };
                let Some(side) = order.side.known() else {
                    return Ok(Vec::new());
                };
                let size = scaled_biguint_to_f64(
                    &modified.new_remaining_size_raw,
                    &self.config.size_scale,
                )?;
                let price =
                    scaled_biguint_to_f64(&modified.new_limit_price_raw, &self.config.price_scale)?;
                let previous_order_price = (order.price_raw != modified.new_limit_price_raw)
                    .then(|| scaled_biguint_to_f64(&order.price_raw, &self.config.price_scale))
                    .transpose()?;
                let qty_before = self.quantity_at(venue_side(side), price)?;
                let previous_same_location_size = (order.price_raw == modified.new_limit_price_raw)
                    .then(|| scaled_biguint_to_f64(&order.size_raw, &self.config.size_scale))
                    .transpose()?
                    .unwrap_or(0.0);
                let qty_after = (qty_before - previous_same_location_size + size).max(0.0);
                let previous_location =
                    previous_order_price.map(|previous_price| (side, previous_price));
                let order_book_update = order_book_update(
                    event.timestamp_ns,
                    side,
                    price,
                    qty_before,
                    qty_after,
                    modified.order_id,
                    size,
                    previous_location,
                    blockchain_attrs_from_event(event),
                )?;
                Ok(live_updates_from_market_data_updates(vec![
                    MarketDataUpdate::drake_change_order(
                        self.instrument_id(),
                        DrakeChangeOrderUpdate {
                            order_book_update,
                            order_id: modified.order_id,
                            portfolio: Some(address_hex(&order.portfolio)),
                            side: core_side(side),
                            price_raw: modified.new_limit_price_raw.to_string(),
                            price,
                            size_raw: modified.new_remaining_size_raw.to_string(),
                            size,
                        },
                    ),
                ]))
            }
            EventPayload::OrderCancelled(cancelled) => self.live_order_removal(
                event,
                cancelled.order_id,
                DrakeSourceEventType::OrderCancelled,
            ),
            EventPayload::OrderRejectedAndRemoved(rejected) => self.live_order_removal(
                event,
                rejected.order_id,
                DrakeSourceEventType::OrderRejectedAndRemoved,
            ),
            EventPayload::OrderStateChanged(changed)
                if changed.new_state == TERMINAL_ORDER_STATE =>
            {
                self.live_order_removal(
                    event,
                    changed.order_id,
                    DrakeSourceEventType::OrderStateChanged,
                )
            }
            EventPayload::MakerOrderMatched(fill) => {
                let Some(order) = self.orders.get(&fill.order_id) else {
                    return Ok(Vec::new());
                };
                let remaining = if fill.size_raw >= order.size_raw {
                    BigUint::zero()
                } else {
                    &order.size_raw - &fill.size_raw
                };
                let remaining_size = scaled_biguint_to_f64(&remaining, &self.config.size_scale)?;
                let fill_size = scaled_biguint_to_f64(&fill.size_raw, &self.config.size_scale)?;
                let maker_side = order.side.known().expect("active orders have known sides");
                let book_price = scaled_biguint_to_f64(&order.price_raw, &self.config.price_scale)?;
                let trade_price = scaled_biguint_to_f64(&fill.price_raw, &self.config.price_scale)?;
                let previous_size =
                    scaled_biguint_to_f64(&order.size_raw, &self.config.size_scale)?;
                let qty_before = self.quantity_at(order.side, book_price)?;
                let qty_after = (qty_before - previous_size + remaining_size).max(0.0);
                let order_book_update = order_book_update(
                    event.timestamp_ns,
                    maker_side,
                    book_price,
                    qty_before,
                    qty_after,
                    fill.order_id,
                    remaining_size,
                    None,
                    blockchain_attrs_from_event(event),
                )?;
                Ok(live_updates_from_market_data_updates(vec![
                    MarketDataUpdate::drake_maker_order_matched(
                        self.instrument_id(),
                        DrakeTradeOrderUpdate {
                            order_book_update,
                            trade_update: TradeUpdate::new(
                                timestamp_from_i64(event.timestamp_ns)?,
                                core_side(maker_side.opposite()),
                                trade_price,
                                fill_size,
                            ),
                            order_id: fill.order_id,
                            portfolio: Some(address_hex(&fill.portfolio)),
                            maker_side: core_side(maker_side),
                            taker_side: core_side(maker_side.opposite()),
                            price_raw: fill.price_raw.to_string(),
                            price: trade_price,
                            filled_size_raw: fill.size_raw.to_string(),
                            filled_size: fill_size,
                            remaining_size_raw: Some(remaining.to_string()),
                            remaining_size: Some(remaining_size),
                        },
                    ),
                ]))
            }
            EventPayload::TriggerOrderCreated(_)
            | EventPayload::TakerOrderExecuted(_)
            | EventPayload::OrderStateChanged(_)
            | EventPayload::OrderSkipped(_) => Ok(Vec::new()),
        }
    }

    pub(super) fn live_snapshot_update(&self) -> Result<LiveMarketDataUpdate> {
        let mut bid_levels: BTreeMap<BigUint, BigUint> = BTreeMap::new();
        let mut ask_levels: BTreeMap<BigUint, BigUint> = BTreeMap::new();
        for order in self.orders.values() {
            let levels = match order.side {
                Side::Buy => &mut bid_levels,
                Side::Sell => &mut ask_levels,
                Side::Unknown(_) => continue,
            };
            let entry = levels
                .entry(order.price_raw.clone())
                .or_insert_with(BigUint::zero);
            *entry += &order.size_raw;
        }
        let bids = bid_levels
            .iter()
            .rev()
            .map(|(price_raw, size_raw)| {
                Ok(LiveBookLevel::new(
                    scaled_biguint_to_f64(price_raw, &self.config.price_scale)?,
                    scaled_biguint_to_f64(size_raw, &self.config.size_scale)?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let asks = ask_levels
            .iter()
            .map(|(price_raw, size_raw)| {
                Ok(LiveBookLevel::new(
                    scaled_biguint_to_f64(price_raw, &self.config.price_scale)?,
                    scaled_biguint_to_f64(size_raw, &self.config.size_scale)?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(LiveMarketDataUpdate::BookSnapshot { bids, asks })
    }

    fn quantity_at(&self, side: Side, price: f64) -> Result<f64> {
        self.orders
            .values()
            .filter(|order| order.side == side)
            .map(|order| {
                let order_price =
                    scaled_biguint_to_f64(&order.price_raw, &self.config.price_scale)?;
                if order_price == price {
                    scaled_biguint_to_f64(&order.size_raw, &self.config.size_scale)
                } else {
                    Ok(0.0)
                }
            })
            .sum()
    }

    pub(super) fn insert_order(&mut self, event: &DecodedEvent, order: &LimitOrderCreated) {
        let Some(side) = order.side.known() else {
            eprintln!(
                "Drake skipping order {} with unknown side {} on {}",
                order.order_id,
                order.side.label(),
                self.config.symbol
            );
            return;
        };
        if order.posted_size_raw.is_zero() {
            self.orders.remove(&order.order_id);
            return;
        }
        let queue_sequence = self.allocate_queue_sequence();
        self.orders.insert(
            order.order_id,
            ActiveOrder {
                order_id: order.order_id,
                portfolio: order.portfolio,
                side: match side {
                    KnownSide::Buy => Side::Buy,
                    KnownSide::Sell => Side::Sell,
                },
                price_raw: order.limit_price_raw.clone(),
                size_raw: order.posted_size_raw.clone(),
                reduce_only: order.reduce_only,
                queue_sequence,
                last_block_number: event.block_number,
                last_transaction_hash: event.transaction_hash,
                last_log_index: event.log_index,
                last_timestamp_ns: event.timestamp_ns,
            },
        );
    }

    pub(super) fn modify_order(&mut self, event: &DecodedEvent, modified: &LimitOrderModified) {
        let mut should_remove = false;
        let next_sequence = self.next_queue_sequence;
        if let Some(order) = self.orders.get_mut(&modified.order_id) {
            if order.price_raw != modified.new_limit_price_raw {
                order.queue_sequence = next_sequence;
                self.next_queue_sequence = self.next_queue_sequence.saturating_add(1);
            }
            order.price_raw = modified.new_limit_price_raw.clone();
            order.size_raw = modified.new_remaining_size_raw.clone();
            order.last_block_number = event.block_number;
            order.last_transaction_hash = event.transaction_hash;
            order.last_log_index = event.log_index;
            order.last_timestamp_ns = event.timestamp_ns;
            should_remove = order.size_raw.is_zero();
        }
        if should_remove {
            self.orders.remove(&modified.order_id);
        }
    }

    pub(super) fn fill_order(&mut self, event: &DecodedEvent, fill: &MakerOrderMatched) {
        let mut should_remove = false;
        if let Some(order) = self.orders.get_mut(&fill.order_id) {
            if fill.size_raw >= order.size_raw {
                should_remove = true;
            } else {
                order.size_raw -= &fill.size_raw;
                order.last_block_number = event.block_number;
                order.last_transaction_hash = event.transaction_hash;
                order.last_log_index = event.log_index;
                order.last_timestamp_ns = event.timestamp_ns;
            }
        }
        if should_remove {
            self.orders.remove(&fill.order_id);
        }
    }

    pub(super) fn remove_order(&mut self, order_id: u64) -> bool {
        self.orders.remove(&order_id).is_some()
    }

    pub(super) fn seed_orders(
        &mut self,
        orders: Vec<HistoricalBookOrder>,
        block_number: u64,
        timestamp_ns: i64,
    ) -> usize {
        let mut inserted = 0;
        for order in orders {
            if order.size_raw.is_zero() {
                continue;
            }
            let queue_sequence = self.allocate_queue_sequence();
            self.orders.insert(
                order.order_id,
                ActiveOrder {
                    order_id: order.order_id,
                    portfolio: order.portfolio,
                    side: match order.side {
                        KnownSide::Buy => Side::Buy,
                        KnownSide::Sell => Side::Sell,
                    },
                    price_raw: order.price_raw,
                    size_raw: order.size_raw,
                    reduce_only: false,
                    queue_sequence,
                    last_block_number: block_number,
                    last_transaction_hash: [0u8; 32],
                    last_log_index: 0,
                    last_timestamp_ns: timestamp_ns,
                },
            );
            inserted += 1;
        }
        inserted
    }

    fn live_order_removal(
        &self,
        event: &DecodedEvent,
        order_id: u64,
        source_event_type: DrakeSourceEventType,
    ) -> Result<Vec<LiveMarketDataUpdate>> {
        let Some(order) = self.orders.get(&order_id) else {
            return Ok(Vec::new());
        };
        let Some(side) = order.side.known() else {
            return Ok(Vec::new());
        };
        let price = scaled_biguint_to_f64(&order.price_raw, &self.config.price_scale)?;
        let order_size = scaled_biguint_to_f64(&order.size_raw, &self.config.size_scale)?;
        let qty_before = self.quantity_at(order.side, price)?;
        let qty_after = (qty_before - order_size).max(0.0);
        let order_book_update = order_book_update(
            event.timestamp_ns,
            side,
            price,
            qty_before,
            qty_after,
            order_id,
            0.0,
            None,
            blockchain_attrs_from_event(event),
        )?;
        Ok(live_updates_from_market_data_updates(vec![
            MarketDataUpdate::drake_cancel_order(
                self.instrument_id(),
                source_event_type,
                DrakeCancelOrderUpdate {
                    order_book_update,
                    order_id,
                    portfolio: Some(address_hex(&order.portfolio)),
                    side: core_side(side),
                    price_raw: order.price_raw.to_string(),
                    price,
                    size_raw: order.size_raw.to_string(),
                    size: order_size,
                },
            ),
        ]))
    }

    pub(super) fn allocate_queue_sequence(&mut self) -> u64 {
        let sequence = self.next_queue_sequence;
        self.next_queue_sequence = self.next_queue_sequence.saturating_add(1);
        sequence
    }

    fn instrument_id(&self) -> InstrumentId {
        InstrumentId::from(format!("DRAKE.{}", self.config.symbol.to_ascii_uppercase()))
    }
}

fn order_book_update(
    timestamp_ns: i64,
    side: KnownSide,
    price: f64,
    qty_before: f64,
    qty_after: f64,
    order_id: u64,
    order_qty_after: f64,
    previous_location: Option<(KnownSide, f64)>,
    attrs: BlockchainAttrs,
) -> Result<OrderBookUpdate> {
    let mut update = OrderBookUpdate::new(
        BookUpdate::new(
            timestamp_from_i64(timestamp_ns)?,
            core_side(side),
            price,
            qty_before,
            qty_after,
        ),
        order_id.to_string(),
        order_qty_after,
    )
    .with_blockchain_attrs(attrs);
    if let Some((previous_side, previous_price)) = previous_location {
        update = update.with_previous_order_location(core_side(previous_side), previous_price);
    }
    Ok(update)
}

fn timestamp_from_i64(timestamp_ns: i64) -> Result<Timestamp> {
    Timestamp::try_from(timestamp_ns).context("market-data timestamp is negative")
}

fn live_received_timestamp_ns(fallback: i64) -> i64 {
    Utc::now().timestamp_nanos_opt().unwrap_or(fallback)
}

fn blockchain_attrs_from_event(event: &DecodedEvent) -> BlockchainAttrs {
    BlockchainAttrs::new(event.block_number, event.transaction_index, event.log_index)
        .with_transaction_hash(hash_hex(&event.transaction_hash))
}

fn core_side(side: KnownSide) -> CoreSide {
    match side {
        KnownSide::Buy => CoreSide::Buy,
        KnownSide::Sell => CoreSide::Sell,
    }
}

fn venue_side(side: KnownSide) -> Side {
    match side {
        KnownSide::Buy => Side::Buy,
        KnownSide::Sell => Side::Sell,
    }
}
