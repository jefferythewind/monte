//! End-to-end Bitget recorder tests against a fake REST API and scripted WebSocket.

use super::*;
use crate::replay::HistoricalMarketDataReader;
use crate::test_env::{
    run_until_done, scripted_socket, segment_definition, segment_files, serve_json,
    with_recorder_env,
};
use monte_core::{InstrumentId, Side};
use monte_engine::{MarketDataUpdatePayload, PublicTradeUpdate, SnapshotUpdate};
use serde_json::{Value as JsonValue, json};
use std::sync::atomic::Ordering;

fn rest_response(target: &str) -> (u16, JsonValue) {
    if target == "/api/v3/market/instruments?category=SPOT" {
        (
            200,
            json!({
                "code": "00000",
                "msg": "success",
                "requestTime": 1796656706259_i64,
                "data": [
                    {
                        "symbol": "BTCUSDT",
                        "category": "SPOT",
                        "baseCoin": "BTC",
                        "quoteCoin": "USDT",
                        "pricePrecision": "2",
                        "quantityPrecision": "6",
                        "minOrderQty": "0",
                        "minOrderAmount": "1",
                        "status": "online"
                    },
                    {
                        "symbol": "ETHUSDT",
                        "category": "SPOT",
                        "baseCoin": "ETH",
                        "quoteCoin": "USDT",
                        "pricePrecision": "2",
                        "quantityPrecision": "4",
                        "minOrderQty": "0.0005",
                        "minOrderAmount": "1",
                        "status": "online"
                    }
                ]
            }),
        )
    } else if target == "/api/v3/market/instruments?category=USDT-FUTURES" {
        (
            200,
            json!({
                "code": "00000",
                "msg": "success",
                "requestTime": 1796656706571_i64,
                "data": [
                    {
                        "symbol": "BTCUSDT",
                        "category": "USDT-FUTURES",
                        "baseCoin": "BTC",
                        "quoteCoin": "USDT",
                        "pricePrecision": "1",
                        "quantityPrecision": "4",
                        "priceMultiplier": "0.1",
                        "quantityMultiplier": "0.0001",
                        "minOrderQty": "0.0001",
                        "minOrderAmount": "5",
                        "type": "perpetual",
                        "status": "online"
                    }
                ]
            }),
        )
    } else {
        (404, json!({"code": "40404", "msg": target}))
    }
}

fn with_bitget(
    runtime: &tokio::runtime::Runtime,
    name: &str,
    entries: &[JsonValue],
    ws_url: &str,
    category: Option<&str>,
    body: impl FnOnce(&std::path::Path),
) {
    let rest_url = runtime.block_on(serve_json(|target, _| rest_response(target)));
    with_recorder_env(
        name,
        entries,
        &[
            ("BITGET_REST_URL", Some(rest_url.as_str())),
            ("BITGET_WS_URL", Some(ws_url)),
            ("BITGET_SPOT_WS_URL", None),
            ("BITGET_PERP_WS_URL", None),
            ("BITGET_BOOK_CHANNEL", None),
            ("BITGET_CATEGORY", category),
        ],
        body,
    );
}

#[test]
fn a_close_frame_ends_the_recorder() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let socket = runtime.block_on(scripted_socket(1, Vec::new()));
    with_bitget(
        &runtime,
        "bitget_close",
        &[json!({"category": "spot", "symbol": "BTCUSDT"})],
        &socket.url,
        Some("spot"),
        |_| {
            let err = run_until_done(&runtime, run_from_env).expect_err("closed");
            assert!(
                err.to_string().contains("websocket closed by the venue"),
                "{err:#}"
            );
        },
    );
}

#[test]
fn a_category_recorder_connects_only_its_category() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let socket = runtime.block_on(scripted_socket(1, Vec::new()));
    with_bitget(
        &runtime,
        "bitget_category_only",
        &[
            json!({"category": "spot", "symbol": "BTCUSDT"}),
            json!({"category": "perp", "symbol": "BTCUSDT"}),
        ],
        &socket.url,
        Some("perp"),
        |_| {
            let _ = run_until_done(&runtime, run_from_env);
        },
    );
    assert_eq!(socket.connections.load(Ordering::SeqCst), 1);
}

