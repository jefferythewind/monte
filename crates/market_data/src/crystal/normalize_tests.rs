use super::*;
use crate::crystal::event_book::{fill_topic, orders_topic};
use monte_engine::{
    CrystalSourceEventType, MarketDataUpdatePayload, OrderUpdate, SourceEventType, TradeOrderUpdate,
};
use monte_feed::Feed;
use serde_json::json;

fn market() -> CrystalMarket {
    CrystalMarket {
        symbol: "MONUSDC".to_owned(),
        address: "0x39fAE95717cfD4bdA22317F1c124660A166b6BEc".to_owned(),
        base_decimals: 18,
        quote_decimals: 6,
        scale_factor: "1000000000000000000000".to_owned(),
        distance: 100,
        max_levels: 100,
    }
}

fn u256(value: u128) -> Vec<u8> {
    let mut word = vec![0u8; 16];
    word.extend_from_slice(&value.to_be_bytes());
    word
}

fn order_word(flag: u8, price: u128, id: u128, size: u128) -> Vec<u8> {
    let mut word = vec![0u8; 32];
    word[0] = flag << 4;
    word[1..11].copy_from_slice(&price.to_be_bytes()[6..16]);
    word[11..18].copy_from_slice(&id.to_be_bytes()[9..16]);
    word[18..32].copy_from_slice(&size.to_be_bytes()[2..16]);
    word
}

fn orders_updated_log(entries: &[(u8, u128, u128, u128)]) -> serde_json::Value {
    let mut data = u256(32);
    data.extend(u256((entries.len() * 32) as u128));
    for (flag, price, id, size) in entries {
        data.extend(order_word(*flag, *price, *id, *size));
    }
    json!({
        "topics": [orders_topic(), "0xmarket", "0xowner"],
        "data": format!("0x{}", hex::encode(data)),
    })
}

/// `fillAmount` packs what the maker received (high 128 bits) against what it
/// paid out (low 128 bits), in opposite denominations.
fn fill_amount_word(received: u128, fill: u128) -> Vec<u8> {
    let mut word = received.to_be_bytes().to_vec();
    word.extend_from_slice(&fill.to_be_bytes());
    word
}

fn fill_log(
    flag: u8,
    price: u128,
    id: u128,
    remaining: u128,
    received: u128,
    fill: u128,
) -> serde_json::Value {
    let mut data = order_word(flag, price, id, remaining);
    data.extend(fill_amount_word(received, fill));
    json!({
        "topics": [
            fill_topic(),
            "0xmarket",
            "0x00000000000000000000000000000000000000000000000000000000000000ab",
        ],
        "data": format!("0x{}", hex::encode(data)),
    })
}

fn ctx(log_index: u64) -> CrystalBlockContext {
    CrystalBlockContext {
        timestamp_ns: 1_000,
        block_number: 7,
        transaction_index: Some(0),
        log_index,
        transaction_hash: Some("0xdeadbeef".to_owned()),
    }
}

