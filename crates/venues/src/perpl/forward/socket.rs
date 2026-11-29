//! The trading socket (`/ws/v1/trading`) on a thread of its own: it signs
//! in, keeps the head block from heartbeats, sends requests, and passes the
//! API's order and account updates back. A lost connection reconnects; the
//! venue reads what requests did from the chain, so nothing in flight is lost
//! with it, and the open-orders snapshot after sign-in restores the API's
//! order IDs.

use super::signing::{ApiKey, request_nonce};
use super::{ForwardReport, ForwardedOrder, OrderForwarder};
use crate::evm::transport::SendWaker;
use crate::live_session::{Socket, connect, read_frame, send_json};
use algo_mm_execution::ExecutionError;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::tungstenite::Message;

/// Bounds signing in and waiting for the wallet snapshot and a heartbeat.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(15);
/// The API sends a heartbeat every block; this much silence is a lost
/// connection.
const SILENCE_LIMIT: Duration = Duration::from_secs(10);
const PING_INTERVAL: Duration = Duration::from_secs(20);
/// How long reconnecting may take before the venue stops.
const RECONNECT_LIMIT: Duration = Duration::from_secs(60);
const FIRST_RETRY: Duration = Duration::from_millis(250);
const LAST_RETRY: Duration = Duration::from_secs(5);

/// Where and as whom the venue reaches Perpl's API. Deliberately no `Debug`:
/// it holds the API secret.
pub struct PerplApiConfig {
    /// The REST base, `https://app.perpl.xyz/api`.
    pub api_url: String,
    /// The socket base, `wss://app.perpl.xyz` (no `/api`).
    pub ws_url: String,
    pub chain_id: u64,
    /// The opaque `X-API-Key` token.
    pub api_key: String,
    /// The Ed25519 secret, 32 bytes hex.
    pub api_secret_hex: String,
}

/// The wallet snapshot (`mt` 19) a sign-in starts with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WalletSnapshot {
    /// The wallet the key was enrolled for, lowercase.
    pub address: String,
    pub account_id: u64,
    pub forwarding: bool,
    pub last_forwarded: u64,
}

#[derive(Default)]
struct Shared {
    head: u64,
    fault: Option<ExecutionError>,
    waker: Option<SendWaker>,
}

/// The trading socket, run on its own thread.
pub(crate) struct WsForwarder {
    commands: mpsc::UnboundedSender<ForwardedOrder>,
    reports: std_mpsc::Receiver<ForwardReport>,
    shared: Arc<Mutex<Shared>>,
}

impl WsForwarder {
    /// Sign in and start the socket's thread. Returns once the wallet snapshot
    /// and a heartbeat have arrived.
    pub(crate) fn connect(config: &PerplApiConfig) -> Result<(Self, WalletSnapshot), String> {
        let key = Arc::new(ApiKey::new(&config.api_key, &config.api_secret_hex)?);
        let url = format!("{}/ws/v1/trading", config.ws_url.trim_end_matches('/'));
        let chain_id = config.chain_id;
        let (commands, command_rx) = mpsc::unbounded_channel();
        let (report_tx, reports) = std_mpsc::channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (ready_tx, ready_rx) = std_mpsc::sync_channel(1);
        let thread_shared = shared.clone();
        std::thread::Builder::new()
            .name("perpl-forward".to_owned())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ =
                            ready_tx.send(Err(format!("cannot start the async runtime: {error}")));
                        return;
                    }
                };
                runtime.block_on(async move {
                    let mut session = Session {
                        url,
                        chain_id,
                        key,
                        shared: thread_shared,
                        reports: report_tx,
                        last_sn: None,
                        awaiting_status: std::collections::VecDeque::new(),
                    };
                    let (socket, snapshot) = match session.sign_in().await {
                        Ok(signed_in) => signed_in,
                        Err(error) => {
                            let _ = ready_tx.send(Err(error));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(snapshot));
                    session.run(socket, command_rx).await;
                });
            })
            .map_err(|error| format!("cannot start the Perpl socket thread: {error}"))?;
        let snapshot = ready_rx
            .recv_timeout(SIGN_IN_TIMEOUT + Duration::from_secs(5))
            .map_err(|_| "timed out signing in to Perpl's trading socket".to_owned())??;
        Ok((
            Self {
                commands,
                reports,
                shared,
            },
            snapshot,
        ))
    }
}

