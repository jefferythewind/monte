//! What reaches the live loop from outside: the live stream of market data,
//! with the plan's faults, and the operator's commands. The loop's wait for
//! the next message is where simulated time passes: the feed moves the
//! clock to the next message, or to the end of the loop's timeout when none
//! is due by then. A crash happens there too.
//!
//! The faults happen between the recorders and the strategy: messages are
//! lost, garbled, crossed, delayed, or lag, recorders restart, and the NATS
//! connection can fail.

use super::log::Log;
use super::market::{MarketEvent, MarketEventKind};
use super::plan::Plan;
use super::rng::Rng;
use super::venue::Venue;
use super::*;
use algo_mm_core::clock::SimulatedClock;
use algo_mm_engine::{BookSnapshot, MarketDataUpdate};
use algo_mm_feed::{FeedBookLevel, TradeUpdate};
use algo_mm_market_data::live_publish::{
    LiveEnvelopeMeta, encode_envelope_payload, live_updates_from_market_data_updates,
};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError};

/// Each item with when it happens, in time order.
type Timed<T> = Vec<(u64, T)>;

/// The unwind payload of a simulated kill.
pub(in super::super) struct Crashed;

pub(super) struct SimFeed {
    /// Each message with when it reaches the loop, in delivery order.
    messages: Timed<NatsMessage>,
    cursor: usize,
    disconnect_ns: Option<u64>,
    clock: Rc<SimulatedClock>,
    /// When the current process dies, if it does.
    pub(super) crash_ns: Option<u64>,
    pub(super) operator: Operator,
    /// Brought up to date before the faults the clock passes are logged,
    /// so its lines come first where they are earlier.
    venue: Rc<RefCell<Venue>>,
    log: Rc<Log>,
}

impl SimFeed {
    pub(super) fn new(
        plan: &Plan,
        market: &[MarketEvent],
        clock: Rc<SimulatedClock>,
        venue: Rc<RefCell<Venue>>,
        log: Rc<Log>,
    ) -> Self {
        let disconnect_ns = plan
            .feed
            .disconnect_at_ms
            .map(|at_ms| plan.run.start_ns + at_ms * 1_000_000);
        let (mut messages, mut faults) = schedule(plan, market);
        if let Some(at_ns) = disconnect_ns {
            let dropped = messages.iter().filter(|(at, _)| *at >= at_ns).count();
            faults.push((
                at_ns,
                format!("feed NATS disconnects, {dropped} messages never delivered"),
            ));
            faults.sort_by_key(|(at_ns, _)| *at_ns);
        }
        log.schedule(faults);
        messages.retain(|(at_ns, _)| disconnect_ns.is_none_or(|disconnect| *at_ns < disconnect));
        Self {
            messages,
            cursor: 0,
            disconnect_ns,
            clock,
            crash_ns: None,
            operator: Operator::new(plan, Rc::clone(&log)),
            venue,
            log,
        }
    }

    /// Move the clock to `at_ns`, logging what the venue and the feed's
    /// faults did by then, in time order.
    fn advance_to(&mut self, at_ns: u64) {
        self.clock.advance_to(at_ns);
        self.venue.borrow_mut().catch_up();
        self.log.reach(at_ns);
    }

    /// A process subscribes now: what was published while none was
    /// subscribed never reaches it. Returns how many messages are left.
    pub(super) fn begin_process(&mut self, process: usize) -> usize {
        let now = self.clock.now_ns();
        let missed = self.messages[self.cursor..]
            .iter()
            .take_while(|(at_ns, _)| *at_ns < now)
            .count();
        if missed > 0 {
            self.log.line(
                now,
                format!("feed process {process} subscribes, after {missed} messages it missed"),
            );
        }
        self.cursor += missed;
        self.messages.len() - self.cursor
    }

    /// Kill the process if it dies by `until_ns`: unwind out of the live
    /// loop without the panic hook, so nothing a real kill skips runs.
    fn crash_by(&mut self, until_ns: u64) {
        if let Some(at_ns) = self.crash_ns.filter(|at_ns| *at_ns <= until_ns) {
            self.advance_to(at_ns.max(self.clock.now_ns()));
            self.crash_ns = None;
            std::panic::resume_unwind(Box::new(Crashed));
        }
    }

    fn next_at(&self) -> Option<u64> {
        self.messages.get(self.cursor).map(|(at_ns, _)| *at_ns)
    }

    fn disconnected(&self, by_ns: u64) -> bool {
        self.disconnect_ns.is_some_and(|at_ns| at_ns <= by_ns)
    }
}

impl LiveFeed for SimFeed {
    fn has_pending_data(&mut self) -> anyhow::Result<bool> {
        let now = self.clock.now_ns();
        self.crash_by(now);
        self.operator.collect_answer(now);
        if self.next_at().is_some_and(|at_ns| at_ns <= now) {
            return Ok(true);
        }
        if self.disconnected(now) {
            anyhow::bail!("simulated NATS disconnect");
        }
        Ok(false)
    }

