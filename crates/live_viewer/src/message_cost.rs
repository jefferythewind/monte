//! The viewer's work per market data message, over recorded on-chain books
//! sent as live envelopes the way the on-chain recorder sends them. Run under
//! callgrind with
//! `valgrind --tool=callgrind --toggle-collect='*viewer_hot_loop*' <test binary> message_cost --ignored`.
use crate::apply::apply_envelope;
use crate::config::ViewerConfig;
use crate::state::SharedState;
use algo_mm_core::InstrumentId;
use algo_mm_engine::MarketDataEngine;
use algo_mm_market_data::live_consume::parse_market_data_envelope;
use algo_mm_market_data::replay::HistoricalMarketDataReader;
use algo_mm_signals::{SignalGraph, SignalRegistry};
use std::path::PathBuf;
use std::time::Instant;

const SNAPSHOT_INTERVAL_NS: u64 = 200_000_000;

fn envelopes(instrument: &str, start_ns: u64, end_ns: u64) -> Vec<(u64, Vec<u8>)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/market_data");
    let reader = HistoricalMarketDataReader::new(Some(root)).unwrap();
    let id = InstrumentId::from(instrument);
    let (exchange, symbol) = id.as_str().split_once('.').unwrap();
    reader
        .load_packets(&id, start_ns, end_ns)
        .unwrap()
        .into_iter()
        .enumerate()
        .map(|(sequence, packet)| {
            let updates = packet
                .updates()
                .iter()
                .map(|update| {
                    format!(
                        r#"{{"type":"MarketDataUpdate","update":{}}}"#,
                        serde_json::to_string(update).unwrap()
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            let ts = packet.timestamp();
            let payload = format!(
                r#"{{"schema_version":1,"exchange":"{exchange}","instrument":"{symbol}","channel":"default","publisher_sequence":{sequence},"publisher_session_id":"bench-1","packet_type":"Data","event_ts_ns":{ts},"received_ts_ns":{ts},"published_ts_ns":{ts},"updates":[{updates}]}}"#
            );
            (ts, payload.into_bytes())
        })
        .collect()
}

fn engine() -> MarketDataEngine {
    let registry = SignalRegistry::with_builtins();
    let graph = SignalGraph::from_configs(&[], &registry).unwrap();
    MarketDataEngine::new(graph, Vec::<InstrumentId>::new())
}

/// What `run_nats_once` does per message, and what the HTTP thread does once
/// per snapshot interval.
#[inline(never)]
fn viewer_hot_loop(
    messages: &[(u64, Vec<u8>)],
    engine: &mut MarketDataEngine,
    shared: &SharedState,
    depth: usize,
) -> usize {
    let mut snapshot_bytes = 0;
    let mut seen = shared.version();
    let mut next_snapshot = 0;
    for (ts, payload) in messages {
        let envelope = parse_market_data_envelope(payload).unwrap().unwrap();
        if let Some(applied) = apply_envelope(envelope, engine, depth).unwrap() {
            shared.apply_books(applied);
        }
        if *ts >= next_snapshot {
            next_snapshot = ts + SNAPSHOT_INTERVAL_NS;
            if let Some((version, event)) = shared.snapshot_event_since(seen) {
                seen = version;
                snapshot_bytes += event.len();
            }
        }
    }
    snapshot_bytes
}

#[test]
#[ignore]
fn message_cost() {
    for (name, instrument, start_ns, end_ns) in [
        (
            "kuru2 order book",
            "KURU2.MONUSDC",
            1_792_421_220_000_000_000,
            1_792_421_820_000_000_000,
        ),
        (
            "crystal order book",
            "CRYSTAL.MONUSDC",
            1_790_487_600_000_000_000,
            1_790_488_200_000_000_000,
        ),
    ] {
        if std::env::var("MESSAGE_COST_ONLY").is_ok_and(|only| !name.contains(&only)) {
            continue;
        }
        let messages = envelopes(instrument, start_ns, end_ns);
        let config = ViewerConfig::from_env_and_args(Vec::<String>::new()).unwrap();
        let shared = SharedState::new(config.clone());
        let mut engine = engine();
        let start = Instant::now();
        let bytes = viewer_hot_loop(&messages, &mut engine, &shared, config.book_depth);
        let elapsed = start.elapsed();
        println!(
            "{name}: {} messages, {:.0} ns each, {bytes} snapshot bytes",
            messages.len(),
            elapsed.as_nanos() as f64 / messages.len() as f64
        );
    }
}
