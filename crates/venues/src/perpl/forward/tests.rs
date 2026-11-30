use super::signing::ApiKey;
use super::socket::{order_report, wallet_snapshot};
use super::startup::parse_open_orders;
use super::*;
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;

/// A throwaway key, `0x0102…20`.
const SECRET: &str = "0x0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20";
const NONCE: &str = "AAECAwQFBgcICQoLDA0ODw";
const TIMESTAMP: u64 = 1_795_909_749_000;

/// Perpl's documented canonical strings, signed byte for byte as Python's
/// `cryptography` signs them (`/tmp/fw/vectors.py`, the scheme the mainnet
/// test scripts used). Ed25519 is deterministic, so the signatures match.
#[test]
fn signs_requests_as_the_reference_does() {
    let key = ApiKey::new("token", SECRET).unwrap();
    let headers = key.rest_headers(
        143,
        "POST",
        "/v1/trading/orders",
        br#"{"d":[]}"#,
        TIMESTAMP,
        NONCE,
    );
    assert_eq!(headers[0], ("X-API-Key", "token".to_owned()));
    assert_eq!(headers[1], ("X-API-Timestamp", TIMESTAMP.to_string()));
    assert_eq!(headers[2], ("X-API-Nonce", NONCE.to_owned()));
    assert_eq!(
        headers[3].1,
        "YOV-Ke-dzXJCL6o7mwKi0EOxjMEq3mf2N890g5lZnVMmACMUOX31ZfsULYbrZm7LB9H9o_07bMS2-J5iI2w1Bg"
    );
    let get = key.rest_headers(143, "GET", "/v1/trading/orders", b"", TIMESTAMP, NONCE);
    assert_eq!(
        get[3].1,
        "KYhe-NYoUCxeECTpFvVOEelMgQcosy-mFMxlhVY3u4OMtcr3T0QelOUX8IRo9iZNy5zjl9baUmsAZCz0biflDg"
    );
    assert_eq!(
        key.sign_in_frame(143, TIMESTAMP, NONCE),
        json!({
            "mt": 29,
            "chain_id": 143,
            "api_key": "token",
            "timestamp": TIMESTAMP.to_string(),
            "nonce": NONCE,
            "signature": "GYOUqO3Ow09fLegGxUGrC69cRZova-ZBcE6xFCsFdzUY88ZIqyU14eMNGdfpfk_QRO10cbx2peqfGiHQwU7cCQ",
        })
    );
}

#[test]
fn a_key_must_be_32_hex_bytes_and_a_token() {
    assert!(ApiKey::new("token", "0x0102").is_err());
    assert!(ApiKey::new("token", "zz").is_err());
    assert!(ApiKey::new(" ", SECRET).is_err());
}

#[test]
fn requests_take_the_api_shape() {
    let place = ForwardedOrder::new(
        &PerplCall::Place {
            side: Side::Buy,
            price: 534_285,
            lot: 20,
        },
        7,
        1,
        5548,
        None,
        1000,
        126_283_933,
    );
    assert_eq!(
        place.frame(),
        json!({"mt": 22, "rq": 7, "mkt": 1, "acc": 5548, "t": 1, "p": 534_285, "s": 20, "fl": 1, "lv": 1000, "lb": 126_283_933})
    );
    let ioc = ForwardedOrder::new(
        &PerplCall::Ioc {
            side: Side::Sell,
            price: 9,
            lot: 3,
        },
        8,
        1,
        2,
        None,
        500,
        9,
    );
    assert_eq!((ioc.kind, ioc.flags), (2, 4));
    // A cancel carries size 0; with the order's size the API refuses it.
    let cancel = ForwardedOrder::new(
        &PerplCall::Cancel { order_id: 30 },
        9,
        1,
        2,
        Some(77),
        500,
        9,
    );
    assert_eq!(
        cancel.frame(),
        json!({"mt": 22, "rq": 9, "mkt": 1, "acc": 2, "t": 5, "oid": 77, "s": 0, "fl": 0, "lv": 500, "lb": 9})
    );
    let change = ForwardedOrder::new(
        &PerplCall::Change {
            order_id: 30,
            price: 11,
            lot: 4,
        },
        10,
        1,
        2,
        Some(77),
        500,
        9,
    );
    assert_eq!(
        (
            change.kind,
            change.flags,
            change.oid,
            change.price,
            change.size
        ),
        (7, 1, Some(77), Some(11), 4)
    );
}

