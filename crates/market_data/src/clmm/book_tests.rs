use super::*;
use crate::clmm::{ClmmMarket, Fees};
use monte_engine::MarketDataUpdatePayload;
use monte_feed::CurveRange;
use num_bigint::BigUint;

/// MON/USDC 0.05% on Uniswap v4, as resolved on mainnet.
pub(crate) fn mon_usdc() -> ClmmMarket {
    ClmmMarket {
        instrument: "UNIV4.143.MONUSDC_500".to_owned(),
        base_decimals: 18,
        quote_decimals: 6,
        fees: Fees::Univ4 { lp_fee: 500 },
    }
}

/// The price a quarter of the way into `tick`.
fn price_in(tick: i32) -> BigUint {
    let lower = sqrt_price_x96_at_tick(tick);
    let upper = sqrt_price_x96_at_tick(tick + 1);
    &lower + (upper - &lower) / 4u32
}

/// A pool at `tick` with `liquidity` over `-324_000..-322_000` and nothing
/// else.
fn pool_at(tick: i32, liquidity: u128) -> PoolState {
    let mut pool = PoolState {
        sqrt_price_x96: price_in(tick),
        tick,
        liquidity: 0,
        protocol_fee: 0,
        net: BTreeMap::new(),
    };
    pool.modify(-324_000, -322_000, liquidity as i128).unwrap();
    pool
}

const L: u128 = 6_000_000_000_000_000_000;
const TICK: i32 = -323_000;

fn ctx(block: u64, log: u64) -> EventContext {
    EventContext {
        timestamp_ns: block * 1_000,
        block_number: block,
        transaction_index: 0,
        log_index: log,
        transaction_hash: format!("0x{block:064x}"),
    }
}

fn book() -> PoolBook {
    PoolBook::new(mon_usdc(), pool_at(TICK, L)).unwrap()
}

fn swap_to(tick: i32, amount0: i128, amount1: i128) -> PoolChange {
    PoolChange::Swap {
        amount0,
        amount1,
        sqrt_price_x96: price_in(tick),
        liquidity: L,
        tick,
    }
}

fn level_changes(updates: &[MarketDataUpdate]) -> Vec<BookUpdate> {
    updates
        .iter()
        .filter_map(MarketDataUpdate::as_multi_level_book_update)
        .flat_map(|update| update.updates.clone())
        .collect()
}

fn best(levels: &Levels, side: Side) -> Level {
    *match side {
        Side::Buy => levels.values().next_back(),
        Side::Sell => levels.values().next(),
    }
    .unwrap()
}

#[test]
fn the_book_shows_each_tick_within_its_depth() {
    let book = book();
    // 500 ticks below plus the one the price is in, and the same above.
    assert_eq!(book.bids().len(), 501);
    assert_eq!(book.asks().len(), 501);
    assert_eq!(*book.bids().keys().next().unwrap(), TICK - 500);
    assert_eq!(*book.asks().keys().next_back().unwrap(), TICK + 500);
}

/// The best bid and ask are the pool's price less and plus its fee, to
/// within the basis point of the tick the price is in.
#[test]
fn the_touch_is_the_price_net_of_the_fee() {
    let book = book();
    let pool_price = sqrt_price(&book.pool().sqrt_price_x96).powi(2) * 1e12;
    let bid = best(book.bids(), Side::Buy);
    let ask = best(book.asks(), Side::Sell);
    assert!(bid.price < ask.price);
    let bps = |price: f64| (price / pool_price - 1.0) * 1e4;
    // Fee 5 bps; the price is a quarter of the way into a 1 bp tick.
    assert!((-5.3..-5.2).contains(&bps(bid.price)), "{}", bps(bid.price));
    assert!((5.7..5.8).contains(&bps(ask.price)), "{}", bps(ask.price));
}