fn approx(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-6,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn normalizes_place_fill_cancel_into_order_by_order_updates() {
    let mut state = CrystalBookState::new(market());
    // Bid id=1 @ 0.02, base 100 (quote size = 100 * 1e6 * 0.02).
    let place_bid = state
        .apply_log(
            &orders_updated_log(&[(2, 20_000_000, 1, 2_000_000)]),
            &ctx(0),
        )
        .unwrap();
    // Ask id=2 @ 0.021, base 50 (base size = 50 * 1e18).
    let place_ask = state
        .apply_log(
            &orders_updated_log(&[(3, 21_000_000, 2, 50_000_000_000_000_000_000)]),
            &ctx(1),
        )
        .unwrap();
    // Taker sell hits the bid for base 30, leaving base 70.
    let fill = state
        .apply_log(
            &fill_log(
                1,
                20_000_000,
                1,
                1_400_000,
                30_030_000_000_000_000_000,
                600_000,
            ),
            &ctx(2),
        )
        .unwrap();
    // Cancel the ask.
    let cancel = state
        .apply_log(&orders_updated_log(&[(1, 21_000_000, 2, 0)]), &ctx(3))
        .unwrap();

    assert_eq!(place_bid.len(), 1);
    assert!(matches!(
        place_bid[0].header.source_event_type,
        SourceEventType::Crystal(CrystalSourceEventType::OrderPlaced)
    ));
    let obu = place_bid[0].as_order_book_update().unwrap();
    assert_eq!(obu.book_update.side, Side::Buy);
    approx(obu.book_update.price, 0.02);
    approx(obu.book_update.qty_before, 0.0);
    approx(obu.book_update.qty_after, 100.0);
    approx(obu.order_qty_after, 100.0);
    assert_eq!(obu.order_id.as_str(), "20000000:1");

    assert!(matches!(
        place_ask[0].payload,
        MarketDataUpdatePayload::Order(OrderUpdate::Add(_))
    ));

    assert_eq!(fill.len(), 1);
    let MarketDataUpdatePayload::TradeOrder(TradeOrderUpdate::Crystal(f)) = &fill[0].payload else {
        panic!("expected crystal trade order");
    };
    assert_eq!(f.maker_side, Side::Buy);
    assert_eq!(f.taker_side, Side::Sell);
    approx(f.filled_size, 30.0);
    approx(f.remaining_size, 70.0);
    approx(f.trade_update.size, 30.0);
    assert_eq!(f.trade_update.side, Side::Sell);
    approx(f.order_book_update.order_qty_after, 70.0);
    approx(f.order_book_update.book_update.qty_before, 100.0);
    approx(f.order_book_update.book_update.qty_after, 70.0);
    approx(f.notional, 0.02 * 30.0);
    assert_eq!(f.maker, "0x00000000000000000000000000000000000000ab");
    // The maker paid 0.6 quote and got base worth 0.6006 back: a rebate.
    assert_eq!(f.received_size_raw, Some(30_030_000_000_000_000_000));
    approx(f.fee_quote.unwrap(), -0.0006);

    assert!(matches!(
        cancel[0].header.source_event_type,
        SourceEventType::Crystal(CrystalSourceEventType::OrderCanceled)
    ));
    approx(
        cancel[0].as_order_book_update().unwrap().order_qty_after,
        0.0,
    );

    // Apply the whole sequence to a Feed and confirm the resulting book.
    let mut feed = Feed::new("CRYSTAL.MONUSDC");
    for updates in [place_bid, place_ask, fill, cancel] {
        for update in updates {
            if let Some(obu) = update.as_order_book_update() {
                feed.apply_order_book_update(obu);
            }
        }
    }
    approx(feed.buy_book().quantity_at(0.02), 70.0);
    approx(feed.sell_book().quantity_at(0.021), 0.0);
}

#[test]
fn fill_for_untracked_order_still_prints_trade() {
    let mut state = CrystalBookState::new(market());
    let updates = state
        .apply_log(
            &fill_log(1, 20_000_000, 999, 0, 30_030_000_000_000_000_000, 600_000),
            &ctx(0),
        )
        .unwrap();
    assert_eq!(updates.len(), 1);
    // Untracked maker order: emit a plain public trade, no book mutation.
    assert!(matches!(
        updates[0].payload,
        MarketDataUpdatePayload::PublicTrade(_)
    ));
    approx(updates[0].as_trade_update().unwrap().size, 30.0);
}

/// The maker fee is the gap between what the maker paid out and what it took
/// in, valued at the fill price, and it is the only thing the high half of
/// `fillAmount` is good for. Crystal pays a rebate, so the fee is negative.
#[test]
fn maker_fee_comes_from_what_the_maker_received() {
    let mut state = CrystalBookState::new(market());
    // Bid id=1 @ 0.02 for base 100, ask id=2 @ 0.02 for base 100.
    state
        .apply_log(
            &orders_updated_log(&[(2, 20_000_000, 1, 2_000_000)]),
            &ctx(0),
        )
        .unwrap();
    state
        .apply_log(
            &orders_updated_log(&[(3, 20_000_000, 2, 100_000_000_000_000_000_000)]),
            &ctx(1),
        )
        .unwrap();

    // Taker sell: the maker bid pays 0.6 quote and receives base 30.03.
    let bid_fill = state
        .apply_log(
            &fill_log(
                1,
                20_000_000,
                1,
                1_400_000,
                30_030_000_000_000_000_000,
                600_000,
            ),
            &ctx(2),
        )
        .unwrap();
    // Taker buy: the maker ask pays base 30 and receives 0.6006 quote.
    let ask_fill = state
        .apply_log(
            &fill_log(
                0,
                20_000_000,
                2,
                70_000_000_000_000_000_000,
                600_600,
                30_000_000_000_000_000_000,
            ),
            &ctx(3),
        )
        .unwrap();

    for (updates, side) in [(bid_fill, Side::Buy), (ask_fill, Side::Sell)] {
        let MarketDataUpdatePayload::TradeOrder(TradeOrderUpdate::Crystal(f)) = &updates[0].payload
        else {
            panic!("expected crystal trade order");
        };
        assert_eq!(f.maker_side, side);
        approx(f.filled_size, 30.0);
        // Both sides are the same trade seen from opposite books: 10 bp back
        // on a 0.6 quote notional.
        approx(f.fee_quote.unwrap(), -0.0006);
    }
}

/// A bid left resting after its cancel was missed is proved stale by a new
/// ask below it. The book drops it, publishing nothing for the removal, so the
/// snapshot does not restore what every consumer's feed removed.
#[test]
fn a_resting_order_drops_the_stale_orders_it_crosses_from_the_snapshot() {
    let mut state = CrystalBookState::new(market());
    state
        .apply_log(
            &orders_updated_log(&[(2, 22_000_000, 1, 2_200_000), (2, 19_000_000, 2, 1_900_000)]),
            &ctx(0),
        )
        .unwrap();

    let placed = state
        .apply_log(
            &orders_updated_log(&[(3, 21_000_000, 3, 50_000_000_000_000_000_000)]),
            &ctx(1),
        )
        .unwrap();

    assert_eq!(placed.len(), 1, "only the new ask is published");
    let resting: Vec<(Side, u128)> = state
        .orders()
        .iter()
        .map(|order| (order.side, order.price_raw))
        .collect();
    assert_eq!(resting, [(Side::Buy, 19_000_000), (Side::Sell, 21_000_000)]);
}

fn ctx_tx(block_number: u64, transaction_index: u64, log_index: u64) -> CrystalBlockContext {
    CrystalBlockContext {
        timestamp_ns: 1_000,
        block_number,
        transaction_index: Some(transaction_index),
        log_index,
        transaction_hash: Some(format!("0x{block_number:x}{transaction_index:x}")),
    }
}

/// Crystal buffers `OrdersUpdated` until the end of a call, so a `Fill` for a
/// newly placed order can arrive before its `Place` entry in the same
/// transaction. The partial fill seeds the post-fill remainder and suppresses
/// the deferred `Place` so the original size does not overwrite it.
#[test]
fn partial_fill_before_deferred_place_keeps_net_remainder() {
    let mut state = CrystalBookState::new(market());
    // Ask id=1 @ 0.022: Fill 2 MON leaving 3 MON, then deferred Place for 5 MON.
    let fill = state
        .apply_log(
            &fill_log(
                0,
                22_000_000,
                1,
                3_000_000_000_000_000_000,
                44_002,
                2_000_000_000_000_000_000,
            ),
            &ctx_tx(110, 0, 0),
        )
        .unwrap();
    let place = state
        .apply_log(
            &orders_updated_log(&[(3, 22_000_000, 1, 5_000_000_000_000_000_000)]),
            &ctx_tx(110, 0, 2),
        )
        .unwrap();

    assert_eq!(fill.len(), 1);
    let MarketDataUpdatePayload::TradeOrder(TradeOrderUpdate::Crystal(f)) = &fill[0].payload else {
        panic!("expected crystal trade order");
    };
    approx(f.filled_size, 2.0);
    approx(f.remaining_size, 3.0);
    approx(f.order_book_update.book_update.qty_before, 0.0);
    approx(f.order_book_update.book_update.qty_after, 3.0);
    approx(f.order_book_update.order_qty_after, 3.0);
    assert!(place.is_empty(), "deferred Place should be suppressed");

    let orders = state.orders();
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].side, Side::Sell);
    assert_eq!(orders[0].price_raw, 22_000_000);
    assert_eq!(orders[0].order_id, 1);
    assert_eq!(orders[0].size_raw, 3_000_000_000_000_000_000);

    let mut feed = Feed::new("CRYSTAL.MONUSDC");
    for update in fill.into_iter().chain(place) {
        if let Some(obu) = update.as_order_book_update() {
            feed.apply_order_book_update(obu);
        }
    }
    approx(feed.sell_book().quantity_at(0.022), 3.0);
}

