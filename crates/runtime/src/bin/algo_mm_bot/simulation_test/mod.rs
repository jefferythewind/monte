//! Deterministic simulation test of the live bot.
//!
//! A seed decides a plan (`plan.rs`): the market, the faults on the live
//! stream and at the venue, the strategy, the commands an operator sends
//! it, and when the process is killed and restarted. The real live loop
//! (`drive_live`) then runs on a simulated clock (`world.rs`), reading
//! envelopes from a simulated feed (`feed.rs`) built from a simulated
//! market (`market.rs`), and trading on one generic simulated venue
//! (`venue.rs`). Nothing leaves the test thread: no threads, files,
//! sockets, or environment variables.
//!
//! The venue is the source of truth, and every run is checked against it:
//! - the strategy's position is the account's, less fills still on their
//!   way to it;
//! - after the last process shuts down, nothing rests at the venue.
//!
//! It runs only when asked, so `cargo test` and CI skip it. Set exactly one
//! of `SEED`, `SEEDS` or `PLAN`.
//!
//! ```sh
//! # One seed's plan; a failure prints the plan:
//! SEED=0x2a cargo test -p algo-mm-runtime --bin algo_mm_bot simulation_test -- --ignored --nocapture
//! # Every seed in a range, end excluded, in one process; a failure is
//! # printed as it happens, and the run fails at the end if any did.
//! # `--release` runs 6-8x faster, which pays for its build past a few seeds:
//! SEEDS=1..1000 cargo test --release -p algo-mm-runtime --bin algo_mm_bot simulation_test -- --ignored --nocapture
//! # A plan from a file: a failure's plan saved, or one in `scenarios/`. Tests run
//! # in `crates/runtime`, so give an absolute path or one relative to it:
//! PLAN=plan.json cargo test -p algo-mm-runtime --bin algo_mm_bot simulation_test -- --ignored --nocapture
//! # Print the simulator's log, each line stamped with simulated seconds,
//! # between the bot's own lines:
//! SIM_LOG=1 SEED=0x2a cargo test -p algo-mm-runtime --bin algo_mm_bot simulation_test -- --ignored --nocapture
//! # Also run it a second time and check both runs agree:
//! CHECK_DETERMINISM=1 SEED=0x2a cargo test -p algo-mm-runtime --bin algo_mm_bot simulation_test -- --ignored
//! ```
//!
//! `scenarios/` holds hand-written plans, each for one kind of fault. A
//! plan's seed still decides its run's draws, such as the market's path,
//! so a plan runs the same way every time.

use super::*;

mod feed;
mod log;
mod market;
mod plan;
mod rng;
mod venue;
mod world;

pub(super) use feed::Crashed;
use plan::{Plan, REFERENCE, TICK_SIZE, TRADED};

#[test]
#[ignore = "run with SEED, SEEDS or PLAN and --ignored"]
fn simulation_test() {
    let determinism = env::var_os("CHECK_DETERMINISM").is_some();
    let print = env::var_os("SIM_LOG").is_some();
    match (env::var("SEED"), env::var("SEEDS"), env::var("PLAN")) {
        (Ok(seed), Err(_), Err(_)) => {
            run_plan(&Plan::from_seed(parse_seed(&seed)), determinism, print)
        }
        (Err(_), Ok(seeds), Err(_)) => sweep(&seeds, determinism, print),
        (Err(_), Err(_), Ok(path)) => run_plan(&load_plan(Path::new(&path)), determinism, print),
        _ => panic!(
            "set exactly one of SEED (a seed, decimal or 0x hex), SEEDS (a range, such as \
             1..1000) or PLAN (a plan file)"
        ),
    }
}

fn run_plan(plan: &Plan, determinism: bool, print: bool) {
    if let Err(problems) = check(plan, determinism, print) {
        panic!(
            "SEED={:#x} failed: {problems}\nSIM_LOG=1 prints the simulator's log.\nplan:\n{}",
            plan.seed,
            serde_json::to_string_pretty(plan).expect("a plan serializes")
        );
    }
}

