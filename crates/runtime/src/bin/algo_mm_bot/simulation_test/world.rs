//! One run of a plan: the market, the venue, and the feed, and the bot's
//! processes trading on them one after another on a simulated clock.
//!
//! A process is the real live loop (`drive_live`) with its runtime and
//! strategy; its post-trade records and telemetry go nowhere. It trades
//! until the market data runs out or the connection fails, then shuts down
//! gracefully; or it is killed. A killed process does nothing more, and
//! the requests it sent still land. After `restart.delay_ms` the next
//! process starts up as production does: it refuses to start while
//! requests are pending, cancels what the account rests
//! (`algo_mm_venues::resting_at_startup`), reads the account's position,
//! and starts from it, `Stopped` until an operator resumes it.

use super::feed::{Crashed, SimFeed};
use super::log::Log;
use super::plan::{Plan, TRADED};
use super::venue::{Key, SimVenue, Venue};
use super::*;
use algo_mm_core::clock::SimulatedClock;
use algo_mm_runtime::build_strategy_engine_starting_at;
use algo_mm_venues::resting_at_startup::{RestingAtStartup, cancel_resting_at_startup};
use std::cell::RefCell;
use std::rc::Rc;

/// What a run left behind.
pub(super) struct Run {
    /// The strategy's position as the last process left it.
    pub(super) strategy_position: f64,
    /// The account's position less fills still on their way to the last
    /// process: what it should believe.
    pub(super) venue_position: f64,
    /// Orders the account still rests.
    pub(super) resting: usize,
    pub(super) processes: usize,
    pub(super) fills: usize,
    /// Simulated time from the run's start to its end.
    pub(super) simulated_ns: u64,
    /// The simulator's log, which two runs of the same plan must agree on.
    pub(super) log: Vec<String>,
}

/// A bound on restarts, so a plan that never lets a process start ends.
const MAX_PROCESSES: usize = 64;