/// A full fill (`remaining_raw == 0`) before a deferred `Place` in the same
/// transaction must not resurrect ghost liquidity when the buffered `Place`
/// arrives.
#[test]
fn full_fill_before_deferred_place_leaves_no_ghost_liquidity() {
    let mut state = CrystalBookState::new(market());
    let fill = state
        .apply_log(
            &fill_log(0, 22_000_000, 1, 0, 110_005, 5_000_000_000_000_000_000),
            &ctx_tx(110, 0, 0),
        )
        .unwrap();
    let place = state
        .apply_log(
            &orders_updated_log(&[(3, 22_000_000, 1, 5_000_000_000_000_000_000)]),
            &ctx_tx(110, 0, 1),
        )
        .unwrap();

    assert_eq!(fill.len(), 1);
    assert!(matches!(
        fill[0].payload,
        MarketDataUpdatePayload::PublicTrade(_)
    ));
    approx(fill[0].as_trade_update().unwrap().size, 5.0);
    assert!(place.is_empty(), "deferred Place should be suppressed");
    assert!(state.orders().is_empty());
}

/// Partial fill followed by a full fill before the deferred `Place` in the same
/// transaction must also leave the book empty.
#[test]
fn partial_then_full_fill_before_deferred_place_leaves_no_ghost_liquidity() {
    let mut state = CrystalBookState::new(market());
    let fill1 = state
        .apply_log(
            &fill_log(
                0,
                22_000_000,
                1,
                3_000_000_000_000_000_000,
                44_002,
                2_000_000_000_000_000_000,
            ),
            &ctx_tx(110, 0, 0),
        )
        .unwrap();
    let fill2 = state
        .apply_log(
            &fill_log(0, 22_000_000, 1, 0, 66_003, 3_000_000_000_000_000_000),
            &ctx_tx(110, 0, 1),
        )
        .unwrap();
    let place = state
        .apply_log(
            &orders_updated_log(&[(3, 22_000_000, 1, 5_000_000_000_000_000_000)]),
            &ctx_tx(110, 0, 2),
        )
        .unwrap();

    assert_eq!(fill1.len(), 1);
    assert_eq!(fill2.len(), 1);
    assert!(place.is_empty());
    assert!(state.orders().is_empty());

    let mut feed = Feed::new("CRYSTAL.MONUSDC");
    for update in fill1.into_iter().chain(fill2).chain(place) {
        if let Some(obu) = update.as_order_book_update() {
            feed.apply_order_book_update(obu);
        }
    }
    approx(feed.sell_book().quantity_at(0.022), 0.0);
}

