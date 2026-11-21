//! Recorder latency, receive to publish, the way the live stream reports it:
//! `published_ts_ns - received_ts_ns` of every envelope. The real recorder
//! runs against a fake websocket replaying a synthetic BTCUSDT perp stream at
//! every depth Bybit serves, and a fake NATS server that keeps what it is
//! sent. Run with
//! `cargo test -p algo-mm-market-data --release bybit_recorder_latency -- --ignored --nocapture`.
use super::recorder_tests::with_bybit_vars;
use super::*;
use crate::test_env::run_until_done;
use rand::{Rng, SeedableRng, rngs::StdRng};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    thread,
};

const TICK: f64 = 0.1;
const MID_TICKS: i64 = 1_000_000;
/// Price levels resting on each side, more than the deepest depth.
const SIDE_LEVELS: i64 = 1_500;
/// 10 ms steps: depth 1 publishes every step, 50 every 2nd, 200 every
/// 10th, 1000 every 20th, as Bybit documents.
const STEPS: usize = 6_000;
const CADENCE: [(u16, usize); 4] = [(1, 1), (50, 2), (200, 10), (1000, 20)];

/// One depth's window as last sent: bids, then asks.
type Window = (BTreeMap<i64, f64>, BTreeMap<i64, f64>);

/// A book on integer ticks, both sides in one map: negative sizes are bids.
struct TrueBook {
    levels: BTreeMap<i64, f64>,
    mid: i64,
}

impl TrueBook {
    fn new(rng: &mut StdRng) -> Self {
        let mut levels = BTreeMap::new();
        for offset in 1..=SIDE_LEVELS {
            levels.insert(MID_TICKS - offset, -rng.random_range(0.001..5.0));
            levels.insert(MID_TICKS + offset, rng.random_range(0.001..5.0));
        }
        Self {
            levels,
            mid: MID_TICKS,
        }
    }

    /// Change a handful of levels, mostly near the touch, and now and then
    /// move the mid a tick.
    fn step(&mut self, rng: &mut StdRng) {
        if rng.random_bool(0.05) {
            self.mid += if rng.random_bool(0.5) { 1 } else { -1 };
            let (lo, hi) = (self.mid - SIDE_LEVELS, self.mid + SIDE_LEVELS);
            self.levels.retain(|tick, _| (lo..=hi).contains(tick));
        }
        for _ in 0..rng.random_range(1..6) {
            let distance = if rng.random_bool(0.8) {
                rng.random_range(1..20)
            } else {
                rng.random_range(1..SIDE_LEVELS)
            };
            let bid = rng.random_bool(0.5);
            let tick = if bid {
                self.mid - distance
            } else {
                self.mid + distance
            };
            let size = if rng.random_bool(0.1) {
                0.0
            } else {
                rng.random_range(0.001..5.0)
            };
            if size == 0.0 {
                self.levels.remove(&tick);
            } else {
                self.levels.insert(tick, if bid { -size } else { size });
            }
        }
    }

    /// The best `depth` levels of each side, as Bybit serves that depth.
    fn window(&self, depth: u16) -> Window {
        let depth = usize::from(depth);
        let bids = self
            .levels
            .range(..self.mid)
            .rev()
            .filter(|(_, size)| **size < 0.0)
            .take(depth)
            .map(|(tick, size)| (*tick, -size))
            .collect();
        let asks = self
            .levels
            .range(self.mid..)
            .filter(|(_, size)| **size > 0.0)
            .take(depth)
            .map(|(tick, size)| (*tick, *size))
            .collect();
        (bids, asks)
    }
}

fn price(tick: i64) -> String {
    format!("{:.1}", tick as f64 * TICK)
}

fn levels_json(levels: impl IntoIterator<Item = (i64, f64)>) -> Vec<[String; 2]> {
    levels
        .into_iter()
        .map(|(tick, size)| [price(tick), format!("{size:.3}")])
        .collect()
}

/// The levels that turn `old` into `new`, zero for a removed one.
fn delta(old: &BTreeMap<i64, f64>, new: &BTreeMap<i64, f64>) -> Vec<(i64, f64)> {
    let mut changes: Vec<_> = old
        .keys()
        .filter(|tick| !new.contains_key(tick))
        .map(|tick| (*tick, 0.0))
        .collect();
    changes.extend(
        new.iter()
            .filter(|(tick, size)| old.get(tick) != Some(size))
            .map(|(tick, size)| (*tick, *size)),
    );
    changes
}