#[test]
fn refusals_name_their_reason() {
    assert!(matches!(
        refusal(13).reason,
        RejectReason::PostOnlyWouldCross(_)
    ));
    assert!(matches!(
        refusal(39).reason,
        RejectReason::BelowMinimumValue(_)
    ));
    assert!(matches!(refusal(40).reason, RejectReason::InvalidPrice(_)));
    assert!(matches!(refusal(42).reason, RejectReason::InvalidSize(_)));
    assert!(matches!(refusal(33).reason, RejectReason::OrderNotLive(_)));
    assert!(matches!(refusal(50).reason, RejectReason::OrderNotLive(_)));
    assert!(!refusal(50).fatal && refusal(51).fatal);
    assert!(matches!(refusal(15).reason, RejectReason::Reverted(_)));
    assert!(matches!(
        refusal(ORDER_DESC_ID_TOO_LOW).reason,
        RejectReason::NotSent(_)
    ));
    assert!(matches!(
        refusal(RATE_LIMITED).reason,
        RejectReason::RateLimited(_)
    ));
    assert!(matches!(refusal(1).reason, RejectReason::VenueError(_)));
    assert!(refusal(34).fatal && refusal(2).fatal && !refusal(13).fatal);
    assert_eq!(reason_name(34), "OrderForwardingNotAllowed");
    assert_eq!(reason_name(50), "WrongAccountForOrder");
    assert_eq!(reason_name(55), "InvalidAmount");
    assert_eq!(reason_name(999), "Unknown");
    let text = refusal(13).reason.to_string();
    assert!(text.contains("CrossesBook"), "{text}");
}

/// Shapes from mainnet frames (2026-11-28).
#[test]
fn reads_snapshots_and_updates() {
    let snapshot = json!({"mt": 19, "sid": 10, "sn": 126_282_717, "addr": "0xE5693Fe61566eabf7acce860847eb04f03443600",
        "as": [{"mt": 0, "in": 1, "id": 5548, "fr": false, "fw": false, "ft": 0, "lfr": 0, "b": "39116772"}]});
    assert_eq!(
        wallet_snapshot(&snapshot).unwrap(),
        socket::WalletSnapshot {
            address: "0xe5693fe61566eabf7acce860847eb04f03443600".to_owned(),
            account_id: 5548,
            forwarding: false,
            last_forwarded: 0,
        }
    );
    assert!(wallet_snapshot(&json!({"mt": 19, "addr": "0x1", "as": []})).is_err());
    assert_eq!(
        order_report(&json!({"rq": 6, "oid": 8_276_084_326_400u64, "st": 2, "sr": 35})),
        Some(ForwardReport::Order {
            rq: 6,
            oid: 8_276_084_326_400,
            status: 2,
            reason: 35
        })
    );
    let open = json!({"mt": 23, "d": [{"oid": 1, "mkt": 1, "acc": 5548}, {"oid": 2, "mkt": 10, "acc": 9}]});
    assert_eq!(
        parse_open_orders(&open, 5548).unwrap(),
        vec![startup::OpenOrder { oid: 1, market: 1 }]
    );
}

/// A trading socket on localhost that checks each sign-in's signature,
/// records what the client sends, and sends what the test queues.
struct FakeApi {
    url: String,
    received: std_mpsc::Receiver<serde_json::Value>,
    connections: Arc<Mutex<Vec<tokio::sync::mpsc::UnboundedSender<Option<serde_json::Value>>>>>,
}

impl FakeApi {
    /// Each connection starts with `snapshot` and a heartbeat after a valid
    /// sign-in.
    fn start(snapshot: serde_json::Value) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (received_tx, received) = std_mpsc::channel();
        let connections: Arc<
            Mutex<Vec<tokio::sync::mpsc::UnboundedSender<Option<serde_json::Value>>>>,
        > = Arc::new(Mutex::new(Vec::new()));
        let shared = connections.clone();
        thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let mut sn = 100u64;
                while let Ok((stream, _)) = listener.accept().await {
                    let (to_client, mut from_test) = tokio::sync::mpsc::unbounded_channel();
                    shared.lock().unwrap().push(to_client);
                    let received_tx = received_tx.clone();
                    let snapshot = snapshot.clone();
                    sn += 10;
                    tokio::spawn(async move {
                        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                        let Some(Ok(Message::Text(text))) = socket.next().await else { return };
                        let sign_in: serde_json::Value = serde_json::from_str(&text).unwrap();
                        assert!(verify_sign_in(&sign_in), "bad sign-in {sign_in}");
                        let mut snapshot = snapshot;
                        snapshot["sn"] = json!(sn);
                        socket.send(Message::Text(snapshot.to_string().into())).await.unwrap();
                        let beat = json!({"mt": 100, "sn": sn + 1, "h": 500 + sn});
                        socket.send(Message::Text(beat.to_string().into())).await.unwrap();
                        loop {
                            tokio::select! {
                                frame = socket.next() => match frame {
                                    Some(Ok(Message::Text(text))) => {
                                        let _ = received_tx.send(serde_json::from_str(&text).unwrap());
                                    }
                                    Some(Ok(_)) => {}
                                    _ => return,
                                },
                                queued = from_test.recv() => match queued {
                                    Some(Some(message)) => {
                                        socket.send(Message::Text(message.to_string().into())).await.unwrap();
                                    }
                                    _ => {
                                        let _ = socket.close(None).await;
                                        return;
                                    }
                                },
                            }
                        }
                    });
                }
            });
        });
        Self {
            url,
            received,
            connections,
        }
    }

    fn send(&self, message: serde_json::Value) {
        self.connections
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .send(Some(message))
            .unwrap();
    }

    fn close(&self) {
        self.connections
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .send(None)
            .unwrap();
    }

    fn connection_count(&self) -> usize {
        self.connections.lock().unwrap().len()
    }

    fn next_received(&self) -> serde_json::Value {
        self.received
            .recv_timeout(Duration::from_secs(5))
            .expect("a frame from the client")
    }
}