/// If a newly placed order is partially filled and then decreased or canceled
/// in the same transaction, the buffered `OrdersUpdated` carries `[Place,
/// Decrease/Cancel]`. Skipping only the deferred `Place` lets the subsequent
/// `Decrease` or `Cancel` apply cleanly to the seeded remainder.
#[test]
fn partial_fill_before_deferred_place_and_decrease_or_cancel_nets_cleanly() {
    let mut state = CrystalBookState::new(market());
    let fill = state
        .apply_log(
            &fill_log(
                0,
                22_000_000,
                1,
                3_000_000_000_000_000_000,
                44_002,
                2_000_000_000_000_000_000,
            ),
            &ctx_tx(110, 0, 0),
        )
        .unwrap();
    let batch = state
        .apply_log(
            &orders_updated_log(&[
                (3, 22_000_000, 1, 5_000_000_000_000_000_000),
                (5, 22_000_000, 1, 1_000_000_000_000_000_000),
            ]),
            &ctx_tx(110, 0, 1),
        )
        .unwrap();
    assert_eq!(batch.len(), 1);
    assert!(matches!(
        batch[0].header.source_event_type,
        SourceEventType::Crystal(CrystalSourceEventType::OrderDecreased)
    ));
    approx(
        batch[0].as_order_book_update().unwrap().order_qty_after,
        2.0,
    );
    assert_eq!(state.orders()[0].size_raw, 2_000_000_000_000_000_000);

    // Now test Fill -> [Place, Cancel] for another order.
    let fill2 = state
        .apply_log(
            &fill_log(
                0,
                23_000_000,
                2,
                3_000_000_000_000_000_000,
                46_002,
                2_000_000_000_000_000_000,
            ),
            &ctx_tx(111, 0, 0),
        )
        .unwrap();
    let batch2 = state
        .apply_log(
            &orders_updated_log(&[
                (3, 23_000_000, 2, 5_000_000_000_000_000_000),
                (1, 23_000_000, 2, 3_000_000_000_000_000_000),
            ]),
            &ctx_tx(111, 0, 1),
        )
        .unwrap();
    assert_eq!(batch2.len(), 1);
    assert!(matches!(
        batch2[0].header.source_event_type,
        SourceEventType::Crystal(CrystalSourceEventType::OrderCanceled)
    ));

    let mut feed = Feed::new("CRYSTAL.MONUSDC");
    for update in fill.into_iter().chain(batch).chain(fill2).chain(batch2) {
        if let Some(obu) = update.as_order_book_update() {
            feed.apply_order_book_update(obu);
        }
    }
    approx(feed.sell_book().quantity_at(0.022), 2.0);
    approx(feed.sell_book().quantity_at(0.023), 0.0);
}

