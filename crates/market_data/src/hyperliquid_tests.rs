use super::*;
use crate::test_env::{with_env, write_recorded_instruments};
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// An info API serving trimmed live `spotMeta`, `meta`, and `meta` for `xyz`.
/// Returns its URL.
async fn fake_info() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/info", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                loop {
                    let Some(request) = next_request(&mut stream, &mut buffer).await else {
                        return;
                    };
                    let body = info_response(&request).to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    if stream.write_all(response.as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    url
}

/// The next request body on a keep-alive connection.
async fn next_request(
    stream: &mut tokio::net::TcpStream,
    buffer: &mut Vec<u8>,
) -> Option<JsonValue> {
    loop {
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..end]).to_ascii_lowercase();
            let length: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(0, |value| value.trim().parse().unwrap());
            let body_start = end + 4;
            if buffer.len() >= body_start + length {
                let body: Vec<u8> = buffer
                    .drain(..body_start + length)
                    .skip(body_start)
                    .collect();
                return serde_json::from_slice(&body).ok();
            }
        }
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

fn info_response(request: &JsonValue) -> JsonValue {
    match (request["type"].as_str(), request["dex"].as_str()) {
        (Some("spotMeta"), _) => json!({
            "universe": [{"name": "@107", "tokens": [150, 0], "index": 107}],
            "tokens": [
                {"name": "USDC", "szDecimals": 8, "index": 0},
                {"name": "HYPE", "szDecimals": 2, "index": 150}
            ]
        }),
        (Some("meta"), None) => json!({
            "universe": [{"szDecimals": 0, "name": "MON"}],
            "collateralToken": 0
        }),
        (Some("meta"), Some("xyz")) => json!({
            "universe": [
                {"szDecimals": 2, "name": "xyz:ANT"},
                {"szDecimals": 3, "name": "xyz:TSLA"}
            ],
            "collateralToken": 0
        }),
        _ => json!(null),
    }
}

/// A websocket that reads `subscriptions` messages, sends one `l2Book` for
/// `coin` timestamped now, and closes.
async fn one_book_socket(coin: &'static str, subscriptions: usize) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        for _ in 0..subscriptions {
            socket.next().await;
        }
        let book = json!({
            "channel": "l2Book",
            "data": {
                "coin": coin,
                "time": chrono::Utc::now().timestamp_millis(),
                "levels": [
                    [{"px": "101.5", "sz": "2.25", "n": 3}],
                    [{"px": "101.75", "sz": "1.5", "n": 1}]
                ]
            }
        });
        socket
            .send(Message::Text(book.to_string().into()))
            .await
            .unwrap();
        let _ = socket.send(Message::Close(None)).await;
        while socket.next().await.is_some() {}
    });
    url
}

fn coins_file(dir: &Path, coins: &[&str]) -> String {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("recorded-instruments.json");
    let instruments: Vec<JsonValue> = coins.iter().map(|coin| json!({"coin": coin})).collect();
    std::fs::write(&path, json!({ "instruments": instruments }).to_string()).unwrap();
    path.to_string_lossy().into_owned()
}

fn avro_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return files;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(avro_files(&path));
        } else if path
            .extension()
            .is_some_and(|extension| extension == "avro")
        {
            files.push(path);
        }
    }
    files
}

/// Run `body` over a scratch root with the fake info API and `coins` as the
/// recorded instruments.
fn with_recorder_env(
    runtime: &tokio::runtime::Runtime,
    name: &str,
    coins: &[&str],
    vars: &[(&str, Option<&str>)],
    body: impl FnOnce(&Path),
) {
    let root = env::temp_dir().join(format!("{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let info_url = runtime.block_on(fake_info());
    let coins = coins_file(&root, coins);
    let market_data = root.join("market_data").to_string_lossy().into_owned();
    let mut all_vars = vec![
        ("MARKET_DATA_ROOT", Some(market_data.as_str())),
        ("DATA_DIR", None),
        ("MARKET_DATA_SEGMENT_SPOOL", Some("none")),
        (RECORDED_INSTRUMENTS_ENV, Some(coins.as_str())),
        ("HYPERLIQUID_INFO_URL", Some(info_url.as_str())),
        ("HYPERLIQUID_WS_URL", None),
        ("WS_URL", None),
        ("RUN_SECONDS", None),
        ("CAPTURE_SECONDS", None),
        ("SEGMENT_SECONDS", None),
        ("AVRO_CODEC", Some("null")),
        ("AVRO_ZSTD_LEVEL", None),
        ("MARKET_DATA_NATS_URL", None),
        ("NATS_URL", None),
        ("NATS_ADDR", None),
        ("MARKET_DATA_CONFIG_REFRESH_SECONDS", Some("0")),
        ("CONFIG_REFRESH_SECONDS", None),
    ];
    all_vars.extend_from_slice(vars);
    with_env(&all_vars, || body(&root));
    let _ = std::fs::remove_dir_all(&root);
}

/// The host lists only the coin; the recorder names the market by the
/// checked-in rule and writes the definition it looked up into the segment.
#[test]
fn a_recording_carries_the_definition_it_looked_up() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let ws_url = runtime.block_on(one_book_socket("xyz:ANT", 3));
    with_recorder_env(
        &runtime,
        "hyperliquid_definition",
        &["xyz:ANT"],
        &[("HYPERLIQUID_WS_URL", Some(ws_url.as_str()))],
        |root| {
            let result = runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(20), run_from_env()).await
            });
            let error = result
                .expect("the recorder ends")
                .expect_err("the venue closed");
            assert!(
                error.to_string().contains("closed by the venue"),
                "{error:#}"
            );

            let files = avro_files(&root.join("market_data/hyperliquid/events/xyz:ANT"));
            assert_eq!(files.len(), 1, "{files:?}");
            let reader = apache_avro::Reader::new(std::fs::File::open(&files[0]).unwrap()).unwrap();
            let metadata = reader.user_metadata();
            let definition: MarketDefinition =
                serde_json::from_slice(&metadata["market_definition"]).unwrap();
            assert_eq!(definition.instrument, "HYPERLIQUID.XYZ.ANTUSDCP");
            assert_eq!(definition.coin, "xyz:ANT");
            assert_eq!(definition.dex.as_deref(), Some("xyz"));
            assert_eq!(definition.sz_decimals, 2);
            assert_eq!(metadata["market_symbol"], b"XYZ.ANTUSDCP");
            assert_eq!(reader.count(), 1, "the one book");
        },
    );
}

