//! What every recorder latency benchmark shares: a synthetic book, a paced
//! fake websocket, a fake NATS server that measures what it is sent, and the
//! report. Each recorder's own benchmark formats the book's changes as its
//! venue sends them and runs the real recorder.
use rand::{Rng, rngs::StdRng};
use serde_json::Value as JsonValue;
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    thread,
};

pub(crate) const TICK: f64 = 0.1;
const MID_TICKS: i64 = 1_000_000;
/// Price levels resting on each side, more than the deepest depth.
const SIDE_LEVELS: i64 = 1_500;
/// Paced steps per run: six seconds of them.
pub(crate) const STEPS: usize = 6_000;

/// One side's best levels, by tick.
pub(crate) type Window = (BTreeMap<i64, f64>, BTreeMap<i64, f64>);

/// One level a step changed: its new size, zero when removed.
pub(crate) struct Change {
    pub(crate) bid: bool,
    pub(crate) tick: i64,
    pub(crate) size: f64,
}

/// A book on integer ticks, both sides in one map: negative sizes are bids.
pub(crate) struct TrueBook {
    levels: BTreeMap<i64, f64>,
    mid: i64,
}

impl TrueBook {
    pub(crate) fn new(rng: &mut StdRng) -> Self {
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
    /// move the mid a tick. Returns the levels changed, zero for a removed
    /// one, as a venue's incremental feed would send them.
    pub(crate) fn step(&mut self, rng: &mut StdRng) -> Vec<Change> {
        let mut changes = Vec::new();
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
            changes.push(Change { bid, tick, size });
        }
        changes
    }

    /// The best bid and ask, as ticks.
    pub(crate) fn touch(&self) -> (i64, i64) {
        let (bids, asks) = self.window(1);
        (
            bids.keys().next().copied().unwrap_or(self.mid - 1),
            asks.keys().next().copied().unwrap_or(self.mid + 1),
        )
    }

    /// The best `depth` levels of each side, as Bybit serves that depth.
    pub(crate) fn window(&self, depth: u16) -> Window {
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

/// A tick's price as a venue writes it.
pub(crate) fn price(tick: i64) -> String {
    format!("{:.1}", tick as f64 * TICK)
}

pub(crate) fn size(size: f64) -> String {
    format!("{size:.3}")
}

/// The variables a run sets: publish to `nats_url`, and archive as prod
/// does (recorders write at level 3; the compactor recompresses), since the
/// Avro writer shares the machine.
pub(crate) fn bench_vars(nats_url: &str) -> [(&str, Option<&str>); 3] {
    [
        ("MARKET_DATA_NATS_URL", Some(nats_url)),
        ("AVRO_CODEC", Some("zstandard")),
        ("AVRO_ZSTD_LEVEL", Some("3")),
    ]
}

/// The runtime the recorder runs on: current-thread, as the websocket
/// recorders' `main`s build it, or with `BENCH_RUNTIME=spin`, the same kept
/// from ever sleeping by a task that always yields, so the thread polls
/// epoll with no timeout and burns its core. `BENCH_RUNTIME=multi` is
/// tokio's multi-thread runtime, where a worker polls epoll and wakes the
/// thread in `block_on`: two wakeups a message.
pub(crate) fn bench_runtime() -> tokio::runtime::Runtime {
    let kind = std::env::var("BENCH_RUNTIME").unwrap_or_else(|_| "current".into());
    let runtime = match kind.as_str() {
        "multi" => tokio::runtime::Runtime::new().unwrap(),
        "current" | "spin" => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
        other => panic!("unknown BENCH_RUNTIME {other}"),
    };
    if kind == "spin" {
        runtime.spawn(async {
            loop {
                tokio::task::yield_now().await;
            }
        });
    }
    eprintln!("runtime {kind}");
    runtime
}

/// When the fake venue wrote each message to its socket, Unix nanoseconds.
pub(crate) type SendTimes = Arc<Mutex<Vec<i64>>>;

fn now_ns() -> i64 {
    chrono::Utc::now().timestamp_nanos_opt().unwrap()
}

/// A websocket that reads `reads` client messages (the subscribes), then
/// sends each step's messages a millisecond apart, then a Close frame. A flood
/// instead runs the recorder far ahead of its Avro writer, which on a small
/// machine measures the scheduler rather than the recorder. Returns the URL
/// and when each message was sent.
pub(crate) async fn paced_socket(reads: usize, steps: Vec<Vec<JsonValue>>) -> (String, SendTimes) {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let sends = SendTimes::default();
    let kept = sends.clone();
    // Its own thread and runtime, so it never shares the recorder's.
    let venue = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    thread::spawn(move || {
        venue.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            for _ in 0..reads {
                socket.next().await;
            }
            let mut tick = tokio::time::interval(std::time::Duration::from_millis(1));
            for step in steps {
                tick.tick().await;
                for message in step {
                    let text = message.to_string();
                    kept.lock().unwrap().push(now_ns());
                    socket.send(Message::Text(text.into())).await.unwrap();
                }
            }
            let _ = socket.send(Message::Close(None)).await;
            while socket.next().await.is_some() {}
        })
    });
    (url, sends)
}

