use super::*;
use algo_mm_engine::{GenericSourceEventType, SourceEventType};

fn config() -> MarketConfig {
    let unit = Scale {
        numerator: BigUint::from(1u8),
        denominator: BigUint::from(1u8),
    };
    MarketConfig {
        id: 1,
        symbol: "ETHAUSDP".to_owned(),
        order_book_address: [0; 20],
        price_scale: unit.clone(),
        size_scale: unit,
    }
}

fn event(log_index: u64, payload: EventPayload) -> DecodedEvent {
    DecodedEvent {
        contract_kind: ContractKind::Trading,
        contract_address: [0; 20],
        block_number: 10,
        transaction_index: 0,
        log_index,
        timestamp_ns: 1_000,
        transaction_hash: [1; 32],
        payload,
    }
}

fn created(order_id: u64, side: Side, price: u64, posted: u64) -> EventPayload {
    EventPayload::LimitOrderCreated(LimitOrderCreated {
        portfolio: [2; 20],
        order_id,
        inst_id: 1,
        side,
        total_size_raw: BigUint::from(posted.max(1)),
        posted_size_raw: BigUint::from(posted),
        limit_price_raw: BigUint::from(price),
        reduce_only: false,
    })
}

/// Apply `payload` the way recording does: stale orders out, then the event.
fn record(book: &mut DrakeMarketState, log_index: u64, payload: EventPayload) -> Vec<String> {
    let event = event(log_index, payload);
    let config = config();
    let mut updates = book.remove_stale_orders(&config, &event, true);
    updates.extend(book.live_event_updates(&config, &event).unwrap());
    book.apply(&config, &event);
    updates
        .iter()
        .map(|update| update.as_order_book_update().unwrap().order_id.to_string())
        .collect()
}

#[test]
fn crossing_evidence_removes_stale_orders_before_the_event() {
    let mut book = DrakeMarketState::new(1);
    record(&mut book, 0, created(1, Side::Sell, 1_790, 5));
    record(&mut book, 1, created(2, Side::Sell, 1_810, 5));

    // A bid resting at 1800 proves the 1790 ask gone, not the 1810 one.
    assert_eq!(
        record(&mut book, 2, created(3, Side::Buy, 1_800, 5)),
        ["1", "3"]
    );
    assert!(!book.orders.contains_key(&1));
    assert_eq!(book.orders.len(), 2);

    // A bid filled in full on arrival rests nothing, so proves nothing.
    record(&mut book, 3, created(4, Side::Sell, 1_805, 5));
    assert_eq!(
        record(&mut book, 4, created(5, Side::Buy, 1_808, 0)),
        Vec::<String>::new()
    );
    assert!(book.orders.contains_key(&4));

    // A buy filling ask 2 at 1810 proves the 1805 ask gone, and keeps ask 2.
    let fill = EventPayload::MakerOrderMatched(MakerOrderMatched {
        order_id: 2,
        portfolio: [2; 20],
        taker_portfolio: [3; 20],
        inst_id: 1,
        order_side: Side::Sell,
        size_raw: BigUint::from(1u8),
        price_raw: BigUint::from(1_810u64),
    });
    assert_eq!(record(&mut book, 5, fill), ["4", "2"]);
    assert_eq!(book.orders.len(), 2);
}

#[test]
fn a_removal_is_a_level_update_and_a_late_cancel_still_finds_its_market() {
    let mut book = DrakeMarketState::new(1);
    record(&mut book, 0, created(1, Side::Sell, 1_790, 5));
    let config = config();
    let placed = event(1, created(3, Side::Buy, 1_800, 5));
    let updates = book.remove_stale_orders(&config, &placed, true);
    assert_eq!(
        updates[0].header.source_event_type,
        SourceEventType::Generic(GenericSourceEventType::LevelUpdate)
    );
    let removal = updates[0].as_order_book_update().unwrap();
    assert_eq!(removal.order_qty_after, 0.0);
    assert_eq!(
        (
            removal.book_update.qty_before,
            removal.book_update.qty_after
        ),
        (5.0, 0.0)
    );

    // A cancel names no market; the book still claims the order it removed,
    // until the cancel arrives.
    assert!(book.knows_order(1));
    let cancel = EventPayload::OrderCancelled(OrderCancelled { order_id: 1 });
    assert_eq!(record(&mut book, 2, cancel), Vec::<String>::new());
    assert!(!book.knows_order(1));
}