/// Deferred-Place suppression is scoped to the current transaction, so reusing
/// the same `(price, cloid)` order key in a later transaction is not dropped.
#[test]
fn untracked_fill_does_not_suppress_place_in_later_transaction() {
    let mut state = CrystalBookState::new(market());
    state
        .apply_log(
            &fill_log(0, 22_000_000, 1, 0, 110_005, 5_000_000_000_000_000_000),
            &ctx_tx(110, 0, 0),
        )
        .unwrap();
    let later_place = state
        .apply_log(
            &orders_updated_log(&[(3, 22_000_000, 1, 7_000_000_000_000_000_000)]),
            &ctx_tx(110, 1, 0),
        )
        .unwrap();

    assert_eq!(later_place.len(), 1);
    assert_eq!(state.orders().len(), 1);
    assert_eq!(state.orders()[0].size_raw, 7_000_000_000_000_000_000);
}

/// Replaying offset 110 of `tests/fixtures/crystal_event_book.json` through the
/// per-order normalizer nets to the same 3 MON ask as `EventBook`.
#[test]
fn fixture_offset_110_fill_before_place_nets_to_event_book() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/crystal_event_book.json"
    ))
    .unwrap();
    let market: CrystalMarket =
        serde_json::from_value(fixture["config"]["markets"][0].clone()).unwrap();
    let block = fixture["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["offset"] == 110)
        .unwrap();

    let mut state = CrystalBookState::new(market);
    let mut feed = Feed::new("CRYSTAL.MONUSDC");
    for (idx, log) in block["logs"].as_array().unwrap().iter().enumerate() {
        for update in state.apply_log(log, &ctx_tx(110, 0, idx as u64)).unwrap() {
            if let Some(obu) = update.as_order_book_update() {
                feed.apply_order_book_update(obu);
            }
        }
    }

    let orders = state.orders();
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].side, Side::Sell);
    assert_eq!(orders[0].price_raw, 22_000_000);
    assert_eq!(orders[0].size_raw, 3_000_000_000_000_000_000);
    approx(feed.sell_book().quantity_at(0.022), 3.0);
}