    fn next_message(&mut self, timeout: Duration, _busy_poll: bool) -> anyhow::Result<LiveRead> {
        let now = self.clock.now_ns();
        self.operator.collect_answer(now);
        if self.disconnected(now) {
            anyhow::bail!("simulated NATS disconnect");
        }
        let deadline = now + timeout.as_nanos() as u64;
        let next = self.next_at().filter(|at_ns| *at_ns <= deadline);
        self.crash_by(next.unwrap_or(deadline));
        if let Some(at_ns) = next {
            self.advance_to(at_ns);
            self.operator.hand_over(at_ns);
            self.cursor += 1;
            return Ok(LiveRead::Message(self.messages[self.cursor - 1].1.clone()));
        }
        if let Some(at_ns) = self.disconnect_ns.filter(|at_ns| *at_ns <= deadline) {
            self.advance_to(at_ns);
            anyhow::bail!("simulated NATS disconnect");
        }
        self.advance_to(deadline);
        self.operator.hand_over(deadline);
        Ok(LiveRead::Idle)
    }
}

/// Each market event as the envelope a recorder would publish for it, with
/// the plan's faults applied, in delivery order; and the faults, by when
/// each happened.
fn schedule(plan: &Plan, market: &[MarketEvent]) -> (Timed<NatsMessage>, Timed<String>) {
    let faults = &plan.feed;
    let ms = |at_ms: u64| plan.run.start_ns + at_ms * 1_000_000;
    let mut rngs: BTreeMap<&str, Rng> = BTreeMap::new();
    // Per instrument: session, next sequence, last delivery.
    let mut numbering: BTreeMap<&str, (u64, u64, u64)> = BTreeMap::new();
    let mut log = Vec::new();
    let mut messages = Vec::new();
    for event in market {
        let instrument = event.instrument;
        let rng = rngs
            .entry(instrument)
            .or_insert_with(|| Rng::new(plan.seed, &format!("feed:{instrument}")));
        // Every draw happens for every message, so a rate changes which
        // messages fail and nothing else.
        let lost = rng.bool(faults.drop_rate);
        let garbled = rng.bool(faults.garble_rate);
        let crossed = rng.bool(faults.cross_rate);
        let delay_ns = rng.int(faults.delay_ms.0, faults.delay_ms.1) * 1_000_000;

        let session = faults
            .recorder_restarts
            .iter()
            .filter(|restart| restart.instrument == instrument && ms(restart.at_ms) <= event.at_ns)
            .count() as u64;
        let (current, next, last_at) = numbering.entry(instrument).or_insert((0, 0, 0));
        if *current != session {
            log.push((
                event.at_ns,
                format!("feed recorder restart {instrument} session={session}"),
            ));
            (*current, *next) = (session, 0);
        }
        let sequence = *next;
        *next += 1;
        let fault = |name: &str| {
            (
                event.at_ns,
                format!("feed {name} {instrument} sequence={sequence}"),
            )
        };
        if lost {
            log.push(fault("drop"));
            continue;
        }

        let mut at_ns = event.at_ns + delay_ns;
        for lag in faults
            .lags
            .iter()
            .filter(|lag| lag.instrument == instrument)
        {
            if (ms(lag.at_ms)..ms(lag.at_ms + lag.duration_ms)).contains(&event.at_ns) {
                at_ns = at_ns.max(event.at_ns + lag.lag_ms * 1_000_000);
            }
        }
        // An instrument's messages arrive in order, so a late one holds back
        // those behind it.
        at_ns = at_ns.max(*last_at);
        *last_at = at_ns;

        let mut kind = event.kind.clone();
        if let MarketEventKind::Book(book) = &mut kind
            && crossed
            && !book.bids.is_empty()
            && !book.asks.is_empty()
        {
            std::mem::swap(&mut book.bids, &mut book.asks);
            log.push(fault("cross"));
        }
        let payload = if garbled {
            log.push(fault("garble"));
            b"garbled".to_vec()
        } else {
            envelope(instrument, &kind, event.at_ns, session, sequence)
        };
        let message = NatsMessage {
            subscription_id: 1,
            subject: market_data_subject_for_instrument(&InstrumentId::from(instrument), "default"),
            reply: None,
            payload,
        };
        messages.push((at_ns, message));
    }
    // Stable: messages due together keep the market's order. Then each
    // arrives at its own nanosecond, so whether an order came before or
    // after a message is never a tie.
    messages.sort_by_key(|(at_ns, _)| *at_ns);
    let mut last = 0;
    for (at_ns, _) in &mut messages {
        *at_ns = (*at_ns).max(last + 1);
        last = *at_ns;
    }
    log.sort_by_key(|(at_ns, _)| *at_ns);
    (messages, log)
}