fn stream(seed: u64) -> Vec<Vec<JsonValue>> {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut book = TrueBook::new(&mut rng);
    let mut sent: Vec<Option<Window>> = vec![None; 4];
    let mut update_ids = [0_i64; 4];
    let mut messages = Vec::new();
    let ts0 = chrono::Utc::now().timestamp_millis();
    for step in 0..STEPS {
        book.step(&mut rng);
        messages.push(Vec::new());
        let seq = step as i64 + 1;
        for (index, (depth, every)) in CADENCE.into_iter().enumerate() {
            if step % every != 0 {
                continue;
            }
            let (bids, asks) = book.window(depth);
            update_ids[index] += 1;
            // Depth 1 sends only snapshots; the others a snapshot first.
            let (message_type, b, a) = match &sent[index] {
                Some((old_bids, old_asks)) if depth > 1 => {
                    ("delta", delta(old_bids, &bids), delta(old_asks, &asks))
                }
                _ => (
                    "snapshot",
                    bids.clone().into_iter().collect(),
                    asks.clone().into_iter().collect(),
                ),
            };
            sent[index] = Some((bids, asks));
            messages.last_mut().unwrap().push(json!({
                "topic": format!("orderbook.{depth}.BTCUSDT"),
                "type": message_type,
                "ts": ts0 + step as i64 * 10,
                "cts": ts0 + step as i64 * 10,
                "data": {
                    "s": "BTCUSDT",
                    "b": levels_json(b),
                    "a": levels_json(a),
                    "u": update_ids[index],
                    "seq": seq,
                },
            }));
        }
    }
    messages
}

/// A websocket that reads the subscribe, then sends each step's messages a
/// millisecond apart, ten times Bybit's pace, then a Close frame. A flood
/// instead runs the recorder far ahead of its Avro writer, which on a small
/// machine measures the scheduler rather than the recorder.
async fn paced_socket(steps: Vec<Vec<JsonValue>>) -> String {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket.next().await;
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(1));
        for step in steps {
            tick.tick().await;
            for message in step {
                socket
                    .send(Message::Text(message.to_string().into()))
                    .await
                    .unwrap();
            }
        }
        let _ = socket.send(Message::Close(None)).await;
        while socket.next().await.is_some() {}
    });
    url
}

/// Each envelope's `published_ts_ns - received_ts_ns`, and how long after
/// `received_ts_ns` it reached the server, which also counts serializing,
/// the hand-off to the publishing thread and the socket.
type Latencies = Arc<Mutex<(Vec<i64>, Vec<i64>)>>;

/// A NATS server that keeps each published payload's latencies.
fn fake_nats() -> (String, Latencies) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("nats://{}", listener.local_addr().unwrap());
    let latencies = Latencies::default();
    let kept = latencies.clone();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut writer = stream.try_clone().unwrap();
        writer.write_all(b"INFO {}\r\n").unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            if line.starts_with("PING") {
                let _ = writer.write_all(b"PONG\r\n");
            }
            let Some(rest) = line.strip_prefix("PUB ") else {
                continue;
            };
            let length: usize = rest.split_whitespace().last().unwrap().parse().unwrap();
            let mut payload = vec![0; length + 2];
            reader.read_exact(&mut payload).unwrap();
            let read_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap();
            let envelope: JsonValue = serde_json::from_slice(&payload[..length]).unwrap();
            let field = |name: &str| envelope[name].as_i64().unwrap();
            let mut kept = kept.lock().unwrap();
            kept.0
                .push(field("published_ts_ns") - field("received_ts_ns"));
            kept.1.push(read_ns - field("received_ts_ns"));
        }
    });
    (url, latencies)
}

fn percentile(sorted: &[i64], q: f64) -> f64 {
    sorted[((sorted.len() as f64 * q) as usize).min(sorted.len() - 1)] as f64 / 1_000.0
}

#[test]
#[ignore = "benchmark"]
fn bybit_recorder_latency() {
    let steps = stream(7);
    let sent: usize = steps.iter().map(Vec::len).sum();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (nats_url, latencies) = fake_nats();
    let linear = runtime.block_on(paced_socket(steps));
    with_bybit_vars(
        &runtime,
        "bybit_latency_bench",
        &[("linear", "BTCUSDT")],
        ("ws://127.0.0.1:1", &linear),
        Some("linear"),
        &[
            ("BYBIT_ORDERBOOK_DEPTHS", Some("1,50,200,1000")),
            ("MARKET_DATA_NATS_URL", Some(&nats_url)),
            ("AVRO_CODEC", Some("zstandard")),
            ("AVRO_ZSTD_LEVEL", Some("19")),
        ],
        |_| {
            // The socket closes once the stream is sent, which ends the
            // recorder with an error.
            let _ = run_until_done(&runtime, run_from_env);
        },
    );
    // Let the publisher thread drain.
    thread::sleep(std::time::Duration::from_millis(500));
    let (mut published, mut read) = latencies.lock().unwrap().clone();
    eprintln!("sent {sent} messages, {} envelopes", published.len());
    for (name, latencies) in [("published", &mut published), ("at NATS", &mut read)] {
        latencies.sort_unstable();
        eprintln!(
            "{name:>9}: p50 {:.1} us, p90 {:.1} us, p99 {:.1} us, max {:.1} us",
            percentile(latencies, 0.5),
            percentile(latencies, 0.9),
            percentile(latencies, 0.99),
            percentile(latencies, 1.0),
        );
    }
}