/// The sign-in's signature checks out against the throwaway key's public
/// key, over the documented canonical string.
fn verify_sign_in(frame: &serde_json::Value) -> bool {
    use base64::Engine;
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    let public =
        hex::decode("79b5562e8fe654f94078b112e8a98ba7901f853ae695bed7e0e3910bad049664").unwrap();
    let key = VerifyingKey::from_bytes(&public.try_into().unwrap()).unwrap();
    let canonical = format!(
        "{}\ntrading-ws-signin\n{}\n{}",
        frame["chain_id"],
        frame["timestamp"].as_str().unwrap(),
        frame["nonce"].as_str().unwrap()
    );
    let signature = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(frame["signature"].as_str().unwrap())
        .unwrap();
    frame["mt"] == 29
        && frame["api_key"] == "token"
        && key
            .verify(
                canonical.as_bytes(),
                &Signature::from_slice(&signature).unwrap(),
            )
            .is_ok()
}

fn api(url: &str) -> PerplApiConfig {
    PerplApiConfig {
        api_url: "http://127.0.0.1:1/api".to_owned(),
        ws_url: url.to_owned(),
        chain_id: 143,
        api_key: "token".to_owned(),
        api_secret_hex: SECRET.to_owned(),
    }
}

fn snapshot() -> serde_json::Value {
    json!({"mt": 19, "addr": "0xAB", "as": [{"id": 5548, "fw": true, "lfr": 41}]})
}

