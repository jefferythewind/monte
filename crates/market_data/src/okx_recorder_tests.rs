//! The OKX recorder end to end, against a fake instruments API and websocket.

use super::*;
use crate::test_rest::{
    avro_files, fake_rest, run_until_done, scripted_socket, segment_definition, with_recorder_env,
};
use std::sync::atomic::Ordering;

/// Rows trimmed from the live listings: two checked-in markets and one no
/// checked-in config lists, `DOGE-USDT-SWAP`, at 1000 DOGE a contract.
fn instruments_response(target: &str) -> (u16, JsonValue) {
    let swap = |inst_id: &str, ccy: &str, ct_val: &str| {
        json!({
            "instType": "SWAP", "instId": inst_id, "baseCcy": "", "quoteCcy": "",
            "ctType": "linear", "ctVal": ct_val, "ctMult": "1", "ctValCcy": ccy,
            "settleCcy": "USDT", "tickSz": "0.00001", "lotSz": "1", "state": "live"
        })
    };
    let data = if target == "/api/v5/public/instruments?instType=SWAP" {
        json!([
            swap("BTC-USDT-SWAP", "BTC", "0.01"),
            swap("DOGE-USDT-SWAP", "DOGE", "1000")
        ])
    } else if target == "/api/v5/public/instruments?instType=SPOT" {
        json!([{
            "instType": "SPOT", "instId": "BTC-USDT", "baseCcy": "BTC", "quoteCcy": "USDT",
            "ctType": "", "ctVal": "", "ctMult": "", "ctValCcy": "", "settleCcy": "",
            "tickSz": "0.1", "lotSz": "0.00000001", "state": "live"
        }])
    } else {
        return (404, json!({"code": "404", "msg": target}));
    };
    (200, json!({"code": "0", "msg": "", "data": data}))
}

fn entries(inst_ids: &[&str]) -> Vec<JsonValue> {
    inst_ids
        .iter()
        .map(|inst_id| json!({ "inst_id": inst_id }))
        .collect()
}

/// A `books` snapshot for `inst_id`, timestamped now.
fn book(inst_id: &str) -> JsonValue {
    json!({
        "arg": {"channel": "books", "instId": inst_id},
        "action": "snapshot",
        "data": [{
            "asks": [["0.2001", "3", "0", "1"]],
            "bids": [["0.2", "2", "0", "1"]],
            "ts": chrono::Utc::now().timestamp_millis().to_string(),
            "seqId": 7
        }]
    })
}

/// Run `body` with the fake instruments API, `inst_ids` recorded, the
/// websocket at `ws_url`, and `category` as `OKX_CATEGORY`.
fn with_okx(
    runtime: &tokio::runtime::Runtime,
    name: &str,
    inst_ids: &[&str],
    ws_url: &str,
    category: Option<&str>,
    body: impl FnOnce(&std::path::Path),
) {
    let rest_url = runtime.block_on(fake_rest(instruments_response));
    with_recorder_env(
        name,
        &entries(inst_ids),
        &[
            ("OKX_REST_URL", Some(&rest_url)),
            ("OKX_WS_URL", Some(ws_url)),
            ("OKX_BOOK_CHANNEL", None),
            ("BOOK_CHANNEL", None),
            ("OKX_CATEGORY", category),
        ],
        body,
    );
}

/// One category's connection closing must end the process, not just that
/// category's loop, or the other keeps the process alive.
#[test]
fn a_close_frame_on_one_category_ends_the_recorder() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (ws_url, _) = runtime.block_on(scripted_socket(1, Vec::new()));
    with_okx(
        &runtime,
        "okx_close",
        &["BTC-USDT", "BTC-USDT-SWAP"],
        &ws_url,
        None,
        |_| {
            let error = run_until_done(&runtime, run_from_env).expect_err("closed");
            assert!(
                error.to_string().contains("websocket closed by the venue"),
                "{error:#}"
            );
        },
    );
}

#[test]
fn a_category_recorder_connects_and_claims_only_its_category() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (ws_url, connections) = runtime.block_on(scripted_socket(1, Vec::new()));
    with_okx(
        &runtime,
        "okx_category",
        &["BTC-USDT-SWAP"],
        &ws_url,
        Some("perp"),
        |root| {
            run_until_done(&runtime, run_from_env).expect_err("closed");
            assert_eq!(
                connections.load(Ordering::SeqCst),
                1,
                "spot is another unit's"
            );
            let venue = root.join("market_data").join("okx");
            assert!(venue.join("swap").join(".writer.lock").exists());
            assert!(!venue.join("spot").exists(), "nothing written for spot");
        },
    );
}

