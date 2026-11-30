//! What the recorder archives replays to exactly what it published live.
use super::*;
use crate::clmm::book::PoolBook;
use crate::clmm::math::sqrt_price_x96_at_tick;
use crate::clmm::venue::{PoolStates, PoolVenue};
use crate::onchain::{BlockRef, HeldMarkets, OnchainVenue};
use crate::univ4::store::{StoredSnapshot, from_stored_event};
use algo_mm_engine::MarketDataUpdate;

const POOL: &str = "0x18a9fc874581f3ba12b7898f80a683c66fd5877fd74b26a85ba9a3a79c549954";
const OTHER_POOL: &str = "0x2855ec761217ba0606d84a9f7baf22e2663b0ba4dfce1036030a1bb400dbde3e";
const SENDER: &str = "0x00000000000000000000000099d7ac6a6250ebd314ec1900e7fa497c4f2d6558";
const TICK: i32 = -323_000;
const L: i128 = 6_000_000_000_000_000_000;

fn word_int(value: i128) -> String {
    hex::encode(algo_mm_venues::evm::abi::int_word(value))
}

fn word_big(value: &num_bigint::BigUint) -> String {
    format!("{value:0>64x}")
}

fn log(topic0: &str, pool: &str, data: String, index: u64) -> RpcLog {
    RpcLog {
        address: Some(algo_mm_venues::univ4::MONAD_POOL_MANAGER.to_owned()),
        topics: vec![topic0.to_owned(), pool.to_owned(), SENDER.to_owned()],
        data,
        block_number: "0x10".to_owned(),
        transaction_index: format!("0x{index:x}"),
        log_index: format!("0x{index:x}"),
        transaction_hash: format!("0x{index:064x}"),
        block_hash: None,
        block_timestamp: None,
        removed: None,
        received_timestamp_ns: None,
    }
}

fn swap(tick: i32, amount0: i128, amount1: i128, index: u64) -> RpcLog {
    let lower = sqrt_price_x96_at_tick(tick);
    let price = &lower + (sqrt_price_x96_at_tick(tick + 1) - &lower) / 2u32;
    let data = format!(
        "0x{}{}{}{}{}{}",
        word_int(amount0),
        word_int(amount1),
        word_big(&price),
        word_int(L),
        word_int(i128::from(tick)),
        word_int(500),
    );
    log(swap_topic(), POOL, data, index)
}

fn modify(lower: i32, upper: i32, delta: i128, index: u64) -> RpcLog {
    let data = format!(
        "0x{}{}{}{}",
        word_int(i128::from(lower)),
        word_int(i128::from(upper)),
        word_int(delta),
        word_int(7),
    );
    log(modify_liquidity_topic(), POOL, data, index)
}

/// MON/USDC 0.05%, as resolved on mainnet.
fn mon_usdc() -> Univ4Market {
    Univ4Market {
        instrument: "UNIV4.143.MONUSDC_500".to_owned(),
        symbol: "143.MONUSDC_500".to_owned(),
        pool_manager: algo_mm_venues::univ4::MONAD_POOL_MANAGER.to_owned(),
        pool_id: POOL.to_owned(),
        pool: algo_mm_venues::evm::hex::parse_hash32(POOL).unwrap(),
        base_decimals: 18,
        quote_decimals: 6,
        lp_fee: 500,
        tick_spacing: 10,
    }
}

fn venue() -> PoolVenue<Univ4> {
    let rpc = EvmRpcClient::new("http://127.0.0.1:1".to_owned(), None, 1).unwrap();
    PoolVenue::<Univ4>::new(vec![mon_usdc()], vec!["{}".to_owned()], rpc)
}

fn seeded() -> PoolStates {
    let mut pool = PoolState::empty();
    pool.sqrt_price_x96 = sqrt_price_x96_at_tick(TICK);
    pool.tick = TICK;
    pool.modify(TICK - 1_000, TICK + 1_000, L).unwrap();
    PoolStates::new(vec![PoolBook::new(mon_usdc().clmm(), pool).unwrap()])
}

fn block() -> BlockRef {
    BlockRef {
        number: 16,
        hash: format!("0x{:064x}", 16),
        timestamp_ns: 1_795_921_806_000_000_000,
    }
}