#[test]
fn records_spot_snapshot_updates_trades_and_replays_from_segment_definition() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let now_ms = now_timestamp_ns().unwrap() / 1_000_000;
    let frames = vec![
        json!({
            "event": "subscribe",
            "arg": {"instType": "spot", "topic": "books50", "symbol": "BTCUSDT"}
        }),
        // Initial 50-level venue snapshot
        json!({
            "action": "snapshot",
            "arg": {"instType": "spot", "topic": "books50", "symbol": "BTCUSDT"},
            "data": [{
                "a": [["50001.00", "1.5"], ["50002.00", "2.0"]],
                "b": [["50000.00", "1.25"], ["49999.00", "3.0"]],
                "seq": 1000,
                "pseq": 0,
                "ts": (now_ms + 1).to_string()
            }],
            "ts": now_ms + 2
        }),
        // Contiguous incremental update (pseq == 1000)
        json!({
            "action": "update",
            "arg": {"instType": "spot", "topic": "books50", "symbol": "BTCUSDT"},
            "data": [{
                "a": [["50001.00", "0"], ["50001.50", "0.75"]],
                "b": [["50000.00", "2.0"]],
                "seq": 1005,
                "pseq": 1000,
                "ts": (now_ms + 21).to_string()
            }],
            "ts": now_ms + 23
        }),
        // Historical trade snapshot (defensively ignored)
        json!({
            "action": "snapshot",
            "arg": {"instType": "spot", "topic": "publicTrade", "symbol": "BTCUSDT"},
            "data": [{
                "i": "old-1",
                "p": "49000.00",
                "v": "9.9",
                "S": "buy",
                "T": (now_ms + 1).to_string()
            }],
            "ts": now_ms + 2
        }),
        // Two trades in newest-first order (must be reversed to chronological order)
        json!({
            "action": "update",
            "arg": {"instType": "spot", "topic": "publicTrade", "symbol": "BTCUSDT"},
            "data": [
                {
                    "i": "t-2",
                    "p": "50001.50",
                    "v": "0.25",
                    "S": "buy",
                    "T": (now_ms + 32).to_string()
                },
                {
                    "i": "t-1",
                    "p": "50000.00",
                    "v": "0.10",
                    "S": "sell",
                    "T": (now_ms + 30).to_string()
                }
            ],
            "ts": now_ms + 33
        }),
    ];

    let socket = runtime.block_on(scripted_socket(1, frames));
    with_bitget(
        &runtime,
        "bitget_spot_e2e",
        &[json!({"category": "spot", "symbol": "BTCUSDT"})],
        &socket.url,
        Some("spot"),
        |root| {
            let err = run_until_done(&runtime, run_from_env).expect_err("closed after script");
            assert!(
                err.to_string().contains("websocket closed by the venue"),
                "{err:#}"
            );

            let market_data = root.join("market_data");
            let segments = segment_files(&market_data.join("bitget/spot/events/BTCUSDT"));
            assert_eq!(segments.len(), 1);
            let def: bitget::MarketDefinition = segment_definition(&segments[0]);
            assert_eq!(def.instrument, "BITGET.BTCUSDT");
            assert_eq!(def.tick_size, "0.01");
            assert_eq!(def.qty_step, "0.000001");

            // Replay through HistoricalMarketDataReader using the segment's own market_definition.
            let reader = HistoricalMarketDataReader::new(Some(market_data)).unwrap();
            let instrument = InstrumentId::new("BITGET.BTCUSDT");
            let before_ns = ((now_ms - 60_000) * 1_000_000) as u64;
            let after_ns = ((now_ms + 60_000) * 1_000_000) as u64;
            let packets = reader
                .load_packets(&instrument, before_ns, after_ns)
                .unwrap();
            let updates: Vec<_> = packets.iter().flat_map(|p| p.updates()).collect();
            assert_eq!(updates.len(), 4, "expected snapshot + L2Update + 2 trades");

            // 1. Snapshot
            match &updates[0].payload {
                MarketDataUpdatePayload::Snapshot(SnapshotUpdate::BookSnapshot(snapshot)) => {
                    assert_eq!(snapshot.bids.len(), 2);
                    assert_eq!(snapshot.asks.len(), 2);
                    assert_eq!(snapshot.bids[0].price, 50000.0);
                    assert_eq!(snapshot.asks[0].price, 50001.0);
                }
                other => panic!("expected Snapshot, got {other:?}"),
            }
            assert_eq!(
                updates[0].header.venue_timestamp_ns,
                Some(((now_ms + 1) * 1_000_000) as u64)
            );

            // 2. L2Update (multi-level batch)
            assert!(matches!(
                updates[1].payload,
                MarketDataUpdatePayload::Level(_)
            ));

            // 3 & 4. Trades in chronological order (t-1 before t-2; old-1 skipped)
            match &updates[2].payload {
                MarketDataUpdatePayload::PublicTrade(PublicTradeUpdate::TradeUpdate(trade)) => {
                    assert_eq!(trade.side, Side::Sell);
                    assert_eq!(trade.price, 50000.0);
                    assert!((trade.size - 0.10).abs() < 1e-12);
                }
                other => panic!("expected first Trade t-1, got {other:?}"),
            }
            match &updates[3].payload {
                MarketDataUpdatePayload::PublicTrade(PublicTradeUpdate::TradeUpdate(trade)) => {
                    assert_eq!(trade.side, Side::Buy);
                    assert_eq!(trade.price, 50001.5);
                    assert!((trade.size - 0.25).abs() < 1e-12);
                }
                other => panic!("expected second Trade t-2, got {other:?}"),
            }
        },
    );
}