fn wait_reports(
    forwarder: &mut WsForwarder,
    done: impl Fn(&[ForwardReport]) -> bool,
) -> Vec<ForwardReport> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut reports = Vec::new();
    while Instant::now() < deadline {
        reports.extend(forwarder.take_reports());
        if done(&reports) {
            return reports;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out; reports so far: {reports:?}");
}

#[test]
fn signs_in_sends_requests_and_reports_updates() {
    let fake = FakeApi::start(snapshot());
    let (mut forwarder, wallet) = WsForwarder::connect(&api(&fake.url)).unwrap();
    assert_eq!(
        (
            wallet.address.as_str(),
            wallet.account_id,
            wallet.forwarding,
            wallet.last_forwarded
        ),
        ("0xab", 5548, true, 41)
    );
    assert_eq!(forwarder.head_block(), 610);
    let woken = Arc::new(Mutex::new(0));
    let counter = woken.clone();
    forwarder.on_report(Arc::new(move || *counter.lock().unwrap() += 1));
    let order = ForwardedOrder::new(
        &PerplCall::Place {
            side: Side::Buy,
            price: 5,
            lot: 2,
        },
        42,
        1,
        5548,
        None,
        1000,
        630,
    );
    forwarder.send(order.clone()).unwrap();
    assert_eq!(fake.next_received(), order.frame());
    fake.send(json!({"mt": 24, "d": [{"rq": 42, "oid": 9001, "st": 2, "sr": 35}]}));
    fake.send(json!({"mt": 24, "d": [{"rq": 43, "oid": 0, "st": 7, "sr": 13}]}));
    fake.send(json!({"mt": 100, "sn": 112, "h": 700}));
    let reports = wait_reports(&mut forwarder, |reports| reports.len() >= 3);
    assert!(reports.contains(&ForwardReport::Order {
        rq: 42,
        oid: 9001,
        status: 2,
        reason: 35
    }));
    assert!(reports.contains(&ForwardReport::Order {
        rq: 43,
        oid: 0,
        status: 7,
        reason: 13
    }));
    assert!(*woken.lock().unwrap() >= 2);
    // The heartbeat follows the order updates on the socket thread, so the
    // reports can be in before it moves the head.
    let deadline = Instant::now() + Duration::from_secs(5);
    while forwarder.head_block() != 700 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(forwarder.head_block(), 700);
    assert!(forwarder.fault().is_none());
}

/// The API answers every request with a command status (`mt` 3) in order,
/// with the error nested and no request ID. A refusal fails the request it
/// answers at once, instead of leaving it to wait out its last block:
/// measured on mainnet, a last execution block past the API's window is
/// refused this way and never gets an order update.
#[test]
fn a_command_status_refusal_fails_the_request_it_answers() {
    let fake = FakeApi::start(snapshot());
    let (mut forwarder, _) = WsForwarder::connect(&api(&fake.url)).unwrap();
    let order = |rq| {
        ForwardedOrder::new(
            &PerplCall::Place {
                side: Side::Buy,
                price: 5,
                lot: 2,
            },
            rq,
            1,
            5548,
            None,
            1000,
            630,
        )
    };
    for rq in [42, 43, 44, 45] {
        forwarder.send(order(rq)).unwrap();
        assert_eq!(fake.next_received()["rq"], rq);
    }
    fake.send(json!({"mt": 3, "sid": 100, "sn": 1, "status": {"code": 0}}));
    fake.send(json!({"mt": 3, "sid": 100, "sn": 2, "status": {"code": 400, "error": "last exec block too high"}}));
    fake.send(json!({"mt": 3, "sid": 100, "sn": 3, "status": {"code": 429}}));
    fake.send(
        json!({"mt": 3, "sid": 100, "sn": 4, "status": {"code": 400, "error": "something else"}}),
    );
    let orders = |reports: &[ForwardReport]| -> Vec<ForwardReport> {
        reports
            .iter()
            .filter(|report| matches!(report, ForwardReport::Order { .. }))
            .cloned()
            .collect()
    };
    let reports = wait_reports(&mut forwarder, |reports| orders(reports).len() >= 3);
    assert_eq!(
        orders(&reports),
        vec![
            ForwardReport::Order {
                rq: 43,
                oid: 0,
                status: 7,
                reason: super::COMMAND_REFUSED_LAST_BLOCK,
            },
            ForwardReport::Order {
                rq: 44,
                oid: 0,
                status: 7,
                reason: super::RATE_LIMITED,
            },
            ForwardReport::Order {
                rq: 45,
                oid: 0,
                status: 7,
                reason: super::COMMAND_REFUSED,
            },
        ]
    );
    assert!(matches!(
        super::refusal(super::COMMAND_REFUSED_LAST_BLOCK).reason,
        RejectReason::NotSent(_)
    ));
    assert!(forwarder.fault().is_none());
}

/// A lost connection signs in again; the open-orders snapshot after it
/// restores the API's order IDs.
#[test]
fn a_lost_connection_reconnects_and_reports_the_open_orders() {
    let fake = FakeApi::start(snapshot());
    let (mut forwarder, _) = WsForwarder::connect(&api(&fake.url)).unwrap();
    forwarder.take_reports();
    fake.close();
    let deadline = Instant::now() + Duration::from_secs(5);
    while fake.connection_count() < 2 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(fake.connection_count(), 2);
    // Give the new session a moment to finish signing in.
    thread::sleep(Duration::from_millis(200));
    fake.send(json!({"mt": 23, "d": [{"rq": 50, "oid": 77, "st": 2, "sr": 35}]}));
    let reports = wait_reports(&mut forwarder, |reports| {
        reports
            .iter()
            .any(|report| matches!(report, ForwardReport::Order { oid: 77, .. }))
    });
    assert!(reports.contains(&ForwardReport::Order {
        rq: 50,
        oid: 77,
        status: 2,
        reason: 35
    }));
    assert!(forwarder.fault().is_none());
}

/// A heartbeat sequence gap means frames were lost: reconnect.
#[test]
fn a_heartbeat_gap_reconnects() {
    let fake = FakeApi::start(snapshot());
    let (_forwarder, _) = WsForwarder::connect(&api(&fake.url)).unwrap();
    fake.send(json!({"mt": 100, "sn": 999, "h": 700}));
    let deadline = Instant::now() + Duration::from_secs(5);
    while fake.connection_count() < 2 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(fake.connection_count(), 2);
}

#[test]
fn a_bad_key_cannot_connect() {
    let config = PerplApiConfig {
        api_secret_hex: "0x01".to_owned(),
        ..api("ws://127.0.0.1:1")
    };
    assert!(WsForwarder::connect(&config).is_err());
}