/// Every seed in `seeds`, `START..END`. A run that panics fails like any
/// other, and the sweep goes on.
fn sweep(seeds: &str, determinism: bool, print: bool) {
    let (start, end) = seeds
        .split_once("..")
        .map(|(start, end)| (parse_seed(start), parse_seed(end)))
        .unwrap_or_else(|| panic!("SEEDS={seeds}: expected START..END"));
    let mut failed = Vec::new();
    for seed in start..end {
        let plan = Plan::from_seed(seed);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            check(&plan, determinism, print)
        }))
        .unwrap_or_else(|payload| Err(format!("panicked: {}", panic_message(payload.as_ref()))));
        if let Err(problems) = result {
            println!("SEED={seed:#x} failed: {problems}");
            failed.push(format!("{seed:#x}"));
        }
    }
    assert!(
        failed.is_empty(),
        "{} of {} seeds failed: {}",
        failed.len(),
        end.saturating_sub(start),
        failed.join(", ")
    );
}

fn load_plan(path: &Path) -> Plan {
    let text =
        fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn parse_seed(text: &str) -> u64 {
    match text.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => text.parse(),
    }
    .unwrap_or_else(|error| panic!("SEED={text}: {error}"))
}

/// Run `plan` and check it against the venue; with `determinism`, run it
/// again and check both runs agree. With `print`, print the first run's log.
fn check(plan: &Plan, determinism: bool, print: bool) -> Result<(), String> {
    let config = runtime_config(plan);
    let started = std::time::Instant::now();
    let run = world::run(plan, &config, print);
    println!(
        "SEED={:#x} position={} crashes={} fills={} simulated={:.1}s wall={:.2}s",
        plan.seed,
        run.venue_position,
        run.processes - 1,
        run.fills,
        run.simulated_ns as f64 / 1e9,
        started.elapsed().as_secs_f64(),
    );
    let mut problems = Vec::new();
    let tolerance = 1e-9 * run.venue_position.abs().max(1.0);
    if (run.strategy_position - run.venue_position).abs() > tolerance {
        problems.push(format!(
            "the strategy's position is {}, the venue's {}",
            run.strategy_position, run.venue_position
        ));
    }
    if run.resting > 0 {
        problems.push(format!("{} orders rest after shutdown", run.resting));
    }
    if determinism {
        let again = world::run(plan, &config, false);
        if let Some(line) = (0..run.log.len().max(again.log.len()))
            .find(|line| run.log.get(*line) != again.log.get(*line))
        {
            problems.push(format!(
                "nondeterministic: the runs differ first at log line {line}: {:?} vs {:?}",
                run.log.get(line),
                again.log.get(line)
            ));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("; "))
    }
}

/// A Quoter on the traded instrument, valued off the plan's instrument.
fn runtime_config(plan: &Plan) -> RuntimeConfig {
    let strategy = &plan.strategy;
    let traded = TRADED;
    let venue = serde_json::json!({
        "type": "Hyperliquid",
        "instrument": traded,
        "tick_size": TICK_SIZE,
        "native_id": "MON",
        "leverage": 1
    });
    let config = serde_json::json!({
        "strategy_id": "Strategy:simulation",
        "venue": venue,
        "strategy": {
            "actors": [{
                "id": "Quoter:q",
                "type": "Quoter",
                "valuation": "Midpoint:fair",
                "instrument": traded,
                "post_only": strategy.post_only,
                "quantity": strategy.quantity,
                "iterations_widen": strategy.iterations_widen,
                "iterations_max": strategy.iterations_max,
                "baseline_edge_bps": strategy.baseline_edge_bps,
                "prop_skew_entry": strategy.prop_skew_entry,
                "prop_skew_exit": strategy.prop_skew_exit,
                "prop_maintain": strategy.prop_maintain,
                "price_change_mode": strategy.price_change_mode
            }],
            "signals": [{
                "id": "Midpoint:fair",
                "type": "Midpoint",
                "instrument": strategy.valuation_instrument
            }],
            "feeds": [{"instrument": traded}, {"instrument": REFERENCE}],
            "pnl_mark_signal": "Midpoint:fair",
            // Out of reach, so drawdown never stops the strategy unless an
            // operator lowers them.
            "pnl_monitor_params": {
                "drawdown_reduce": 1e12,
                "drawdown_shutdown": 1e12
            }
        }
    });
    RuntimeConfig::from_json(&config.to_string()).expect("the plan's runtime config is valid")
}