impl OrderForwarder for WsForwarder {
    fn send(&mut self, order: ForwardedOrder) -> super::Result<()> {
        if let Some(fault) = self.fault() {
            return Err(fault);
        }
        self.commands
            .send(order)
            .map_err(|_| ExecutionError::new("Perpl's trading socket has stopped"))
    }

    fn take_reports(&mut self) -> Vec<ForwardReport> {
        self.reports.try_iter().collect()
    }

    fn head_block(&self) -> u64 {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).head
    }

    fn fault(&self) -> Option<ExecutionError> {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fault
            .clone()
    }

    fn on_report(&mut self, waker: SendWaker) {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).waker = Some(waker);
    }
}

struct Session {
    url: String,
    chain_id: u64,
    key: Arc<ApiKey>,
    shared: Arc<Mutex<Shared>>,
    reports: std_mpsc::Sender<ForwardReport>,
    /// The heartbeat sequence; a gap means frames were lost.
    last_sn: Option<u64>,
    /// The request IDs sent on this connection that have no command status
    /// (`mt` 3) yet, oldest first. The API answers every `mt` 22 frame with
    /// one status, in order, carrying neither the request ID nor a
    /// correlation ID, so its place in this queue says which request it is.
    awaiting_status: std::collections::VecDeque<u64>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

impl Session {
    /// A command status (`mt` 3): the API's answer to the oldest request on
    /// this connection without one. Code 0 only means it took the request;
    /// its outcome comes as an order update. Any other code refused it
    /// outright, with no order update to follow, so it is failed now rather
    /// than left to wait out its last execution block. The status is nested:
    /// `{"mt":3,"sn":..,"status":{"code":400,"error":"last exec block too high"}}`.
    fn on_command_status(&mut self, message: &Value) {
        let Some(rq) = self.awaiting_status.pop_front() else {
            eprintln!("Perpl command status for no request: {message}");
            return;
        };
        let status = &message["status"];
        let code = status["code"]
            .as_u64()
            .or_else(|| message["code"].as_u64())
            .unwrap_or(0);
        if code == 0 {
            return;
        }
        let error = status["error"].as_str().unwrap_or_default();
        eprintln!("Perpl refused request {rq}: {code} {error}");
        let reason = match code {
            429 => super::RATE_LIMITED,
            _ if error.contains("last exec block") => super::COMMAND_REFUSED_LAST_BLOCK,
            _ => super::COMMAND_REFUSED,
        };
        self.report(ForwardReport::Order {
            rq,
            oid: 0,
            status: super::status::FAILED,
            reason,
        });
    }

    fn report(&self, report: ForwardReport) {
        let _ = self.reports.send(report);
        self.wake();
    }

    /// Wake the venue's worker so it polls.
    fn wake(&self) {
        let waker = self
            .shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .waker
            .clone();
        if let Some(waker) = waker {
            waker();
        }
    }

    fn set_head(&self, head: u64) {
        let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        shared.head = shared.head.max(head);
    }