#[test]
fn records_perp_snapshot_and_replays_in_base_units() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let now_ms = now_timestamp_ns().unwrap() / 1_000_000;
    let frames = vec![
        json!({
            "action": "snapshot",
            "arg": {"instType": "usdt-futures", "topic": "books50", "symbol": "BTCUSDT"},
            "data": [{
                "a": [["50010.5", "0.5"]],
                "b": [["50010.0", "1.2"]],
                "seq": 500,
                "pseq": 0,
                "ts": (now_ms + 1).to_string()
            }],
            "ts": now_ms + 2
        }),
        json!({
            "action": "update",
            "arg": {"instType": "usdt-futures", "topic": "publicTrade", "symbol": "BTCUSDT"},
            "data": [{
                "i": "p-1",
                "p": "50010.5",
                "v": "0.0025",
                "S": "buy",
                "T": (now_ms + 5).to_string(),
                "isRPI": "no"
            }],
            "ts": now_ms + 6
        }),
    ];

    let socket = runtime.block_on(scripted_socket(1, frames));
    with_bitget(
        &runtime,
        "bitget_perp_e2e",
        &[json!({"category": "perp", "symbol": "BTCUSDT"})],
        &socket.url,
        Some("perp"),
        |root| {
            let err = run_until_done(&runtime, run_from_env).expect_err("closed after script");
            assert!(
                err.to_string().contains("websocket closed by the venue"),
                "{err:#}"
            );

            let market_data = root.join("market_data");
            let segments = segment_files(&market_data.join("bitget/perp/events/BTCUSDT"));
            assert_eq!(segments.len(), 1);
            let def: bitget::MarketDefinition = segment_definition(&segments[0]);
            assert_eq!(def.instrument, "BITGET.BTCUSDTP");
            assert_eq!(def.tick_size, "0.1");
            assert_eq!(def.qty_step, "0.0001");

            let reader = HistoricalMarketDataReader::new(Some(market_data)).unwrap();
            let instrument = InstrumentId::new("BITGET.BTCUSDTP");
            let before_ns = ((now_ms - 60_000) * 1_000_000) as u64;
            let after_ns = ((now_ms + 60_000) * 1_000_000) as u64;
            let packets = reader
                .load_packets(&instrument, before_ns, after_ns)
                .unwrap();
            let updates: Vec<_> = packets.iter().flat_map(|p| p.updates()).collect();
            assert_eq!(updates.len(), 2);
            match &updates[1].payload {
                MarketDataUpdatePayload::PublicTrade(PublicTradeUpdate::TradeUpdate(trade)) => {
                    assert_eq!(trade.side, Side::Buy);
                    assert_eq!(trade.price, 50010.5);
                    assert!((trade.size - 0.0025).abs() < 1e-12);
                }
                other => panic!("expected perp trade, got {other:?}"),
            }
        },
    );
}