/// What the asks add up to is what the pool sells moving its price over
/// them; the bids, what it buys plus the seller's fee.
#[test]
fn levels_hold_what_the_curve_trades() {
    let book = book();
    let price = sqrt_price(&book.pool().sqrt_price_x96);
    let lower = sqrt_price(&sqrt_price_x96_at_tick(TICK - 500));
    let upper = sqrt_price(&sqrt_price_x96_at_tick(TICK + 501));
    let asks: f64 = book.asks().values().map(|level| level.quantity).sum();
    let bids: f64 = book.bids().values().map(|level| level.quantity).sum();
    let expect_asks = amount0(L as f64, price, upper) / 1e18;
    let expect_bids = amount0(L as f64, lower, price) / 1e18 / 0.9995;
    assert!(
        (asks / expect_asks - 1.0).abs() < 1e-9,
        "{asks} {expect_asks}"
    );
    assert!(
        (bids / expect_bids - 1.0).abs() < 1e-9,
        "{bids} {expect_bids}"
    );
    // At the mainnet pool's liquidity and MON ≈ $0.0092, a basis point holds
    // about 3,100 MON: L * 0.00005 / sqrt(price).
    let one_tick = book.asks()[&(TICK + 1)].quantity;
    assert!((3_000.0..3_200.0).contains(&one_tick), "{one_tick}");
}

