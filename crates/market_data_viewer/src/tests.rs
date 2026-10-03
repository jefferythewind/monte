use crate::apply::apply_envelope;
use crate::config::ViewerConfig;
use crate::control::apply_control_response_status;
use crate::http::cors_headers;
use crate::state::{SharedState, ViewerStrategy};
use algo_mm_core::InstrumentId;
use algo_mm_engine::MarketDataEngine;
use algo_mm_market_data::live_consume::parse_market_data_envelope;
use algo_mm_valuation::{SignalRegistry, ValuationRuntime};
use serde_json::json;

#[test]
fn parses_book_snapshot_envelope() {
    let payload = json!({
        "schema_version": 1,
        "feed_id": "KURU.MONUSDC.default",
        "exchange": "KURU",
        "instrument": "MONUSDC",
        "channel": "default",
        "publisher_sequence": 7,
        "publisher_session_id": "session-1",
        "packet_type": "Data",
        "event_ts_ns": 1780000000000000000_u64,
        "received_ts_ns": 1780000000000000100_u64,
        "updates": [{
            "type": "BookSnapshot",
            "bids": [{"price": 1.01, "quantity": 10.0}],
            "asks": [{"price": 1.02, "quantity": 11.0}]
        }]
    });

    let parsed = parse_market_data_envelope(payload.to_string().as_bytes())
        .unwrap()
        .unwrap();
    assert_eq!(parsed.meta.instrument.as_str(), "KURU.MONUSDC");
    assert_eq!(parsed.meta.publisher_sequence, Some(7));
    let packet = parsed.packet.unwrap();
    assert_eq!(packet.len(), 1);
    assert_eq!(packet.instrument().as_str(), "KURU.MONUSDC");
    let snapshot = packet.updates()[0].as_book_snapshot().unwrap();
    assert_eq!(snapshot.bids[0].price, 1.01);
    assert_eq!(snapshot.asks[0].quantity(), 11.0);
}

#[test]
fn applies_delta_through_market_data_engine() {
    let registry = SignalRegistry::with_builtins();
    let valuation = ValuationRuntime::from_configs(&[], &registry).unwrap();
    let mut engine = MarketDataEngine::new(valuation, Vec::<InstrumentId>::new());
    let payload = json!({
        "schema_version": 1,
        "feed_id": "COINBASE.MONUSD.default",
        "exchange": "COINBASE",
        "instrument": "MONUSD",
        "channel": "default",
        "event_ts_ns": 1780000000000000000_u64,
        "updates": [{
            "type": "BookDelta",
            "side": "bid",
            "price": 1.25,
            "qty_after": 3.0
        }]
    });
    let envelope = parse_market_data_envelope(payload.to_string().as_bytes())
        .unwrap()
        .unwrap();
    let applied = apply_envelope(envelope, &mut engine, 10).unwrap().unwrap();

    assert_eq!(applied.books.len(), 1);
    assert_eq!(applied.books[0].instrument, "COINBASE.MONUSD");
    assert_eq!(applied.books[0].bids[0].price, 1.25);
    assert_eq!(applied.books[0].bids[0].quantity, 3.0);
}

#[test]
fn parses_cli_subjects_and_nats_url() {
    let config = ViewerConfig::from_env_and_args([
        "--bind".to_owned(),
        "0.0.0.0:9000".to_owned(),
        "--nats-url".to_owned(),
        "nats://localhost:4222".to_owned(),
        "--clear-subjects".to_owned(),
        "--subject".to_owned(),
        "md.kuru.monusdc.default".to_owned(),
        "--book-depth".to_owned(),
        "25".to_owned(),
        "--allowed-origin".to_owned(),
        "https://viewer.example.com".to_owned(),
    ])
    .unwrap();

    assert_eq!(config.bind_addr, "0.0.0.0:9000");
    assert_eq!(config.nats_addr, "localhost:4222");
    assert_eq!(config.subjects, vec!["md.kuru.monusdc.default"]);
    assert_eq!(config.strategy_subjects, vec!["strategy.*.status"]);
    assert_eq!(config.book_depth, 25);
    assert_eq!(config.allowed_origins, vec!["https://viewer.example.com"]);
}