#[test]
fn three_consecutive_sequence_gaps_exit_the_recorder() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let now_ms = now_timestamp_ns().unwrap() / 1_000_000;
    let snap = |seq: i64| {
        json!({
            "action": "snapshot",
            "arg": {"instType": "spot", "topic": "books50", "symbol": "BTCUSDT"},
            "data": [{
                "a": [["50001.00", "1.0"]],
                "b": [["50000.00", "1.0"]],
                "seq": seq,
                "pseq": 0,
                "ts": (now_ms + seq).to_string()
            }],
            "ts": now_ms + seq
        })
    };
    let gap = |pseq: i64, seq: i64| {
        json!({
            "action": "update",
            "arg": {"instType": "spot", "topic": "books50", "symbol": "BTCUSDT"},
            "data": [{
                "a": [["50001.00", "2.0"]],
                "b": [],
                "seq": seq,
                "pseq": pseq,
                "ts": (now_ms + seq).to_string()
            }],
            "ts": now_ms + seq
        })
    };
    let frames = vec![
        snap(10),
        gap(11, 12), // gap 1 -> resubscribe
        snap(20),
        gap(21, 22), // gap 2 -> resubscribe
        snap(30),
        gap(31, 32), // gap 3 -> circuit breaker exits with error
    ];

    let socket = runtime.block_on(scripted_socket(1, frames));
    with_bitget(
        &runtime,
        "bitget_three_gaps",
        &[json!({"category": "spot", "symbol": "BTCUSDT"})],
        &socket.url,
        Some("spot"),
        |root| {
            let err = run_until_done(&runtime, run_from_env).expect_err("circuit breaker");
            assert!(
                err.to_string().contains("3 consecutive sequence gaps"),
                "{err:#}"
            );
            let reader = HistoricalMarketDataReader::new(Some(root.join("market_data"))).unwrap();
            let before_ns = ((now_ms - 60_000) * 1_000_000) as u64;
            let after_ns = ((now_ms + 60_000) * 1_000_000) as u64;
            let packets = reader
                .load_packets(&InstrumentId::new("BITGET.BTCUSDT"), before_ns, after_ns)
                .unwrap();
            let snapshots: Vec<(usize, usize)> = packets
                .iter()
                .flat_map(|p| p.updates())
                .filter_map(|u| match &u.payload {
                    MarketDataUpdatePayload::Snapshot(
                        monte_engine::SnapshotUpdate::BookSnapshot(s),
                    ) => Some((s.bids.len(), s.asks.len())),
                    _ => None,
                })
                .collect();
            assert_eq!(snapshots, vec![(1, 1), (0, 0), (1, 1), (0, 0), (1, 1)]);
        },
    );
}

#[test]
fn venue_error_frame_exits_the_recorder() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let frames = vec![json!({
        "event": "error",
        "code": "30001",
        "msg": "invalid topic"
    })];
    let socket = runtime.block_on(scripted_socket(1, frames));
    with_bitget(
        &runtime,
        "bitget_error_frame",
        &[json!({"category": "spot", "symbol": "BTCUSDT"})],
        &socket.url,
        Some("spot"),
        |_| {
            let err = run_until_done(&runtime, run_from_env).expect_err("venue error");
            assert!(
                err.to_string().contains("Bitget spot websocket error"),
                "{err:#}"
            );
        },
    );
}

#[test]
fn parse_message_handles_pong_control_frame() {
    assert!(matches!(parse_message("pong").unwrap(), ParsedMessage::Control));
    assert!(matches!(parse_message("ping").unwrap(), ParsedMessage::Control));
}

#[test]
fn parse_message_handles_null_outer_ts_and_multi_entry_books() {
    let raw = json!({
        "action": "update",
        "arg": {"instType": "spot", "topic": "books50", "symbol": "BTCUSDT"},
        "data": [
            {"a": [["50001.00", "1.0"]], "b": [], "seq": 10, "pseq": 9, "ts": "1796656738169"},
            {"a": [["50001.00", "2.0"]], "b": [], "seq": 11, "pseq": 10, "ts": "1796656738189"}
        ],
        "ts": null
    })
    .to_string();
    let ParsedMessage::Books(books) = parse_message(&raw).unwrap() else {
        panic!("expected ParsedMessage::Books");
    };
    assert_eq!(books.len(), 2);
    assert_eq!(books[0].event_timestamp_ns, None);
    assert_eq!(books[0].seq, 10);
    assert_eq!(books[1].seq, 11);
    assert_eq!(books[1].pseq, Some(10));
}