#[test]
fn levels_get_worse_away_from_the_touch() {
    let book = book();
    let bids: Vec<f64> = book.bids().values().map(|level| level.price).collect();
    let asks: Vec<f64> = book.asks().values().map(|level| level.price).collect();
    assert!(bids.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(asks.windows(2).all(|pair| pair[0] < pair[1]));
}

/// A swap within the tick changes only that tick's bid and ask, after its
/// trade.
#[test]
fn a_swap_within_a_tick_changes_its_two_levels() {
    let mut book = book();
    let mut event = swap_to(TICK, 1_000_000_000_000_000_000_000, -9_100_000);
    let PoolChange::Swap { sqrt_price_x96, .. } = &mut event else {
        unreachable!()
    };
    *sqrt_price_x96 += 1_000_000_000u64;
    let updates = book.apply(&event, &ctx(1, 0)).unwrap();
    let trade = updates[0].as_trade_update().unwrap();
    assert_eq!(trade.side, Side::Buy);
    assert_eq!(trade.size, 1_000.0);
    assert!((trade.price - 0.0091).abs() < 1e-12);
    let changes = level_changes(&updates);
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert_eq!(changes[0].side, Side::Buy);
    assert_eq!(changes[1].side, Side::Sell);
    // The bid grew and the ask shrank, at unchanged prices.
    assert!(changes[0].qty_after > changes[0].qty_before);
    assert!(changes[1].qty_after < changes[1].qty_before);
    assert_eq!(
        changes[0].blockchain_attrs.as_ref().unwrap().block_number,
        1
    );
}

/// Crossing ticks moves them from one side to the other, and the window's
/// edges along with it.
#[test]
fn a_swap_across_ticks_moves_them_to_the_other_side() {
    let mut book = book();
    let updates = book.apply(&swap_to(TICK + 3, 1, -1), &ctx(1, 0)).unwrap();
    let changes = level_changes(&updates);
    let bids: Vec<_> = changes
        .iter()
        .filter(|change| change.side == Side::Buy)
        .collect();
    let asks: Vec<_> = changes
        .iter()
        .filter(|change| change.side == Side::Sell)
        .collect();
    // Bids: ticks TICK..=TICK+3 change or appear; three fall off the bottom.
    assert_eq!(bids.len(), 4 + 3, "{bids:?}");
    // Asks: ticks TICK..TICK+3 empty and TICK+3 shrinks; three appear on top.
    assert_eq!(asks.len(), 4 + 3, "{asks:?}");
    assert_eq!(book.bids().len(), 501);
    assert!(best(book.bids(), Side::Buy).price < best(book.asks(), Side::Sell).price);
    // Listed best first.
    assert!(bids.windows(2).all(|pair| pair[0].price > pair[1].price));
    assert!(asks.windows(2).all(|pair| pair[0].price < pair[1].price));
}

#[test]
fn a_sell_prints_a_sell() {
    let mut book = book();
    let updates = book
        .apply(
            &swap_to(TICK - 1, -2_000_000_000_000_000_000, 18_000),
            &ctx(1, 0),
        )
        .unwrap();
    let trade = updates[0].as_trade_update().unwrap();
    assert_eq!((trade.side, trade.size), (Side::Sell, 2.0));
    assert!((trade.price - 0.009).abs() < 1e-12);
}

#[test]
fn liquidity_added_in_range_changes_only_its_ticks() {
    let mut book = book();
    let event = PoolChange::Liquidity {
        lower: TICK - 20,
        upper: TICK + 20,
        delta: 1_000_000_000_000_000_000,
    };
    let updates = book.apply(&event, &ctx(1, 0)).unwrap();
    let changes = level_changes(&updates);
    // 20 ticks below, the price's tick on both sides, 19 above.
    assert_eq!(changes.len(), 20 + 2 + 19, "{}", changes.len());
    assert!(
        changes
            .iter()
            .all(|change| change.qty_after > change.qty_before)
    );
    assert_eq!(book.pool().liquidity, L + 1_000_000_000_000_000_000);
}

#[test]
fn liquidity_outside_the_depth_changes_nothing_shown() {
    let mut book = book();
    let event = PoolChange::Liquidity {
        lower: TICK + 600,
        upper: TICK + 700,
        delta: 1_000_000_000_000_000_000,
    };
    assert!(book.apply(&event, &ctx(1, 0)).unwrap().is_empty());
    assert_eq!(book.pool().net.len(), 4);
}

/// A protocol fee moves every level's price, so each is emptied at its old
/// price and filled at its new one.
#[test]
fn a_protocol_fee_reprices_every_level() {
    let mut book = book();
    let before = best(book.bids(), Side::Buy).price;
    let event = PoolChange::ProtocolFee((100 << 12) | 100);
    let changes = level_changes(&book.apply(&event, &ctx(1, 0)).unwrap());
    assert_eq!(changes.len(), 4 * 501);
    assert!(best(book.bids(), Side::Buy).price < before);
}

#[test]
fn the_snapshot_lists_best_first() {
    let book = book();
    let snapshot = book.book_snapshot(7);
    assert_eq!(snapshot.timestamp, 7);
    assert_eq!(snapshot.bids.len(), 501);
    assert_eq!(snapshot.bids[0].price, best(book.bids(), Side::Buy).price);
    assert_eq!(snapshot.asks[0].price, best(book.asks(), Side::Sell).price);
    assert!(snapshot.bids[0].price > snapshot.bids[1].price);
}

/// Applying a batch of changes to the snapshot gives the next snapshot, as
/// a consumer's feed would.
#[test]
fn changes_take_one_snapshot_to_the_next() {
    let mut book = book();
    let seed = book.book_snapshot(0);
    let mut feed = monte_feed::Feed::from_levels("UNIV4.143.MONUSDC_500", seed.bids, seed.asks)
        .with_curves(seed.curves.as_deref());
    for (block, event) in [
        swap_to(TICK + 7, 5, -1),
        swap_to(TICK - 4, -5, 1),
        PoolChange::Liquidity {
            lower: TICK - 30,
            upper: TICK - 10,
            delta: 3_000_000_000_000_000_000,
        },
        PoolChange::ProtocolFee(200),
    ]
    .iter()
    .enumerate()
    {
        for update in book.apply(event, &ctx(block as u64 + 1, 0)).unwrap() {
            if let MarketDataUpdatePayload::Level(_) = &update.payload {
                feed.apply_multi_level_book_update(update.as_multi_level_book_update().unwrap());
            }
        }
        // Price, quantity, and curve range: a feed holds the same levels the
        // recorder drew, ranges included, as a feed seeded from the drawn
        // book's snapshot does.
        let snapshot = book.book_snapshot(0);
        let expected =
            monte_feed::Feed::from_levels("UNIV4.143.MONUSDC_500", snapshot.bids, snapshot.asks)
                .with_curves(snapshot.curves.as_deref());
        let levels = |levels: &std::collections::VecDeque<FeedBookLevel>,
                      curves: &monte_feed::CurveTable|
         -> Vec<(f64, f64, Option<CurveRange>)> {
            levels
                .iter()
                .map(|level| (level.price, level.quantity(), curves.get(level.price)))
                .collect()
        };
        let bids = levels(feed.buy_book().levels(), feed.buy_book().curves());
        let asks = levels(feed.sell_book().levels(), feed.sell_book().curves());
        assert_eq!(
            bids,
            levels(expected.buy_book().levels(), expected.buy_book().curves()),
            "bids after {event:?}"
        );
        assert_eq!(
            asks,
            levels(expected.sell_book().levels(), expected.sell_book().curves()),
            "asks after {event:?}"
        );
        assert!(bids.iter().chain(&asks).all(|level| level.2.is_some()));
    }
}

/// Both sides of the touch start at the pool's price: the near edge of the
/// tick the price is in, which no level price shows.
#[test]
fn the_touch_starts_at_the_pools_price() {
    let book = book();
    let pool_price = sqrt_price(&book.pool().sqrt_price_x96).powi(2) * 1e12;
    let bid = best(book.bids(), Side::Buy);
    let ask = best(book.asks(), Side::Sell);
    assert!((bid.curve.near_price / pool_price - 1.0).abs() < 1e-12);
    assert!((ask.curve.near_price / pool_price - 1.0).abs() < 1e-12);
    // Further out, each level starts where the one before it ended.
    let asks: Vec<Level> = book.asks().values().copied().collect();
    assert!(
        asks.windows(2)
            .all(|pair| (pair[1].curve.near_price / pair[0].curve.far_price - 1.0).abs() < 1e-12)
    );
}

/// Walking the levels' curve ranges prices a buy across several ticks as
/// the pool would: `L * (sqrt(end) - sqrt(start))`, grossed up by the fee.
#[test]
fn curve_ranges_price_a_buy_exactly() {
    let book = book();
    let asks: Vec<Level> = book.asks().values().copied().collect();
    // Three and a half levels' worth.
    let quantity: f64 =
        asks[..3].iter().map(|level| level.quantity).sum::<f64>() + asks[3].quantity / 2.0;
    let mut left = quantity;
    let mut walked = 0.0;
    for level in &asks {
        let take = left.min(level.quantity);
        walked += level
            .curve
            .notional_for_quantity(Side::Sell, level.price, level.quantity, take);
        left -= take;
        if left <= 0.0 {
            break;
        }
    }
    // The pool's own answer, in raw units: base out moves 1/sqrt(price) by
    // quantity / L, and the quote in is L times the change in sqrt(price).
    let start = sqrt_price(&book.pool().sqrt_price_x96);
    let end = 1.0 / (1.0 / start - quantity * 1e18 / L as f64);
    let exact = L as f64 * (end - start) / 1e6 / 0.9995;
    assert!((walked / exact - 1.0).abs() < 1e-9, "{walked} {exact}");
    // The book's prices alone overstate it.
    let flat: f64 = asks[..3]
        .iter()
        .map(|level| level.quantity * level.price)
        .sum::<f64>()
        + asks[3].quantity / 2.0 * asks[3].price;
    assert!(flat > walked);
}

#[test]
fn a_swap_to_min_tick_does_not_panic() {
    let mut book = book();
    let event = PoolChange::Swap {
        amount0: -1,
        amount1: 1,
        sqrt_price_x96: sqrt_price_x96_at_tick(MIN_TICK),
        liquidity: 0,
        tick: MIN_TICK,
    };
    book.apply(&event, &ctx(1, 0)).unwrap();
    assert!(book.bids().is_empty());
    assert!(book.asks().is_empty());

    // Also exercise level and curve construction with active liquidity at MIN_TICK.
    let add = PoolChange::Liquidity {
        lower: MIN_TICK,
        upper: MIN_TICK + 10,
        delta: L as i128,
    };
    book.apply(&add, &ctx(2, 0)).unwrap();
    assert!(book.bids().is_empty());
    assert_eq!(book.asks().len(), 10);
    assert_eq!(*book.asks().keys().next().unwrap(), MIN_TICK);
    assert!(book.asks().values().all(|level| level.price.is_finite()
        && level.quantity.is_finite()
        && level.quantity > 0.0));
}

#[test]
fn a_swap_to_max_tick_minus_one_does_not_panic() {
    let mut book = book();
    let event = PoolChange::Swap {
        amount0: 1,
        amount1: -1,
        sqrt_price_x96: price_in(MAX_TICK - 1),
        liquidity: 0,
        tick: MAX_TICK - 1,
    };
    book.apply(&event, &ctx(1, 0)).unwrap();
    assert!(book.bids().is_empty());
    assert!(book.asks().is_empty());
}