/// One market event as the live packet a recorder publishes.
fn envelope(
    instrument: &str,
    kind: &MarketEventKind,
    at_ns: u64,
    session: u64,
    sequence: u64,
) -> Vec<u8> {
    let update = match kind {
        MarketEventKind::Book(book) => {
            let levels = |levels: &[(f64, f64)]| {
                levels
                    .iter()
                    .map(|(price, quantity)| FeedBookLevel::aggregate(*price, *quantity))
                    .collect::<Vec<_>>()
            };
            MarketDataUpdate::book_snapshot(BookSnapshot::new(
                at_ns,
                instrument,
                levels(&book.bids),
                levels(&book.asks),
            ))
        }
        MarketEventKind::Trade {
            side,
            price,
            quantity,
        } => MarketDataUpdate::trade_update(
            instrument,
            TradeUpdate::new(at_ns, *side, *price, *quantity),
        ),
    };
    let (exchange, symbol) = instrument
        .split_once('.')
        .expect("instrument ids name their exchange");
    let meta = LiveEnvelopeMeta::new(
        exchange,
        symbol,
        sequence as i64,
        format!("simulation-{exchange}-{session}"),
        at_ns as i64,
        at_ns as i64,
    );
    encode_envelope_payload(
        &meta,
        &live_updates_from_market_data_updates(vec![update]),
        at_ns,
    )
    .expect("an envelope serializes")
}

/// The listener's wait for an answer, as `CONTROL_RESPONSE_TIMEOUT`.
const RESPONSE_TIMEOUT_NS: u64 = 2_000_000_000;

/// The operator, through the strategy's control listener: it hands the loop
/// one command at a time and waits for the answer before taking the next.
/// A command it cannot read is refused without reaching the loop.
pub(super) struct Operator {
    sender: Option<SyncSender<strategy_control::PendingControlCommand>>,
    waiting: VecDeque<(u64, serde_json::Value)>,
    in_flight: Option<(
        u64,
        serde_json::Value,
        Receiver<strategy_control::StrategyControlResponse>,
    )>,
    log: Rc<Log>,
}

impl Operator {
    fn new(plan: &Plan, log: Rc<Log>) -> Self {
        Self {
            sender: None,
            waiting: plan
                .control
                .iter()
                .map(|command| {
                    let at_ns = plan.run.start_ns + command.at_ms * 1_000_000;
                    (at_ns, command.command.clone())
                })
                .collect(),
            in_flight: None,
            log,
        }
    }

    /// The loop asks for more data, so a pass has begun since the last
    /// hand-over: take the answer, or give up after the listener's timeout.
    fn collect_answer(&mut self, now: u64) {
        let Some((handed_ns, command, response_rx)) = &self.in_flight else {
            return;
        };
        let answer = match response_rx.try_recv() {
            Ok(response) => format!("accepted={} {}", response.accepted, response.message),
            Err(TryRecvError::Empty) if now < handed_ns + RESPONSE_TIMEOUT_NS => return,
            Err(_) => "timed out".to_owned(),
        };
        let after_ms = (now - handed_ns) / 1_000_000;
        self.log.line(
            now,
            format!("control {command} answered after {after_ms}ms: {answer}"),
        );
        self.in_flight = None;
    }

    /// The loop's wait ends at `now`: hand over what is due, one at a time.
    fn hand_over(&mut self, now: u64) {
        while self.in_flight.is_none()
            && self.waiting.front().is_some_and(|(at_ns, _)| *at_ns <= now)
        {
            let (_, command) = self.waiting.pop_front().expect("a waiting command");
            let parsed =
                serde_json::from_value::<strategy_control::StrategyControlCommand>(command.clone());
            let parsed = match parsed {
                Ok(parsed) => parsed,
                Err(error) => {
                    self.log
                        .line(now, format!("control {command} refused: {error}"));
                    continue;
                }
            };
            let (response_tx, response_rx) = std::sync::mpsc::sync_channel(1);
            let sender = self.sender.as_ref().expect("a process listens");
            if sender
                .try_send(strategy_control::PendingControlCommand {
                    command: parsed,
                    response_tx,
                })
                .is_err()
            {
                self.log
                    .line(now, format!("control {command} refused: queue full"));
                continue;
            }
            self.in_flight = Some((now, command, response_rx));
        }
    }

    /// A new process listens on `sender` from `now`. A command the last
    /// one held is never answered, and those sent while none ran found no
    /// responder. `resume` is a command the operator sends to the new one.
    pub(super) fn restart(
        &mut self,
        sender: SyncSender<strategy_control::PendingControlCommand>,
        now: u64,
        resume: Option<(u64, serde_json::Value)>,
    ) {
        if let Some((_, command, _)) = self.in_flight.take() {
            self.log
                .line(now, format!("control {command} lost: the process died"));
        }
        while self.waiting.front().is_some_and(|(at_ns, _)| *at_ns < now) {
            let (_, command) = self.waiting.pop_front().expect("a waiting command");
            self.log
                .line(now, format!("control {command} lost: no process ran"));
        }
        if let Some(resume) = resume {
            let index = self
                .waiting
                .partition_point(|(at_ns, _)| *at_ns <= resume.0);
            self.waiting.insert(index, resume);
        }
        self.sender = Some(sender);
    }
}