#[test]
fn a_coin_the_venue_does_not_list_is_refused_at_startup() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    with_recorder_env(
        &runtime,
        "hyperliquid_unlisted",
        &["MON", "xyz:NOPE"],
        &[],
        |_| {
            let error = runtime.block_on(Config::from_env()).err().expect("refused");
            assert!(
                format!("{error:#}").contains("Hyperliquid lists no perp xyz:NOPE"),
                "{error:#}"
            );
        },
    );
}

#[test]
fn the_recorded_instruments_file_lists_coins_once() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    with_recorder_env(&runtime, "hyperliquid_twice", &["MON", "MON"], &[], |_| {
        let error = runtime.block_on(Config::from_env()).err().expect("refused");
        assert!(format!("{error:#}").contains("listed twice"), "{error:#}");
    });
    // An instrument ID is not a coin.
    with_recorder_env(&runtime, "hyperliquid_ids", &["MON"], &[], |root| {
        // Overwrite the file the variable names with instrument IDs.
        write_recorded_instruments(root, &["HYPERLIQUID.MONUSDCP"]);
        let error = runtime.block_on(Config::from_env()).err().expect("refused");
        assert!(format!("{error:#}").contains("invalid"), "{error:#}");
    });
}

/// Startup claims the archive, then the config watcher reloads through
/// `from_env`, which must not claim it again.
#[test]
fn reloading_config_does_not_reclaim_the_archive() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    with_recorder_env(
        &runtime,
        "hyperliquid_reload",
        &["MON", "@107"],
        &[],
        |_| {
            let config = runtime
                .block_on(Config::from_env())
                .expect("startup config");
            let symbols: Vec<&str> = config
                .markets
                .iter()
                .map(|market| market.symbol.as_str())
                .collect();
            assert_eq!(symbols, ["MONUSDCP", "HYPEUSDC"]);
            crate::archive_lock::claim(&config.data_dir).expect("startup claims the archive");
            runtime
                .block_on(Config::from_env())
                .expect("a config reload while this process holds the archive");
        },
    );
}

/// A market no checked-in config defines replays by the instrument ID its
/// segments' definition gives it.
#[test]
fn a_market_outside_the_checked_in_config_replays_from_its_segments() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let ws_url = runtime.block_on(one_book_socket("xyz:TSLA", 3));
    with_recorder_env(
        &runtime,
        "hyperliquid_replay",
        &["xyz:TSLA"],
        &[("HYPERLIQUID_WS_URL", Some(ws_url.as_str()))],
        |root| {
            let before_ns = now_timestamp_ns().unwrap() - 60_000_000_000;
            let result = runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(20), run_from_env()).await
            });
            result
                .expect("the recorder ends")
                .expect_err("the venue closed");
            let after_ns = now_timestamp_ns().unwrap() + 60_000_000_000;

            let reader = crate::replay::HistoricalMarketDataReader::new(
                Some(root.join("market_data")),
                None,
            )
            .unwrap();
            let packets = reader
                .load_packets(
                    &algo_mm_core::InstrumentId::from("HYPERLIQUID.XYZ.TSLAUSDCP"),
                    before_ns as u64,
                    after_ns as u64,
                )
                .unwrap();
            assert_eq!(packets.len(), 1, "the one book");
            let error = reader
                .load_packets(
                    &algo_mm_core::InstrumentId::from("HYPERLIQUID.NVDAUSDCPXYZ"),
                    before_ns as u64,
                    after_ns as u64,
                )
                .unwrap_err();
            assert!(
                format!("{error:#}").contains("no Hyperliquid market configured or recorded"),
                "{error:#}"
            );
        },
    );
}