    /// Connect, sign in, and wait for the wallet snapshot and a heartbeat.
    async fn sign_in(&mut self) -> Result<(Socket, WalletSnapshot), String> {
        let mut socket = connect(&self.url).await?;
        let frame = self
            .key
            .sign_in_frame(self.chain_id, now_ms(), &request_nonce()?);
        send_json(&mut socket, &frame).await?;
        self.last_sn = None;
        // A new connection answers only the requests it is sent.
        self.awaiting_status.clear();
        let deadline = Instant::now() + SIGN_IN_TIMEOUT;
        let mut snapshot = None;
        let mut heartbeat = false;
        while snapshot.is_none() || !heartbeat {
            let left = deadline.saturating_duration_since(Instant::now());
            let frame = timeout(left, socket.next())
                .await
                .map_err(|_| "timed out waiting for Perpl's wallet snapshot".to_owned())?;
            let Some(text) = read_frame(&mut socket, frame, "Perpl").await? else {
                continue;
            };
            let message: Value = serde_json::from_str(&text)
                .map_err(|error| format!("Perpl sent invalid JSON ({error}): {text}"))?;
            match message["mt"].as_u64() {
                Some(19) => snapshot = Some(wallet_snapshot(&message)?),
                Some(100) => heartbeat = true,
                _ => {}
            }
            self.on_message(&message)?;
        }
        Ok((socket, snapshot.expect("loop ends with a snapshot")))
    }

