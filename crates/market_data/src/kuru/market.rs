use super::*;
use algo_mm_core::{InstrumentId, Side as CoreSide};

pub(super) struct MarketRuntime {
    pub(super) config: MarketConfig,
    pub(super) params: MarketParams,
    pub(super) publisher: BestEffortNatsPublisher,
    pub(super) publisher_session_id: String,
    pub(super) live_sequence_number: i64,
    pub(super) orders: HashMap<u64, ActiveOrder>,
    pub(super) normalizer: KuruBookState,
    pub(super) last_position: Option<PersistedPosition>,
    pub(super) last_snapshot_minute_ns: Option<i64>,
    pub(super) incremental_writer: RotatingAvroWriter,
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

    pub(super) fn publish_live_incremental_event(&mut self, event: &DecodedEvent) {
        match self.live_incremental_updates(event) {
            Ok(updates) => {
                self.publish_live_updates(event.timestamp_ns, event.received_timestamp_ns, updates)
            }
            Err(error) => eprintln!(
                "failed to build Kuru live market-data update for {}: {error:#}",
                self.config.symbol
            ),
        }
    }

    pub(super) fn publish_live_snapshot(&mut self, snapshot_time_ns: i64) {
        match self.live_snapshot_update() {
            Ok(update) => self.publish_live_updates(
                snapshot_time_ns,
                live_received_timestamp_ns(snapshot_time_ns),
                vec![update],
            ),
            Err(error) => eprintln!(
                "failed to build Kuru live market-data snapshot for {}: {error:#}",
                self.config.symbol
            ),
        }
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
            "KURU",
            live_instrument_symbol(&self.config.symbol),
            sequence_number,
            &self.publisher_session_id,
            timestamp_ns,
            received_timestamp_ns,
        )
        .with_market_type("spot");
        self.publisher.publish_envelope(meta, updates);
    }

    pub(super) fn live_incremental_updates(
        &mut self,
        event: &DecodedEvent,
    ) -> Result<Vec<LiveMarketDataUpdate>> {
        let action = incremental_action_from_decoded_event(event, &self.params)?;
        let instrument = InstrumentId::from(format!(
            "KURU.{}",
            live_instrument_symbol(&self.config.symbol)
        ));
        let updates = self.normalizer.apply_to_updates(
            KuruBookEventKind::Incremental { action },
            event.timestamp_ns,
            Some(blockchain_attrs_from_decoded_event(event)),
            instrument,
        )?;
        Ok(live_updates_from_market_data_updates(updates))
    }

    pub(super) fn live_snapshot_update(&self) -> Result<LiveMarketDataUpdate> {
        let mut bid_levels: BTreeMap<u64, BigUint> = BTreeMap::new();
        let mut ask_levels: BTreeMap<u64, BigUint> = BTreeMap::new();
        for order in self.orders.values() {
            let levels = match order.side {
                Side::Buy => &mut bid_levels,
                Side::Sell => &mut ask_levels,
            };
            let entry = levels.entry(order.price_raw).or_insert_with(BigUint::zero);
            *entry += &order.size_raw;
        }
        let bids = bid_levels
            .iter()
            .rev()
            .map(|(price_raw, size_raw)| {
                Ok(LiveBookLevel::new(
                    price_raw_to_f64(*price_raw, self.params.price_precision)?,
                    scaled_biguint_to_f64(size_raw, &self.params.size_precision)?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let asks = ask_levels
            .iter()
            .map(|(price_raw, size_raw)| {
                Ok(LiveBookLevel::new(
                    price_raw_to_f64(*price_raw, self.params.price_precision)?,
                    scaled_biguint_to_f64(size_raw, &self.params.size_precision)?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(LiveMarketDataUpdate::BookSnapshot { bids, asks })
    }
}

fn live_received_timestamp_ns(fallback: i64) -> i64 {
    Utc::now().timestamp_nanos_opt().unwrap_or(fallback)
}

pub(super) fn normalizer_from_active_orders<'a>(
    orders: impl IntoIterator<Item = &'a ActiveOrder>,
    params: &MarketParams,
) -> Result<KuruBookState> {
    let orders = orders
        .into_iter()
        .map(|order| {
            Ok(KuruRestingOrder {
                order_id: i64::try_from(order.order_id)
                    .with_context(|| format!("Kuru order id {} exceeds i64", order.order_id))?,
                side: core_side(order.side),
                price: price_raw_to_f64(order.price_raw, params.price_precision)?,
                size: scaled_biguint_to_f64(&order.size_raw, &params.size_precision)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(KuruBookState::from_orders(orders))
}

fn incremental_action_from_decoded_event(
    event: &DecodedEvent,
    params: &MarketParams,
) -> Result<KuruIncrementalAction> {
    match &event.payload {
        EventPayload::OrderCreated {
            source_event_type,
            order_id,
            owner,
            side,
            price_raw,
            size_raw,
            flipped_id,
            flipped_price_raw,
        } => Ok(KuruIncrementalAction::OrderCreated(
            KuruOrderCreatedAction {
                source_event_type: engine_kuru_source_event_type(*source_event_type),
                resting_order: KuruRestingOrder {
                    order_id: i64::try_from(*order_id)
                        .with_context(|| format!("Kuru order id {order_id} exceeds i64"))?,
                    side: core_side(*side),
                    price: price_raw_to_f64(*price_raw, params.price_precision)?,
                    size: scaled_biguint_to_f64(size_raw, &params.size_precision)?,
                },
                owner: address_hex(owner),
                price_raw: i64::try_from(*price_raw)
                    .with_context(|| format!("Kuru price raw {price_raw} exceeds i64"))?,
                size_raw: size_raw.to_str_radix(10),
                flipped_id: i64::try_from(*flipped_id)
                    .with_context(|| format!("Kuru flipped id {flipped_id} exceeds i64"))?,
                flipped_price_raw: i64::try_from(*flipped_price_raw).with_context(|| {
                    format!("Kuru flipped price raw {flipped_price_raw} exceeds i64")
                })?,
                flipped_price: price_raw_to_f64(*flipped_price_raw, params.price_precision)?,
            },
        )),
        EventPayload::OrderCanceled {
            order_id,
            owner,
            side,
            price_raw,
            size_raw,
        } => Ok(KuruIncrementalAction::OrderCanceled(
            KuruOrderCanceledAction {
                order_id: i64::try_from(*order_id)
                    .with_context(|| format!("Kuru order id {order_id} exceeds i64"))?,
                owner: address_hex(owner),
                side: core_side(*side),
                price_raw: i64::try_from(*price_raw)
                    .with_context(|| format!("Kuru price raw {price_raw} exceeds i64"))?,
                price: price_raw_to_f64(*price_raw, params.price_precision)?,
                size_raw: size_raw.to_str_radix(10),
                size: scaled_biguint_to_f64(size_raw, &params.size_precision)?,
            },
        )),
        EventPayload::Trade {
            order_id,
            side,
            maker,
            taker,
            price_raw,
            filled_size_raw,
            remaining_size_raw,
        } => {
            let price_scale = pow10_biguint(18);
            let notional_scale = &params.size_precision * &price_scale;
            let notional_raw = filled_size_raw * price_raw;
            Ok(KuruIncrementalAction::Trade(KuruTradeAction {
                order_id: i64::try_from(*order_id)
                    .with_context(|| format!("Kuru order id {order_id} exceeds i64"))?,
                taker_side: core_side(*side),
                price: scaled_biguint_to_f64(price_raw, &price_scale)?,
                maker: address_hex(maker),
                taker: address_hex(taker),
                price_raw: price_raw.to_str_radix(10),
                filled_size_raw: filled_size_raw.to_str_radix(10),
                filled_size: scaled_biguint_to_f64(filled_size_raw, &params.size_precision)?,
                remaining_size_raw: remaining_size_raw.to_str_radix(10),
                remaining_size: scaled_biguint_to_f64(remaining_size_raw, &params.size_precision)?,
                notional: scaled_biguint_to_f64(&notional_raw, &notional_scale)?,
            }))
        }
    }
}

fn blockchain_attrs_from_decoded_event(event: &DecodedEvent) -> algo_mm_feed::BlockchainAttrs {
    algo_mm_feed::BlockchainAttrs::new(event.block_number, event.transaction_index, event.log_index)
        .with_transaction_hash(hash_hex(&event.transaction_hash))
}

fn engine_kuru_source_event_type(
    source_event_type: SourceEventType,
) -> algo_mm_engine::KuruSourceEventType {
    match source_event_type {
        SourceEventType::OrderCreated => algo_mm_engine::KuruSourceEventType::OrderCreated,
        SourceEventType::FlipOrderCreated => algo_mm_engine::KuruSourceEventType::FlipOrderCreated,
        SourceEventType::FlippedOrderCreated => {
            algo_mm_engine::KuruSourceEventType::FlippedOrderCreated
        }
        SourceEventType::OrderCanceled => algo_mm_engine::KuruSourceEventType::OrderCanceled,
        SourceEventType::Trade => algo_mm_engine::KuruSourceEventType::Trade,
    }
}

fn core_side(side: Side) -> CoreSide {
    match side {
        Side::Buy => CoreSide::Buy,
        Side::Sell => CoreSide::Sell,
    }
}
