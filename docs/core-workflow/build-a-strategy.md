# Build A Strategy

- **You configure a Strategy in Python and run it in Rust.** `Strategy`
  collects the Signals its Actor valuations and PnL mark reference and infers
  the feeds; you list neither.
- **Simulation runs the same code as live.** Signals, Actors, and the order
  manager run unchanged; the exchange simulator stands in for the venue.
- **Simulated fills pay fees,** by default each venue's lowest-volume tier;
  set `fees_bps` to simulate others. Gas is not charged: account for it on
  on-chain venues separately.
- **Simulate out of sample from the fitting period** before trading live, and
  review when the valuation was invalid or produced outliers.
- **Compare parameter sets in one batch.** It reads data and evaluates Signals
  once, and each case gets its own simulator copy, so cases never take each
  other's liquidity.
- **Positions are per instrument,** so they appear in the action and response
  CSVs, not in `states.csv`.
- **Check [Simulating Each Venue](#simulating-each-venue)** for the clock
  and latencies that have matched live on a venue.
- **Set `ALGO_MM_CARGO_PROFILE=release` for simulations over real data.**
  The wrapper otherwise runs a `dev` build, which gives identical results
  5-7x slower.

Concepts: [Strategies](../concepts/strategies/README.md),
[Actors](../concepts/actors/README.md). Simulator rules:
[Execution And Simulator Semantics](../concepts/execution-and-simulator-semantics.md).

## Contents

- [Workflow](#workflow)
- [Configure Actors and Strategy](#configure-actors-and-strategy)
- [Run A Strategy Simulation](#run-a-strategy-simulation)
- [Compare Parameterizations](#compare-parameterizations)
- [Outputs](#outputs)
- [Validation](#validation)
- [Simulating Each Venue](#simulating-each-venue)

## Workflow

1. Produce fair value from Signals.
2. Choose Actor parameters.
3. Replay or simulate.
4. Run live with the same Signal graph.

Signals define fair value; Actors consume it. A Strategy config bundles the
Signals, Actors, risk parameters, and PnL monitor parameters.

## Configure Actors and Strategy

```python
from algo_trading.fit_signals import SpreadFilteredMidpointFitSignal
from algo_trading.signals import LinearCombination, Midpoint, PriceForSize
from algo_trading.strategy import Quoter, Strategy

instrument = "KURU2.MONUSDC"

fair_value = LinearCombination(
    weights=[0.8, 0.2],
    signals=[
        PriceForSize("COINBASE.MONUSD", target_qty=10_000),
        Midpoint("OKX.MONUSDT"),
    ],
)

quoter = Quoter(
    valuation=fair_value,
    instrument=instrument,
    quantity=1_000,
    iterations_widen=50,
    iterations_max=100,
    baseline_edge_bps=2,
    prop_skew_entry=0.5,
    prop_skew_exit=0.25,
    prop_maintain=0.3,
)

pnl_mark_signal = SpreadFilteredMidpointFitSignal(
    instrument,
    max_relative_spread=0.01,
).get_signal()

strategy = Strategy(
    actors=[quoter],
    pnl_mark_signal=pnl_mark_signal,
    pnl_monitor_params={
        "drawdown_reduce": 500,
        "drawdown_shutdown": 1_500,
        "pnl_mark_resume_delay_seconds": 10,
    },
)
```

`Strategy` includes the Signals referenced by Actor valuations and the PnL mark,
and infers the required feeds from Actors and Signals. Parameter meanings are
in [Actors](../concepts/actors/README.md#shared-parameters) and
[Strategy Config](../concepts/strategies/config.md#top-level-keys).

## Run A Strategy Simulation

Strategy simulation replays historical market-data files and routes the
Strategy's orders into the Rust exchange simulator: the main bridge between
fitted research Signals and live deployment.

`StrategySimulation` builds the simulation spec, writes it as a JSON config
next to the requested outputs, and runs the `strategy_simulation` binary from
`algo-mm-runtime`. The spec holds:

- The generated Strategy config. The PnL mark comes from it
  (`pnl_mark_signal`), not from the simulation spec.
- Historical feed instruments and the time window (`start_ns`, `end_ns`, and
  an optional earlier `init_ns` for warm-up).
- The executable instrument (`SimulatorConfig`) with its
  [latency parameters](../concepts/execution-and-simulator-semantics.md#latency-parameters),
  and tick sizes.
- Which of the action, response, fill, and state CSVs to write, and where;
  a run writes only the ones it names (see [Outputs](#outputs)).

The example below replays the checked-in `KURU2.MONUSDC` fixture window, which
holds no reference feed, so its valuation is the traded instrument's own
midpoint. A real strategy prices off other venues, as the config example
above does.

```python
import csv
from pathlib import Path

from algo_trading.signals import Midpoint
from algo_trading.strategy import (
    Quoter,
    SimulationOutput,
    SimulatorConfig,
    Strategy,
    StrategySimulation,
)

repo = Path.cwd()
valuation = Midpoint("KURU2.MONUSDC")

quoter = Quoter(
    valuation=valuation,
    instrument="KURU2.MONUSDC",
    quantity=1_000,
    iterations_widen=1,
    iterations_max=3,
    baseline_edge_bps=0.5,
    prop_skew_entry=0,
    prop_skew_exit=0,
    prop_maintain=0,
)

strategy = Strategy(
    actors=[quoter],
    pnl_mark_signal=valuation,
    pnl_monitor_params={
        "drawdown_reduce": 500,
        "drawdown_shutdown": 1_000,
    },
    max_short_position=10_000,
)

# The run writes only the CSVs it names; this example reads fills and states.
output = SimulationOutput(repo / "target/simulation", {"fills", "states"})

simulation = StrategySimulation(
    strategy=strategy,
    market_data_root=repo / "tests/fixtures/market_data",
    start_ns=1792421220000000000,
    end_ns=1792421820000000000,
    output=output,
    simulator=SimulatorConfig(
        "KURU2.MONUSDC",
        submit_latency_to_md_ms=400,
        cancel_latency_to_md_ms=400,
    ),
    instruments=["KURU2.MONUSDC"],
    tick_sizes={"KURU2.MONUSDC": 0.000001},
)

result = simulation.run(repo)
fills = list(csv.DictReader(result.fills_csv.open()))
states = list(csv.DictReader(result.states_csv.open()))

print(result.summary)
print(fills[:3])
print(states)
```

### What the simulator models

- **The same code path as live.** Signals, Actors, and the order manager run
  unchanged; the simulator answers in the same order-event shape a live
  venue does.
- **Latency is set per instrument** in `SimulatorConfig`:
  `submit_latency_to_md_ms`, `cancel_latency_to_md_ms`,
  `modify_latency_to_md_ms`, and `fill_delta_vs_md_ms`, all `0` by default.
  On Hyperliquid, Binance perps, Bybit, and OKX, `clock="venue"` matches on
  the venue's own time instead, with
  `response_latency_ms` from the venue to the Strategy; see
  [Venue Time](../concepts/execution-and-simulator-semantics.md#venue-time).
- **Passive orders queue behind real orders** at their price, and fill from
  recorded trades: a trade through our price fills us, up to the trade's size.
  On a level venue the queue ahead is an estimate.
- **Crossing orders fill against visible recorded liquidity** at its prices,
  and liquidity a simulated order takes stays taken.
- **Fees:** a passive fill pays its instrument's maker fee and any other its
  taker fee, in bps of notional, as its `fee_quote`. Defaults are each
  venue's lowest-volume tier (`default_fee_bps` in
  `crates/venues/src/fees.rs`); `fees_bps` overrides them per instrument,
  for example to see what a better tier is worth.
- **Simplifications:** no gas, simulated orders never match each other, and
  only GTC limit and IOC orders.

The full rules: [Execution And Simulator Semantics](../concepts/execution-and-simulator-semantics.md)
and the [Simulator Fill Model](../concepts/simulator-fill-model/README.md).

## Compare Parameterizations

Use `StrategySimulationBatch` to replay several Strategies over the same
window. It reads market data and evaluates the union of all Signals once, then
fans the signal context out to each case; each case has its own order manager
and simulator copy, so cases do not take each other's simulated liquidity.

```python
from algo_trading.strategy import SimulationCase, StrategySimulationBatch

cases = []
for edge_bps in [1, 2, 4, 8]:
    strategy = Strategy(
        actors=[
            Quoter(
                valuation=valuation,
                instrument="KURU2.MONUSDC",
                quantity=1_000,
                iterations_widen=1,
                iterations_max=3,
                baseline_edge_bps=edge_bps,
                prop_skew_entry=0,
                prop_skew_exit=0,
                prop_maintain=0,
            )
        ],
        pnl_mark_signal=valuation,
        pnl_monitor_params={
            "drawdown_reduce": 500,
            "drawdown_shutdown": 1_000,
        },
    )
    name = f"edge_{edge_bps}bps"
    cases.append(
        SimulationCase(
            name=name,
            strategy=strategy,
            # Summary only; pass CSV names to write rows too.
            output=SimulationOutput(repo / "target/sim_batch" / name),
        )
    )

batch = StrategySimulationBatch(
    cases=cases,
    market_data_root=repo / "tests/fixtures/market_data",
    start_ns=1792421220000000000,
    end_ns=1792421820000000000,
    simulator=SimulatorConfig("KURU2.MONUSDC"),
    instruments=["KURU2.MONUSDC"],
    tick_sizes={"KURU2.MONUSDC": 0.000001},
)

batch_result = batch.run(repo)
print(batch_result.summary["strategies"])
```

## Outputs

`simulation.run(...)` returns a `SimulationResult`:

- `summary`: parsed summary JSON with aggregate counts, PnL, and
  per-instrument stats. Single-case top-level fields are `pnl`, `closed_usd`,
  and `instr_stats`; a batch summary maps each case name to its summary under `strategies`.
- `summary_json`: the path of the same summary on disk, `summary.json` in the
  run's directory. Every run writes it; a batch writes each case's own summary
  in that case's directory.

`SimulationOutput(directory, csvs)` names the directory for the run's
`simulation.json`, `strategy.json`, and `summary.json`, and which CSVs to write there as
`<name>.csv`: any of `"actions"`, `"responses"`, `"fills"`, and `"states"`
(`SIMULATION_CSVS`). It writes none by default, leaving the summary as the
whole result; `{"fills", "states"}` is a common choice. `result.actions_csv`,
`result.responses_csv`, `result.fills_csv`, and `result.states_csv` are each
the file's path, or `None` when the run did not write it. Before running, a
simulation deletes any of those four CSVs and any `summary.json` already in
the directory, so a rerun that asks for fewer, or fails, leaves none from the
earlier run behind; other files there are kept.

- `actions_csv`: Strategy submits, cancels, modifies, and IOC submits with
  decision context, including `position_instr`, the instrument position at the
  action.
- `responses_csv`: simulated `accepted`, `rejected`, `cancel_accepted`,
  `cancel_rejected`, and `expired` rows: every response but fills.
- `fills_csv`: `fill` rows, with the same columns as `responses_csv`,
  including `position_instr_after_fill`.
- `states_csv`: one row when the run is ready and one per Strategy mode
  change (for example `normal` to `normal_paused`), with PnL, high-water mark,
  drawdown, fair value, and fair value validity at that moment. Positions are
  per instrument, so they are in the action and fill CSVs instead.

Read the paths with `csv.DictReader`, pandas, DuckDB, or any CSV reader. Row
contents are described in [Post-Trade Analysis](post-trade-analysis.md).

To follow every response in order, concatenate `responses_csv` and
`fills_csv` (they share columns) and sort by `timestamp`. Order IDs in every
file are numbered the same whichever CSVs a run writes, so
`internal_order_id` joins rows across files.

## Validation

Simulated PnL is after trading fees at the instrument's default tier, or
`fees_bps`, but before gas. Include gas in a separate cost analysis for
on-chain venues.

Before live trading:

- Simulate on a period out of sample from fitting.
- Review valuation outliers and the share of time the valuation is invalid;
  repeated issues often point to Signal behavior that should be understood
  before promotion.
- Inspect action and response records for bad fills, unexpected cancels, and
  periods where the Strategy was active with stale or invalid fair value.
- Use interesting fills as starting points in [Signal Viewer](signal-viewer.md).
- Compare performance across liquidity regimes with
  [Market Stats](../operations/market-stats.md).

## Simulating Each Venue

What has matched live trading on each venue: the simulator settings to start
from, how they were found, and where simulation still differs from live. Add
a venue once a live run has been compared with simulation, and say how.

The settings are found by replaying a live run's own orders through the
simulator at their send times, with no Strategy in the loop, and comparing,
order by order, what the simulator predicted (accepted or rejected, filled or
not, and when) with what the venue did. Matching a full simulation's totals
to live instead, such as its traded volume, can be misleading: a longer
latency adds fills by leaving orders resting longer, mostly fills live never
got, which can stand in for a queue model that fills too little.

### Hyperliquid

- **Simulate on venue time, with latencies measured from the live host:**
  `clock="venue"`, `submit_latency_to_md_ms`, `modify_latency_to_md_ms`,
  and `cancel_latency_to_md_ms` of `225`, and `response_latency_ms=230`.
  Both are medians from the tok colo: Hyperliquid stamped live modifies
  228 ms after their send, and new orders showed in its book 220 ms after
  (see
  [Hyperliquid order entry timestamps](../venues/order-entry/hyperliquid.md#timestamps)),
  and fills reached the strategy 227 to 249 ms after Hyperliquid stamped
  them. The two are close because each is a one-way trip between the host
  and Hyperliquid; on another host, measure both again.
- **It predicts the venue best.** Replaying a live Quoter's orders on
  `HYPERLIQUID.MONUSDCP` (9 hours from the tok colo on 2026-12-01, 6,698
  orders, 523 filled):

  | Simulator | Its fills that live also got | Live fills it predicted | F1 | Fill time vs live |
  | --- | --- | --- | --- | --- |
  | Venue time, 200 ms | 94% | 73% | 0.82 | Same trade |
  | Venue time, 225 ms | 92% | 74% | 0.82 | Same trade |
  | Venue time, 275 ms | 81% | 75% | 0.78 | Same trade |
  | Receive time, 300 ms | 92% | 68% | 0.79 | 258 ms late (± 43) |
  | Receive time, 400 ms | 89% | 72% | 0.79 | 260 ms late (± 42) |

  On venue time every fill the simulator and live agree on lands on the
  same trade. Request latencies from 150 to 230 ms score alike (F1 0.816
  to 0.824), so the replay confirms the measured latency rather than
  choosing it; past 240 ms, latencies predict more of live's fills but add
  more that never happened. Response latency does not change this replay,
  whose orders are fixed: it is measured, not fitted.
- **Plain cancels are slower.** Hyperliquid stamped them 518 ms after
  their send at the median. The replay above used one latency for
  every request; a `cancel_latency_to_md_ms` near 500 ms would match the
  measurement but has not been checked against live.
- **Expect simulation to be pessimistic about fills.** It missed 27% of
  live's fills, mostly orders that rested in the simulator but never filled
  there, or filled over 2 s later than live: the
  [level queue](../concepts/simulator-fill-model/level-venues.md) puts more
  of the book ahead of our order than Hyperliquid did. A full simulation on
  these settings traded 15-20% less than the live strategy over the
  same hours. Read simulated volume and fill edge as a floor, and do not
  raise the latency to make up the volume.
- **Replay the colo the strategy trades from.** Hyperliquid's feed reaches
  each colo with a different delay: trades reached the tok recorder about
  200 ms after their venue time, against 330 ms on the October and November
  test recordings in the
  [Venue Time](../concepts/execution-and-simulator-semantics.md#venue-time)
  table.
- **Measured on one instrument, one strategy, and one 9-hour run.** Check a
  new instrument or a strategy that cancels much more than it modifies
  against its own live run.