    /// Apply one frame: heartbeats move the head, order and account updates
    /// become reports. A sequence gap is an error, so the caller reconnects.
    fn on_message(&mut self, message: &Value) -> Result<(), String> {
        match message["mt"].as_u64() {
            Some(19) => {
                self.last_sn = message["sn"].as_u64();
                for account in message["as"].as_array().into_iter().flatten() {
                    self.report(account_report(account));
                }
            }
            Some(100) => {
                if let Some(head) = message["h"].as_u64() {
                    self.set_head(head);
                }
                let sn = message["sn"].as_u64();
                if let (Some(last), Some(sn)) = (self.last_sn, sn)
                    && sn != last + 1
                {
                    return Err(format!(
                        "Perpl heartbeat sequence jumped from {last} to {sn}"
                    ));
                }
                self.last_sn = sn.or(self.last_sn);
            }
            Some(21) => {
                let accounts = match &message["d"] {
                    Value::Array(accounts) => accounts.iter().collect(),
                    account @ Value::Object(_) => vec![account],
                    _ => Vec::new(),
                };
                for account in accounts {
                    self.report(account_report(account));
                }
            }
            Some(23 | 24) => {
                for order in message["d"].as_array().into_iter().flatten() {
                    if let Some(report) = order_report(order) {
                        self.report(report);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn run(
        mut self,
        mut socket: Socket,
        mut commands: mpsc::UnboundedReceiver<ForwardedOrder>,
    ) {
        loop {
            let ended = self.serve(&mut socket, &mut commands).await;
            let Err(reason) = ended else {
                // The venue was dropped.
                let _ = socket.close(None).await;
                return;
            };
            eprintln!("Perpl trading socket lost ({reason}); reconnecting");
            match self.reconnect().await {
                Ok(fresh) => socket = fresh,
                Err(error) => {
                    self.shared.lock().unwrap_or_else(|e| e.into_inner()).fault =
                        Some(ExecutionError::new(format!(
                            "Perpl trading socket could not reconnect: {error}"
                        )));
                    self.wake();
                    // Refuse what is still queued; the venue is stopping.
                    while let Some(order) = commands.recv().await {
                        self.report(not_sent(&order));
                    }
                    return;
                }
            }
        }
    }

    async fn reconnect(&mut self) -> Result<Socket, String> {
        let deadline = Instant::now() + RECONNECT_LIMIT;
        let mut wait = FIRST_RETRY;
        loop {
            match self.sign_in().await {
                Ok((socket, _snapshot)) => return Ok(socket),
                Err(error) if Instant::now() + wait >= deadline => return Err(error),
                Err(error) => {
                    eprintln!("Perpl trading socket: {error}; retrying in {wait:?}");
                    sleep(wait).await;
                    wait = (wait * 2).min(LAST_RETRY);
                }
            }
        }
    }

    /// Serve one connection until it fails (`Err`, reconnect) or the venue is
    /// dropped (`Ok`).
    async fn serve(
        &mut self,
        socket: &mut Socket,
        commands: &mut mpsc::UnboundedReceiver<ForwardedOrder>,
    ) -> Result<(), String> {
        let mut ping = tokio::time::interval(PING_INTERVAL);
        ping.tick().await;
        let mut last_frame = Instant::now();
        loop {
            tokio::select! {
                frame = socket.next() => {
                    last_frame = Instant::now();
                    let Some(text) = read_frame(socket, frame, "Perpl").await? else {
                        continue;
                    };
                    let message: Value = serde_json::from_str(&text)
                        .map_err(|error| format!("Perpl sent invalid JSON ({error}): {text}"))?;
                    if message["mt"].as_u64() == Some(3) {
                        self.on_command_status(&message);
                    } else if let Some(rq) = rate_limited(&message) {
                        self.report(ForwardReport::Order { rq, oid: 0, status: super::status::FAILED, reason: super::RATE_LIMITED });
                    }
                    self.on_message(&message)?;
                }
                order = commands.recv() => {
                    let Some(order) = order else { return Ok(()) };
                    if let Err(error) = send_json(socket, &order.frame()).await {
                        // The frame may or may not have left: the chain says
                        // which, and its last block bounds the wait.
                        return Err(format!("send failed: {error}"));
                    }
                    self.awaiting_status.push_back(order.rq);
                }
                _ = ping.tick() => {
                    if last_frame.elapsed() > SILENCE_LIMIT {
                        return Err(format!("no frame for {}s", SILENCE_LIMIT.as_secs()));
                    }
                    socket
                        .send(Message::Ping(Vec::new().into()))
                        .await
                        .map_err(|error| format!("ping failed: {error}"))?;
                }
                () = sleep(SILENCE_LIMIT) => {
                    if last_frame.elapsed() > SILENCE_LIMIT {
                        return Err(format!("no frame for {}s", SILENCE_LIMIT.as_secs()));
                    }
                }
            }
        }
    }
}

/// A request the socket refused to send.
fn not_sent(order: &ForwardedOrder) -> ForwardReport {
    ForwardReport::Order {
        rq: order.rq,
        oid: 0,
        status: super::status::FAILED,
        reason: super::NOT_SENT_LOCALLY,
    }
}

/// A command status (`mt` 3 or 31) refusing request `rq` with `429`.
fn rate_limited(message: &Value) -> Option<u64> {
    let status = &message["status"];
    (status["code"].as_u64() == Some(429) || message["code"].as_u64() == Some(429))
        .then(|| message["rq"].as_u64().or_else(|| status["rq"].as_u64()))
        .flatten()
}

pub(crate) fn wallet_snapshot(message: &Value) -> Result<WalletSnapshot, String> {
    let address = message["addr"]
        .as_str()
        .ok_or("Perpl wallet snapshot names no address")?
        .to_ascii_lowercase();
    let account = message["as"]
        .as_array()
        .and_then(|accounts| accounts.first())
        .ok_or("Perpl wallet snapshot has no exchange account; create one and deposit first")?;
    Ok(WalletSnapshot {
        address,
        account_id: account["id"]
            .as_u64()
            .ok_or("Perpl wallet snapshot account has no id")?,
        forwarding: account["fw"].as_bool().unwrap_or(false),
        last_forwarded: account["lfr"].as_u64().unwrap_or(0),
    })
}

fn account_report(account: &Value) -> ForwardReport {
    ForwardReport::Account {
        forwarding: account["fw"].as_bool().unwrap_or(true),
        last_forwarded: account["lfr"].as_u64().unwrap_or(0),
    }
}

pub(crate) fn order_report(order: &Value) -> Option<ForwardReport> {
    Some(ForwardReport::Order {
        rq: order["rq"].as_u64()?,
        oid: order["oid"].as_u64().unwrap_or(0),
        status: u8::try_from(order["st"].as_u64()?).ok()?,
        reason: u16::try_from(order["sr"].as_u64().unwrap_or(0)).unwrap_or(0),
    })
}