/// Run `plan`; with `print`, print the simulator's log as it happens.
pub(super) fn run(plan: &Plan, config: &RuntimeConfig, print: bool) -> Run {
    let clock = Rc::new(SimulatedClock::install(plan.run.start_ns));
    let log = Rc::new(Log::new(plan.run.start_ns, print));
    let ms = |at_ms: u64| plan.run.start_ns + at_ms * 1_000_000;
    let traded = InstrumentId::from(TRADED);
    let market = Rc::new(market::generate(plan));
    log.line(
        plan.run.start_ns,
        format!(
            "run starts: seed={:#x} duration={}ms market_events={} crashes_at_ms={:?} \
             restart_delay={}ms resume_after_ms={:?} disconnect_at_ms={:?}",
            plan.seed,
            plan.run.duration_ms,
            market.len(),
            plan.crashes_at_ms,
            plan.restart.delay_ms,
            plan.restart.resume_after_ms,
            plan.feed.disconnect_at_ms,
        ),
    );
    let seconds = |at_ns: u64| {
        format!(
            "{:.6}s",
            at_ns.saturating_sub(plan.run.start_ns) as f64 / 1e9
        )
    };
    let venue = Rc::new(RefCell::new(Venue::new(
        plan,
        Rc::clone(&market),
        Rc::clone(&log),
    )));
    let mut feed = SimFeed::new(
        plan,
        &market,
        Rc::clone(&clock),
        Rc::clone(&venue),
        Rc::clone(&log),
    );
    let mut crashes = plan.crashes_at_ms.iter().map(|at_ms| ms(*at_ms)).peekable();
    let restart_delay_ns = plan.restart.delay_ms * 1_000_000;

    let mut process = 0;
    let strategy_position = loop {
        assert!(
            process < MAX_PROCESSES,
            "{MAX_PROCESSES} processes never finished the run"
        );
        if process > 0 {
            let now = clock.now_ns();
            log.line(
                now,
                format!(
                    "restart triggered: process {process} starts up after {}ms, at {}",
                    plan.restart.delay_ms,
                    seconds(now + restart_delay_ns)
                ),
            );
            clock.advance_to(now + restart_delay_ns);
        }
        {
            let mut venue = venue.borrow_mut();
            venue.catch_up();
            log.line(
                clock.now_ns(),
                format!(
                    "process {process} starting up: {} orders rest, {} requests pending, \
                     venue position {}",
                    venue.resting_count(),
                    venue.pending_requests(),
                    venue.position
                ),
            );
        }
        let position = match start_up(&venue) {
            Ok(position) => position,
            Err(error) => {
                log.line(
                    clock.now_ns(),
                    format!("process {process} startup refused: {error}"),
                );
                process += 1;
                continue;
            }
        };
        let ready_ns = clock.now_ns();
        log.line(
            ready_ns,
            format!("process {process} starts at position {position}"),
        );
        let remaining = feed.begin_process(process);
        if remaining == 0 && plan.feed.disconnect_at_ms.is_none() {
            log.line(
                ready_ns,
                format!("process {process} ended: no market data left"),
            );
            break position;
        }

        let mut comms = strategy_control::StrategyComms::offline("Strategy:simulation");
        comms.context.session_id = format!("simulation-{process}");
        // An operator resumes a restarted process.
        let resume = plan
            .restart
            .resume_after_ms
            .filter(|_| process > 0)
            .map(|after_ms| {
                (
                    ready_ns + after_ms * 1_000_000,
                    serde_json::json!({"command": "set_mode", "mode": "Normal"}),
                )
            });
        let resume_ns = resume.as_ref().map(|(at_ns, _)| *at_ns);
        feed.operator
            .restart(comms.control_sender(), ready_ns, resume);
        while crashes.next_if(|at_ns| *at_ns < ready_ns).is_some() {}
        feed.crash_ns = crashes.next();

        let engine = build_strategy_engine_starting_at(
            config,
            &SignalRegistry::with_builtins(),
            0,
            BTreeMap::from([(traded.clone(), position)]),
            // The simulated venue publishes no size grid or minimums.
            BTreeMap::new(),
        )
        .expect("the plan's strategy builds");
        let sink = RuntimePostTradeSink::disconnected();
        let runner = StrategyRunner::new(engine, SimVenue::new(Rc::clone(&venue), process), sink);
        let mut runtime = LiveRuntime::new(
            runner,
            config,
            Duration::from_millis(plan.run.shutdown_grace_ms),
        )
        .expect("the live runtime builds");
        runtime.apply_initial_mode(Some(match process {
            0 => StrategyMode::Normal,
            _ => StrategyMode::Stopped,
        }));
        let settings = ShadowLiveSettings {
            // Without a disconnect, a process ends after the last message.
            max_messages: plan
                .feed
                .disconnect_at_ms
                .is_none()
                .then_some(remaining as u64),
            ..ShadowLiveSettings::default()
        };
        log.line(
            ready_ns,
            format!(
                "process {process} runs: mode {:?}, crash {}, operator resume {}, {remaining} \
                 messages left",
                if process == 0 {
                    StrategyMode::Normal
                } else {
                    StrategyMode::Stopped
                },
                feed.crash_ns
                    .map_or("none".to_owned(), |at_ns| format!("at {}", seconds(at_ns))),
                resume_ns.map_or("none".to_owned(), |at_ns| format!("at {}", seconds(at_ns))),
            ),
        );
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drive_live(&mut runtime, &mut feed, &comms, &settings, "simulation")
        }));
        let outcome = match result {
            Err(payload) if payload.is::<Crashed>() => {
                let venue = venue.borrow();
                log.line(
                    clock.now_ns(),
                    format!(
                        "process {process} crashed: killed by the plan with {} orders resting, \
                         {} requests in flight; strategy position {}, venue position {}",
                        venue.resting_count(),
                        venue.pending_requests(),
                        runtime
                            .runner
                            .engine
                            .strategy
                            .position_for_instrument(&traded),
                        venue.position
                    ),
                );
                process += 1;
                continue;
            }
            Err(payload) => std::panic::resume_unwind(payload),
            Ok(Ok(summary)) => summary,
            Ok(Err(error)) => error.to_string(),
        };
        // Less the loop's statistics, some timed on the real clock.
        let outcome = outcome.split(" shadow-live ").next().unwrap_or_default();
        log.line(
            clock.now_ns(),
            format!("process {process} ended: {outcome}"),
        );
        break runtime
            .runner
            .engine
            .strategy
            .position_for_instrument(&traded);
    };

    let mut venue = venue.borrow_mut();
    venue.catch_up();
    log.line(
        clock.now_ns(),
        format!(
            "run ends after {} processes: {} orders rest, strategy position {strategy_position}, \
             venue position {}, {} fills",
            process + 1,
            venue.resting_count(),
            venue.position,
            venue.fills
        ),
    );
    Run {
        strategy_position,
        venue_position: venue.position - venue.unreported_quantity(process),
        resting: venue.resting_count(),
        processes: process + 1,
        fills: venue.fills,
        simulated_ns: clock.now_ns() - plan.run.start_ns,
        log: log.take(),
    }
}

/// Production startup: refuse a pending request, cancel what the account
/// rests or refuse to start, then read the position.
fn start_up(venue: &Rc<RefCell<Venue>>) -> Result<f64, String> {
    struct Startup<'a>(&'a Rc<RefCell<Venue>>);

    impl RestingAtStartup for Startup<'_> {
        type Order = Key;

        fn resting_orders(&mut self) -> Result<Vec<Key>, ExecutionError> {
            let mut venue = self.0.borrow_mut();
            venue.catch_up();
            Ok(venue.resting_keys())
        }

        fn cancel(&mut self, orders: &[Key]) -> Result<(), ExecutionError> {
            let landed_ns = self.0.borrow_mut().startup_cancels(orders);
            let now = algo_mm_core::clock::simulated_now_ns().expect("a simulated clock");
            algo_mm_core::clock::sleep(Duration::from_nanos(landed_ns.saturating_sub(now)));
            Ok(())
        }
    }

    {
        let mut venue = venue.borrow_mut();
        venue.catch_up();
        let pending = venue.pending_requests();
        if pending > 0 {
            return Err(format!("{pending} requests pending"));
        }
    }
    cancel_resting_at_startup(&mut Startup(venue), "simulated")
        .map_err(|error| error.to_string())?;
    let mut venue = venue.borrow_mut();
    venue.catch_up();
    Ok(venue.position)
}