/// Each envelope's `received_ts_ns`, `published_ts_ns`, and when it reached
/// the fake NATS server.
pub(crate) type Latencies = Arc<Mutex<Vec<[i64; 3]>>>;

/// A NATS server that keeps each published payload's latencies.
pub(crate) fn fake_nats() -> (String, Latencies) {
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
            if reader.read_exact(&mut payload).is_err() {
                return;
            }
            let read_ns = now_ns();
            let envelope: JsonValue = serde_json::from_slice(&payload[..length]).unwrap();
            let field = |name: &str| envelope[name].as_i64().unwrap();
            kept.lock()
                .unwrap()
                .push([field("received_ts_ns"), field("published_ts_ns"), read_ns]);
        }
    });
    (url, latencies)
}

fn percentile(sorted: &[i64], q: f64) -> f64 {
    sorted[((sorted.len() as f64 * q) as usize).min(sorted.len() - 1)] as f64 / 1_000.0
}

/// Print each latency's distribution, once the publisher thread has drained.
///
/// With `sends`, each envelope is matched to the latest message sent at or
/// before its `received_ts_ns`. Steps are a millisecond apart, far more than
/// any latency here, so that is the message it came from, and the report
/// adds the time from the venue's write: through the kernel, the wakeup, and
/// everything before the receive stamp.
pub(crate) fn report(sent: usize, latencies: &Latencies, sends: Option<&SendTimes>) {
    thread::sleep(std::time::Duration::from_millis(500));
    let envelopes = latencies.lock().unwrap().clone();
    eprintln!("sent {sent} messages, {} envelopes", envelopes.len());
    let mut rows: Vec<(&str, Vec<i64>)> = vec![
        (
            "received to published",
            envelopes.iter().map(|[r, p, _]| p - r).collect(),
        ),
        (
            "received to NATS",
            envelopes.iter().map(|[r, _, n]| n - r).collect(),
        ),
    ];
    if let Some(sends) = sends {
        let sends = sends.lock().unwrap().clone();
        let sent_at = |received: i64| {
            let index = sends.partition_point(|&send| send <= received);
            index.checked_sub(1).map(|index| sends[index])
        };
        let matched: Vec<_> = envelopes
            .iter()
            .filter_map(|&[r, _, n]| sent_at(r).map(|s| (r - s, n - s)))
            .collect();
        rows.insert(
            0,
            ("wire to received", matched.iter().map(|m| m.0).collect()),
        );
        rows.push(("wire to NATS", matched.iter().map(|m| m.1).collect()));
    }
    for (name, mut latencies) in rows {
        latencies.sort_unstable();
        eprintln!(
            "{name:>22}: p50 {:.1} us, p90 {:.1} us, p99 {:.1} us, max {:.1} us",
            percentile(&latencies, 0.5),
            percentile(&latencies, 0.9),
            percentile(&latencies, 0.99),
            percentile(&latencies, 1.0),
        );
    }
}