#[test]
fn cors_headers_require_an_allowed_origin() {
    let mut config = ViewerConfig {
        bind_addr: "127.0.0.1:8787".to_owned(),
        nats_addr: "127.0.0.1:4222".to_owned(),
        nats_label: "127.0.0.1:4222".to_owned(),
        subjects: vec!["md.*.*.*".to_owned()],
        strategy_subjects: vec!["strategy.*.status".to_owned()],
        book_depth: 50,
        allowed_origins: Vec::new(),
        show_help: false,
    };

    assert_eq!(cors_headers(&config, None, None).unwrap(), "");
    assert!(
        cors_headers(
            &config,
            Some("https://viewer.example.com"),
            Some("127.0.0.1:8787")
        )
        .is_err()
    );

    let same_origin = cors_headers(
        &config,
        Some("http://127.0.0.1:8787"),
        Some("127.0.0.1:8787"),
    )
    .unwrap();
    assert!(same_origin.contains("Access-Control-Allow-Origin: http://127.0.0.1:8787"));

    config
        .allowed_origins
        .push("https://viewer.example.com".to_owned());
    let headers = cors_headers(&config, Some("https://viewer.example.com"), None).unwrap();
    assert!(headers.contains("Access-Control-Allow-Origin: https://viewer.example.com"));
    assert!(headers.contains("Access-Control-Allow-Credentials: true"));
    assert!(
        cors_headers(
            &config,
            Some("https://evil.example.com"),
            Some("127.0.0.1:8787")
        )
        .is_err()
    );
}

#[test]
fn ignores_stale_strategy_status_for_same_session() {
    let shared = SharedState::new(test_config());
    shared.apply_strategy(strategy_status("session-1", 10, "Normal"));
    shared.apply_strategy(strategy_status("session-1", 9, "Stopped"));

    let snapshot = shared.snapshot();
    assert_eq!(snapshot.strategies.len(), 1);
    assert_eq!(snapshot.strategies[0].session_id, "session-1");
    assert_eq!(snapshot.strategies[0].sequence, 10);
    assert_eq!(snapshot.strategies[0].mode, "Normal");
}

#[test]
fn accepts_lower_strategy_sequence_for_new_session() {
    let shared = SharedState::new(test_config());
    shared.apply_strategy(strategy_status("session-1", 10, "Normal"));
    shared.apply_strategy(strategy_status("session-2", 1, "Stopped"));

    let snapshot = shared.snapshot();
    assert_eq!(snapshot.strategies.len(), 1);
    assert_eq!(snapshot.strategies[0].session_id, "session-2");
    assert_eq!(snapshot.strategies[0].sequence, 1);
    assert_eq!(snapshot.strategies[0].mode, "Stopped");
}

#[test]
fn applies_strategy_status_from_control_response() {
    let shared = SharedState::new(test_config());
    shared.apply_strategy(strategy_status("session-1", 10, "Normal"));
    let response = serde_json::to_vec(&json!({
        "accepted": true,
        "message": "mode updated",
        "status": strategy_status("session-1", 11, "Stopped"),
    }))
    .unwrap();

    apply_control_response_status(&shared, &response);

    let snapshot = shared.snapshot();
    assert_eq!(snapshot.strategies.len(), 1);
    assert_eq!(snapshot.strategies[0].session_id, "session-1");
    assert_eq!(snapshot.strategies[0].sequence, 11);
    assert_eq!(snapshot.strategies[0].mode, "Stopped");
}

fn test_config() -> ViewerConfig {
    ViewerConfig {
        bind_addr: "127.0.0.1:8787".to_owned(),
        nats_addr: "127.0.0.1:4222".to_owned(),
        nats_label: "127.0.0.1:4222".to_owned(),
        subjects: vec!["md.*.*.*".to_owned()],
        strategy_subjects: vec!["strategy.*.status".to_owned()],
        book_depth: 50,
        allowed_origins: Vec::new(),
        show_help: false,
    }
}

fn strategy_status(session_id: &str, sequence: u64, mode: &str) -> ViewerStrategy {
    serde_json::from_value(json!({
        "schema_version": 1,
        "message_type": "strategy_status",
        "strategy_id": "Strategy:test",
        "prod_strategy_id": 1,
        "session_id": session_id,
        "status_subject": "strategy.strategy_test.status",
        "control_subject": "strategy.strategy_test.control",
        "timestamp_ns": 1780000000000000000_u64 + sequence,
        "sequence": sequence,
        "mode": mode,
        "position": 0.0,
        "positions": [],
        "pnl": null,
        "high_water_mark": 0.0,
        "drawdown": null,
        "drawdown_reduce": 1000.0,
        "drawdown_shutdown": 2500.0,
        "pnl_valuation_valid": true,
        "fair_value": null,
        "actors": [],
        "active_orders": []
    }))
    .unwrap()
}

#[test]
fn parses_crystal_vault_strategy_analytics() {
    let mut status = serde_json::to_value(strategy_status("session-1", 1, "Normal")).unwrap();
    status["crystal_vault"] = json!({
        "vault_address": "0x1111111111111111111111111111111111111111",
        "updated_timestamp_ns": 1780000000000000001_u64,
        "quote_balance": 100.0,
        "base_balance": 20.0,
        "available_quote_balance": 75.0,
        "available_base_balance": 15.0
    });
    let status: ViewerStrategy = serde_json::from_value(status).unwrap();
    let vault = status.crystal_vault.unwrap();
    assert_eq!(vault.quote_balance, 100.0);
    assert_eq!(vault.available_base_balance, 15.0);
}
