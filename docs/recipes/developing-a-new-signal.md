# Developing a New Signal: PassiveOFIImpulse

[Writing A New Signal](../core-workflow/writing-a-new-signal.md) is the API
checklist for adding a Rust Signal. This walkthrough covers the harder part:
**how to actually research, design, iterate on, and validate a new Signal** so
it earns a place in a fitted valuation model.

We use [`PassiveOFIImpulse`](../reference/signal-types.md#passiveofiimpulse)
(passive, non-trade order flow imbalance) as a complete end-to-end case study —
including the dead ends and subtle bugs that only showed up once we tested on
real multi-venue recordings.

## Contents

- [1. Start With an Empirical Question](#1-start-with-an-empirical-question)
- [2. Design Around the Packet Lifecycle](#2-design-around-the-packet-lifecycle)
- [3. Isolate Passive Flow Across Every Venue Archetype](#3-isolate-passive-flow-across-every-venue-archetype)
- [4. Build a Minimal v1 and Compose It in Python](#4-build-a-minimal-v1-and-compose-it-in-python)
- [5. Iterate on Real Data, Not Synthetic Fixtures](#5-iterate-on-real-data-not-synthetic-fixtures)
- [6. Pin Behavior With Unit Tests and a Sampling Fixture](#6-pin-behavior-with-unit-tests-and-a-sampling-fixture)
- [Checklist for Your Next Signal](#checklist-for-your-next-signal)

---

## 1. Start With an Empirical Question

Before writing Rust, be specific about the market microstructure pattern you
want to measure and why existing Signals do not already capture it.

Across liquid order-book markets on centralized exchanges, non-trade passive
order-book changes near the touch often explain far more short-horizon price
variance than aggressive trade flow alone. Static book Signals (`Microprice`,
`PriceForNotional`) capture the *level* of imbalance at an instant, and
`TradePacketAccumulatorImpulse` captures *aggressive* flow, but nothing in the
library measured the **signed passive flow** of limit-order additions,
cancellations, and BBO repricing.

Two traps to avoid right at the start:

1. **Contemporaneous R² is not predictive R².** Explaining 50% of the return
   over the *same* 10-second window as the flow only proves the flow moves
   prices concurrently. A trading model needs **forward, out-of-sample**
   predictive power over the next 1–10 seconds.
2. **Never tune a Signal on checked-in test fixtures.** The CEX and perp DEX
   segments under `tests/fixtures/market_data/` are synthetic test data built
   for deterministic CI. They are great for verifying signs and invariants,
   but real microstructure (adverse selection, spoofing, thin-book spikes,
   cross-venue lead-lag) only appears on real recordings on a research host.

---

## 2. Design Around the Packet Lifecycle

A common temptation is to build a monolithic Rust Signal that computes raw
order flow, buckets it, applies an EMA, and outputs a smoothed feature. Resist
that urge.

In `algo-trading`, **packet-level impulses compose with everything**:
- `Accumulator` sums impulses over a time bucket or window.
- `EMA` and `WeightedEMA` smooth those buckets at arbitrary horizons without
  changing Rust code.
- `Expression` and `LinearCombination` combine features into a valuation.
- `EOPSignalSampler` samples packets where the impulse exceeds a threshold.

So the right Rust primitive is a **packet-level impulse**
(`PassiveOFIImpulse`), matching the shape of `TradePacketAccumulatorImpulse`:

```mermaid
flowchart LR
    MU["Book & trade updates in packet"] --> Imp["PassiveOFIImpulse\n(accumulates packet_ofi)"]
    Imp --> EOP["Before-EOP consumers\n(Accumulator, EOPSignalSampler)"]
    EOP --> AP["on_after_packet\n(resets impulse to 0.0)"]
```

### Core Math: Two Spatial Modes

Because spreads and tick granularity differ across venues (tight 1–2 bps on
Binance Perp vs. wider multi-tick books on on-chain order books), we support
both standard definitions via `band_bps`:

- **Canonical BBO mode (`band_bps = 0`, Cont–Kukanov–Stoikov 2014):** tracks
  best bid/ask price and quantity transitions `(P_b, q_b, P_a, q_a)`:
  - Bid steps up: `+q_new_b` (add). Bid steps down: `-q_prev_b` (cancel).
    Unchanged: `q_new_b - q_prev_b`.
  - Ask steps down (undercut): `-q_new_a` (add). Ask steps up: `+q_prev_a`
    (cancel). Unchanged: `-(q_new_a - q_prev_a)`.
- **Near-touch band mode (`band_bps > 0`, e.g. `15`):** diffs all bid and ask
  levels within `±band_bps` of the **pre-update midpoint** `mid_prev`:
  `ΔOFI = Σ_bid (q_new - q_prev) * w(p) - Σ_ask (q_new - q_prev) * w(p)`.

Notice two implementation details that prevent subtle bugs:

- **Use the pre-update midpoint as a fixed band for both sides of the diff.**
  If you recompute the band from the post-update midpoint, a small price move
  causes resting levels at the far edge of the band to pop in and out,
  creating fake OFI impulses. Retaining reference levels slightly wider than
  `band_bps` (e.g. `max(2 * band_bps, band_bps + 50)` bps) guarantees you
  always know `q_prev(p)` for every price inside the current band.
- **Keep the hot path allocation-free.** Both `Feed::buy_book().levels()` and
  `Feed::sell_book().levels()` are already sorted from the touch outward.
  Storing `prev_bids` and `prev_asks` in reusable `Vec<(f64, f64)>` buffers
  lets you compute the band diff with a single O(K) two-pointer merge walk
  (zero `HashMap` allocations).

---

## 3. Isolate Passive Flow Across Every Venue Archetype

If you naively diff the order book, every aggressive buy trade that consumes
resting ask depth shows up as positive book OFI — double-counting
`TradePacketAccumulatorImpulse`.

Worse, venues deliver trades and book updates in different orders (see
[Handling Leading Trades](../analysis/leading-trades.md)):

1. **Leading-trade venues (`BINANCE`, `BYBIT`, `OKX`, `LIGHTER`, `KRAKEN`):**
   `MarketDataEngine` calls `Feed::apply_trade_impact` *before*
   `on_trade_update`, then fires a synthetic book callback
   (`is_synthetic = true`), and 5–80 ms later the venue sends the real book
   update showing the same reduced depth.
2. **Order-by-order venues (`KURU2`, `PERPL`, `CRYSTAL`):** a
   `TradeOrderUpdate` runs `on_book_update` (removing the filled order) and
   `on_trade_update` in the *same packet*.
3. **Non-leading-trade aggregate venues (`COINBASE`):** `apply_trade_impact`
   is off; book updates and trade prints arrive independently.

If you blindly subtracted `trade_ofi` on `on_trade_update` *and* ignored
synthetic book callbacks, you would **double-subtract** trades on
leading-trade venues.

The clean solution is an exact algebraic identity inside `on_trade_update`:

1. Measure `synthetic_delta = compute_delta(prev_book, event.feed)` — on
   leading-trade venues this equals the exact depth `apply_trade_impact` just
   removed; on all other venues it is `0`.
2. Sync `prev_book` to `event.feed` (absorbing the synthetic removal so the
   venue's later book delta emits `0`).
3. Subtract only the unmatched remainder `trade_ofi - synthetic_delta.cancel`
   from `packet_ofi`.

Across every venue archetype:

```text
(raw_book_ofi - synthetic_cancel) - (trade_ofi - synthetic_cancel)
  == raw_book_ofi - trade_ofi
```

- On leading-trade venues, `synthetic_cancel` cancels `trade_ofi` immediately
  at the trade timestamp, and the later venue book delta sees `new_qty ==
  prev_qty` (zero lag, zero double-subtraction).
- On order-by-order venues, `on_book_update` adds `+trade_ofi` and
  `on_trade_update` subtracts `trade_ofi` in the same packet, leaving `0.0` at
  end of packet.
- On `BookSnapshot` (`is_snapshot = true`) or post-invalidation recovery,
  reset `prev_book` without emitting an impulse.

---

## 4. Build a Minimal v1 and Compose It in Python

To wire a new Signal into the framework (see
[Writing A New Signal](../core-workflow/writing-a-new-signal.md)):

1. Implement `Signal` in `crates/signals/src/signals/passive_ofi_impulse.rs`
   and export `build_passive_ofi_impulse_signal` in `signals/mod.rs`.
2. Register `"PassiveOFIImpulse"` in both `SignalRegistry::with_builtins()`
   (`crates/signals/src/lib.rs`) and `ValidationRegistry::default()`
   (`crates/config/src/validation.rs`).
3. Add the frozen dataclass wrapper in `src/algo_trading/signals/book.py` and
   export it from `src/algo_trading/signals/__init__.py` (`serde.py`
   auto-discovers `Signal` subclasses).

To turn a packet-level impulse into a multi-horizon time-decayed feature in
Python, compose `Accumulator` + `TimeClock` + `EMA`:

```python
import math
from algo_trading.signals import (
    Accumulator,
    Constant,
    EMA,
    PassiveOFIImpulse,
    TimeClock,
)

def passive_ofi_ema(
    instrument: str,
    horizon_s: float,
    dt_s: float = 0.25,
    band_bps: int | float = 15,
    unit: str = "normalized",
    component: str = "net",
) -> EMA:
    clock = TimeClock(dt_s)
    impulse = PassiveOFIImpulse(
        instrument, band_bps=band_bps, unit=unit, component=component
    )
    bucket = Accumulator(
        input_signal=impulse,
        snap_signal=Constant(1.0),
        reset_signal=clock,
    )
    alpha = 1.0 - math.exp(-dt_s / horizon_s)
    length = max(2.0, round(2.0 / alpha - 1.0, 2))
    return EMA(input=bucket, clock=clock, length=Constant(length))
```

Why this composition works cleanly with the packet lifecycle: on each
`TimeClock` tick, `on_time_clock` fires first and propagates to `EMA`, which
samples `bucket` *while it still holds the completed interval's sum*; then
`on_before_end_of_packet` runs on `Accumulator` and resets `bucket` to `0.0`
for the next interval.

---

## 5. Iterate on Real Data, Not Synthetic Fixtures

With v1 compiling in release mode (`ALGO_MM_CARGO_PROFILE=release`), we ran
the research loop on 48 hours of real multi-venue MON recordings
(`2026-12-05` and `2026-12-06`, `n = 169,168` aligned 1-second rows) on a
research host, following
[Signal Research Best Practices](../core-workflow/signal-research-best-practices.md):
strictly training on Day 1 (`2026-12-05`, `83,376` rows) and evaluating out
of sample on Day 2 (`2026-12-06`, `85,792` rows).

Four concrete lessons emerged directly from inspecting the regression outputs
and diagnostics:

### Lesson 1: Naive depth normalization explodes out-of-sample

In v1, `unit="normalized"` divided `ΔOFI_notional` by `prev_depth_notional`.
Whenever resting depth momentarily thinned to a few dollars right before a
large quote arrived, `ΔOFI / prev_depth` spiked to `10,000+` and destroyed OOS
OLS MSE. Conversely, when a narrow band was momentarily empty
(`prev_depth == 0`) and new liquidity stepped in, it emitted `0.0`.

**Fix:** normalize by `max(prev_depth_notional, new_depth_notional)`. Every
book transition is now strictly bounded in `[-1, 1]`, handles empty-to-filled
bands cleanly, and needs no ad-hoc clipping.

### Lesson 2: Verify the contemporaneous phenomenon first

Over 48 hours (`2026-12-05` and `2026-12-06`, `N = 17,218` non-overlapping
10-second windows per venue), `PassiveOFIImpulse` reproduced and exceeded the
motivating contemporaneous R² across every CEX venue:

| Venue | Trade Flow R² | `PassiveOFI(band=15, notional)` | `PassiveOFI(band=15, normalized)` | `PassiveOFI(band=0, normalized)` | `Trade + b15_norm` |
| --- | ---: | ---: | ---: | ---: | ---: |
| `BINANCE.MONUSDTP` | 16.5% | **54.6%** | 44.9% | 44.1% | 51.0% |
| `BYBIT.MONUSDTP` | 11.8% | **52.7%** | 29.1% | 39.3% | 42.8% |
| `BYBIT.MONUSDT` | 6.8% | **42.3%** | 37.5% | 38.1% | 41.6% |
| `COINBASE.MONUSD` | 3.4% | 12.4% | **19.2%** | 12.0% | **23.6%** |
| `OKX.MONUSDT` | 2.8% | 41.8% | **51.6%** | 30.1% | **52.9%** |

### Lesson 3: Choose the right regression target

In our first forward-looking pass, we regressed against
`Microprice(t + h) - Microprice(t)`. Both static microprice imbalance and BBO
OFI showed massive negative t-stats (`t = -18` to `-46`): a passive bid add
immediately pushes `Microprice(t)` up toward the ask, so if the midpoint does
not follow, `Microprice(t + h) - Microprice(t)` mechanically mean-reverts.

Switching the target to `Microprice(t + h) - Midpoint(t)` (the forward
markout mark relative to current midpoint — what a fair-value offset actually
predicts) cleanly separated real price discovery from mechanical BBO bounce.

### Lesson 4: Passive adds and passive cancels carry different information

Splitting `PassiveOFIImpulse` into `component="add"` (passive joins and
undercuts) and `component="cancel"` (passive pulls, excluding trades) revealed
a strong microstructure asymmetry on real data: passive cancels (market makers
fleeing adverse selection) carry a consistent positive forward beta, whereas
passive adds partially mean-revert. Summing them into `component="net"` lets
opposite-sign effects cancel out.

On the full 48-hour aligned dataset (`n = 169,168`, Day 1 train `83,376` →
Day 2 OOS `85,792`), using `BINANCE.MONUSDTP`, `BYBIT.MONUSDTP`, and
`OKX.MONUSDT` as leaders (`1s` / `2s` / `5s` EMAs):

| Target (Horizon) | `lead_trades` ONLY (OOS) | `lead_bbo_ofi` ONLY (OOS) | `lead_add+can` ONLY (OOS) | `own_imb + lead_mids` (OOS) | `+ lead_trades` (OOS) | `+ lead_ofi` best (OOS) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `COINBASE.MONUSD` (1s) | 0.85% | 1.64% | **1.76%** (`b15`: **1.98%**) | 2.50% | 3.91% (+1.41%) | **6.38% (+3.88%)** (`add+can`) |
| `COINBASE.MONUSD` (2s) | 0.76% | 1.50% | **1.54%** (`b15`: **1.75%**) | -0.78% | 0.40% (+1.18%) | **2.99% (+3.77%)** (`add+can`) |
| `BYBIT.MONUSDTP` (1s) | 0.08% | 1.92% | **8.99%** | 61.88% | 61.89% (+0.01%) | **63.31% (+1.43%)** (`bbo`) |
| `BYBIT.MONUSDTP` (2s) | 0.09% | 1.86% | **7.04%** | 48.92% | 48.95% (+0.03%) | **50.34% (+1.42%)** (`bbo`) |
| `BYBIT.MONUSDTP` (5s) | 0.04% | 1.54% | **4.29%** | 30.45% | 30.47% (+0.02%) | **31.80% (+1.35%)** (`bbo`) |
| `BINANCE.MONUSDTP` (1s) | 0.24% | **0.79%** | 0.60% | 63.99% | 64.24% (+0.25%) | **65.10% (+1.11%)** (`bbo`) |
| `BINANCE.MONUSDTP` (2s) | 0.20% | **0.75%** | 0.34% | 45.75% | 46.02% (+0.27%) | **47.08% (+1.33%)** (`bbo`) |
| `BINANCE.MONUSDTP` (5s) | 0.13% | **0.61%** | 0.03% | 23.08% | 23.26% (+0.18%) | **24.35% (+1.27%)** (`bbo`) |
| `KURU2.MONUSDC` (1s) | 0.31% | 0.45% | 0.20% (`b15`: **0.57%**) | 14.22% | 14.28% (+0.06%) | **14.42% (+0.20%)** (`b15`) |
| `KURU2.MONUSDC` (2s) | 0.25% | 0.46% | 0.30% (`b15`: **0.57%**) | 4.75% | 4.73% (-0.02%) | **4.82% (+0.07%)** (`b15`) |

Across Day 1 → Day 2 out-of-sample evaluation, leader `PassiveOFIImpulse`
delivered **2.7x–7x** the incremental OOS R² lift of leader aggressive trades
on `COINBASE.MONUSD`, `BYBIT.MONUSDTP`, `BINANCE.MONUSDTP`, and
`KURU2.MONUSDC`, and splitting `add` vs `cancel` boosted standalone Day 2 OOS
R² on `BYBIT.MONUSDTP` from `1.92%` to `8.99%` (1s) and `1.86%` to `7.04%`
(2s).

### Lesson 5: Iterate across multiple instruments with walk-forward CV and a locked holdout

A change that looks strong on one asset can easily overfit to that asset's
spread or tick regime. To test further behavioral improvements rigorously, we
ran a multi-iteration loop across **four distinct assets** (**ETH**, **SOL**,
**HYPE**, and **MON** — 12 venue targets total, >1M 1-second rows across 6 days)
using 3 expanding chronological CV folds (`Nov 15–18`, 60s purge gap, inner CV
for Ridge `alpha`) and **locked, untouched holdout days (`Nov 21–22`)** only
evaluated once at the end.

Three clean, general upgrades won across all four assets on both CV and the
locked holdout:

1. **Concave packet compression (`power = 0.5`, `sign(x) * sqrt(|x|)`):**
   beat linear (`power = 1.0`) on all targets across ETH and MON at **zero
   extra model parameters**, matching the empirical square-root law of order-book
   impact.
2. **Rank-weighted top-`N` levels (`levels = 3`, harmonic weights
   `1 / (1 + rank)`):** completely invariant to tick size and spread across
   tight-spread majors (ETH, SOL) and wider-spread assets (HYPE, MON), running
   in `O(N)` per update.
3. **4-way `queue` vs `reprice` decomposition (`queue_add`, `queue_cancel`,
   `reprice_add`, `reprice_cancel`):** separating same-price queue churn from
   new-level creations and full-level wipes (which are partially collinear with
   leader midpoints) — paired with sub-second decay (`100ms + 500ms` via
   `TimeClock` + `Accumulator` + `EMA`) — lifted 1s locked-holdout ΔR² on
   **12/12 targets** over BBO `add`/`cancel` (for example, `ETH binp`
   `+0.24% → +0.82%`, `SOL binp` `+1.20% → +2.97%`, `HYPE binp`
   `+1.16% → +2.02%`, `HYPE cb` `+1.26% → +3.18%`, `MON cb` `+6.59% → +8.03%`).

Just as importantly, cross-instrument CV **rejected** three ideas that did not
generalize: per-side depth normalization (helped MON, >2× worse on ETH due to
1-lot flickers on the thin side of a deep book), rolling 10s EWMA depth
normalization (dead heat against instantaneous `max(prev_depth, new_depth)`),
and geometric rank decay (no better than parameter-free harmonic `1 / (1 + rank)`).

---

## 6. Pin Behavior With Unit Tests and a Sampling Fixture

Once the formulation is proven on real data, lock down its behavior so future
changes cannot silently break it:

1. **Rust unit tests** (`crates/signals/src/signals/passive_ofi_impulse.rs`):
   - Band-mode and BBO-mode signs for bid add/cancel, ask add/cancel, and BBO
     price step-ups/step-downs.
   - Trade exclusion on both leading-trade (`apply_trade_impact` + synthetic
     callback + delayed venue delta) and non-leading / order-by-order paths.
   - Snapshot reseeds, feed invalidation, and recovery emit `0.0` (no spikes).
   - `unit`, `component`, `decay_bps`, and invalid parameter rejection.
2. **200+ row signal sampling test**
   (`tests/test_passive_ofi_signal_sampling.py`):
   - Uses `EOPSignalSampler` over an `Expression` (`abs(s0) >= 250`) to sample
     meaningful non-zero packets (319 rows).
   - Includes the required market context columns: `BookField` BBO
     (`best_bid_price_0`, `best_bid_quantity_0`, `best_ask_quantity_0`,
     `best_ask_price_0`), `TradeAttrImpulse(signed_quantity)`, and
     `TradeAttrImpulse(price)`.
   - Hand-verify sample rows against BBO deltas (for example, a BBO bid drop
     of `-38,541` at `0.02119` produces `-816.68379` in both band and BBO
     notional columns, `0` in `add`, and `-816.68379` in `cancel`).
3. **Full test suites before opening a PR:**
   ```sh
   cargo test --workspace
   PYTHONPATH=src python3 -m unittest discover -s tests
   ```

---

## Checklist for Your Next Signal

- [ ] State the microstructure hypothesis and verify you cannot express it
      cleanly by composing existing library Signals.
- [ ] Keep the Rust Signal minimal (often a packet-level impulse) and let
      `Accumulator`, `EMA`, `Expression`, and `LinearCombination` handle
      smoothing and model structure.
- [ ] Handle all venue archetypes (leading-trade synthetic callbacks,
      order-by-order updates, `BookSnapshot` reseeds, feed invalidation).
- [ ] Evaluate **forward out-of-sample** R² on **real recordings** (not
      synthetic fixtures), inspect signs/t-stats/outliers, and iterate on
      normalization or component splits.
- [ ] Document parameters in [Signal Types](../reference/signal-types.md),
      add Rust unit tests and a ≥200-row signal sampling fixture test, and run
      both full test suites.