/// The host lists only the instrument ID; the recorder names the market by
/// the checked-in rule and writes the definition it looked up into the
/// segment. A market no checked-in config lists then replays by that name,
/// its sizes scaled by the contract value in the definition.
#[test]
fn a_market_outside_the_checked_in_config_records_and_replays() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (ws_url, _) = runtime.block_on(scripted_socket(1, vec![book("DOGE-USDT-SWAP")]));
    with_okx(
        &runtime,
        "okx_definition",
        &["DOGE-USDT-SWAP"],
        &ws_url,
        Some("perp"),
        |root| {
            let before_ns = now_timestamp_ns().unwrap() - 60_000_000_000;
            run_until_done(&runtime, run_from_env).expect_err("closed");
            let after_ns = now_timestamp_ns().unwrap() + 60_000_000_000;

            let market_data = root.join("market_data");
            let files = avro_files(&market_data.join("okx/swap/events/DOGE-USDT-SWAP"));
            assert_eq!(files.len(), 1, "{files:?}");
            let definition: okx::MarketDefinition = segment_definition(&files[0]);
            assert_eq!(definition.instrument, "OKX.DOGEUSDTP");
            assert_eq!(definition.contract_value.as_deref(), Some("1000"));
            let reader = apache_avro::Reader::new(fs_file(&files[0])).unwrap();
            assert_eq!(reader.user_metadata()["instrument"], b"OKX.DOGEUSDTP");

            let reader =
                crate::replay::HistoricalMarketDataReader::new(Some(market_data), None).unwrap();
            let packets = reader
                .load_packets(
                    &algo_mm_core::InstrumentId::from("OKX.DOGEUSDTP"),
                    before_ns as u64,
                    after_ns as u64,
                )
                .unwrap();
            assert_eq!(packets.len(), 1, "the one book");
            let debug = format!("{:?}", packets[0]);
            // 2 and 3 contracts of 1000 DOGE.
            assert!(
                debug.contains("2000.0") && debug.contains("3000.0"),
                "{debug}"
            );
        },
    );
}

fn fs_file(path: &std::path::Path) -> std::fs::File {
    std::fs::File::open(path).unwrap()
}

#[test]
fn unlisted_repeated_and_other_category_entries_are_refused() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for (inst_ids, category, error) in [
        (
            &["BTC-USDT", "NOPE-USDT"][..],
            None,
            "OKX lists no SPOT instrument NOPE-USDT",
        ),
        (&["BTC-USDT", "BTC-USDT"], None, "listed twice"),
        (
            &["BTC-USDT-SWAP", "BTC-USDT"],
            Some("perp"),
            "OKX_CATEGORY=swap records no spot",
        ),
    ] {
        with_okx(
            &runtime,
            "okx_refused",
            inst_ids,
            "ws://unused",
            category,
            |_| {
                let refused = runtime.block_on(Config::from_env()).err().expect("refused");
                assert!(format!("{refused:#}").contains(error), "{refused:#}");
            },
        );
    }
    // An instrument ID of ours is not an OKX instrument ID.
    with_okx(
        &runtime,
        "okx_ids",
        &["BTC-USDT"],
        "ws://unused",
        None,
        |root| {
            crate::test_env::write_recorded_instruments(root, &["OKX.BTCUSDT"]);
            assert!(runtime.block_on(Config::from_env()).is_err());
        },
    );
}

/// Startup claims the archive, then the config watcher reloads through
/// `from_env`, which must not claim it again.
#[test]
fn reloading_config_does_not_reclaim_the_archive() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    with_okx(
        &runtime,
        "okx_reload",
        &["BTC-USDT", "BTC-USDT-SWAP"],
        "ws://unused",
        None,
        |_| {
            let config = runtime.block_on(Config::from_env()).expect("startup");
            let names: Vec<&str> = config
                .markets
                .iter()
                .map(|market| market.instrument_symbol.as_str())
                .collect();
            assert_eq!(names, ["BTCUSDT", "BTCUSDTP"]);
            crate::archive_lock::claim(&config.data_dir).expect("startup claims the archive");
            runtime
                .block_on(Config::from_env())
                .expect("a config reload while this process holds the archive");
        },
    );
}