/// Logs of a busy block: swaps either way, liquidity in and out, and a swap
/// on a pool not recorded.
fn logs() -> Vec<RpcLog> {
    vec![
        swap(TICK + 2, 1_000_000_000_000_000_000_000, -9_000_000, 1),
        modify(TICK - 40, TICK + 40, 2_000_000_000_000_000_000, 2),
        log(swap_topic(), OTHER_POOL, "0x".to_owned(), 3),
        swap(TICK - 5, -3_000_000_000_000_000_000_000, 27_000_000, 4),
        modify(TICK - 40, TICK + 40, -2_000_000_000_000_000_000, 5),
        swap(TICK - 5, -1, 1, 6),
    ]
}

#[test]
fn replaying_the_archive_publishes_what_recording_did() {
    let mut venue = venue();
    let mut state = seeded();
    let mut replayed = state.books()[0].clone();
    let output = venue
        .apply_block(&mut state, &block(), &logs(), &HeldMarkets::default())
        .unwrap();
    // The other pool's swap is neither archived nor published.
    assert_eq!(output.rows.len(), 5);
    let live: Vec<MarketDataUpdate> = output.live.into_iter().map(|(_, update)| update).collect();
    assert!(
        live.iter()
            .filter(|update| update.as_trade_update().is_some())
            .count()
            == 3
    );

    let mut from_archive = Vec::new();
    for (_, row) in output.rows {
        let row = row.resolve(&INCREMENTAL).unwrap();
        let row: StoredEvent = apache_avro::from_value(&row).unwrap();
        let (event, ctx) = from_stored_event(&row).unwrap();
        from_archive.extend(replayed.apply(&event.change(), &ctx).unwrap());
    }
    assert_eq!(from_archive, live);
    assert_eq!(replayed.pool(), state.books()[0].pool());
}

/// A held pool's book already holds the block, so its events change nothing.
#[test]
fn a_held_pool_skips_the_block() {
    let mut venue = venue();
    let mut state = seeded();
    let before = state.books()[0].pool().clone();
    let output = venue
        .apply_block(&mut state, &block(), &logs(), &HeldMarkets::new(vec![true]))
        .unwrap();
    assert!(output.rows.is_empty() && output.live.is_empty());
    assert_eq!(*state.books()[0].pool(), before);
}

#[test]
fn the_filter_asks_for_the_pools_events() {
    let filters = venue().log_filters();
    assert_eq!(filters.len(), 1);
    assert_eq!(
        filters[0]["address"],
        algo_mm_venues::univ4::MONAD_POOL_MANAGER
    );
    assert_eq!(filters[0]["topics"][1], serde_json::json!([POOL]));
    assert_eq!(filters[0]["topics"][0].as_array().unwrap().len(), 3);
}

#[test]
fn the_snapshot_row_holds_the_pools_state() {
    let state = seeded();
    let row = venue()
        .snapshot(&state, 0, &block(), 9)
        .unwrap()
        .unwrap()
        .resolve(&SNAPSHOT)
        .unwrap();
    let row: StoredSnapshot = apache_avro::from_value(&row).unwrap();
    assert_eq!(row.block_number, 16);
    assert_eq!(
        from_stored_snapshot(&row).unwrap(),
        *state.books()[0].pool()
    );
    let live = venue().live_snapshot(&state, 0, 9).unwrap();
    assert!(live.is_recorder_book_snapshot());
    // The price is on its tick's lower edge, so that tick has no bid part.
    let book = live.as_book_snapshot().unwrap();
    assert_eq!((book.bids.len(), book.asks.len()), (500, 501));
}

fn recorded_entry(fee: u32) -> RecordedPool {
    serde_json::from_value(serde_json::json!({
        "chain_id": 143,
        "pool_id": POOL,
        "currency0": "0x0000000000000000000000000000000000000000",
        "currency1": "0x754704bc059f8c67012fed69bc8a327a5aafb603",
        "fee": fee,
        "tick_spacing": 10,
        "hooks": "0x0000000000000000000000000000000000000000",
    }))
    .unwrap()
}

/// The host lists the pool's key beside its ID, and the recorder refuses a
/// key that does not hash to it rather than search the chain for the right
/// one.
#[test]
fn a_listed_key_must_hash_to_its_pool_id() {
    assert_eq!(recorded_entry(500).key().unwrap().id_hex(), POOL);
    let error = recorded_entry(3000).key().unwrap_err().to_string();
    assert!(error.contains("hashes to"), "{error}");
}
