# Developing a New Signal: PassiveOFIImpulse

[Writing A New Signal](../core-workflow/writing-a-new-signal.md) is the API
checklist for adding a Rust Signal. This walkthrough covers the harder part:
**how to actually research, design, iterate on, and validate a new Signal** so
it earns a place in a fitted valuation model.

We use [`PassiveOFIImpulse`](../signals/passive-ofi-impulse.md)
(passive, non-trade order flow imbalance) as a complete end-to-end case study —
including the dead ends and subtle bugs that only showed up once we tested on
real multi-venue recordings.

## Contents

- [1. Start With a Hypothesis (How Signal Ideas Actually Happen)](#1-start-with-a-hypothesis-how-signal-ideas-actually-happen)
- [2. Design Around the Packet Lifecycle](#2-design-around-the-packet-lifecycle)
- [3. Isolate Passive Flow Across Every Venue Archetype](#3-isolate-passive-flow-across-every-venue-archetype)
- [4. Build a Minimal v1 and Compose It in Python](#4-build-a-minimal-v1-and-compose-it-in-python)
- [5. The Research Loop on Real Data](#5-the-research-loop-on-real-data)
- [6. Pin Behavior With Unit Tests and a Sampling Fixture](#6-pin-behavior-with-unit-tests-and-a-sampling-fixture)
- [Checklist for Your Next Signal](#checklist-for-your-next-signal)

---

## 1. Start With a Hypothesis (How Signal Ideas Actually Happen)

If you are coming from software engineering rather than quant research, the
hardest part of signal research is not writing the Rust or Python — it is
knowing **where good signal ideas come from** and **how to tell whether an idea
is actually working**.

### What a Signal's Job Is

A valuation model predicts **where fair value will be a few seconds from now
relative to the current midpoint**: `fair_value(t) - Midpoint(t)`. If the model
predicts price is about to rise by 3 bps, the quoter shifts its quotes up so it
does not get picked off on its ask and can capture edge on its bid.

In fragmented crypto markets, prices do not move simultaneously everywhere.
Deep, high-throughput venues (like Binance and Bybit perpetuals) tend to
discover price first; slower CEXs and on-chain books follow milliseconds to
seconds later. Because of that, a simple baseline valuation using just two
existing families of Signals already explains a huge fraction of 1–5 second
returns:

1. **Leader midpoints (`lead_mids`):** if Binance's midpoint just jumped +4 bps
   relative to Coinbase's midpoint, Coinbase is very likely to follow.
2. **Own-book `Microprice` imbalance (`own_imb`):** `Microprice` weights the
   best bid and best ask by the opposite side's resting size — when bids are
   heavy and asks are thin, the next tick is more likely to be up than down.

That immediately defines the bar for any new Signal: **correlating with future
returns on its own is not enough.** Your Signal only earns a place in a
valuation model if it predicts the **residual** that `own_imb` and `lead_mids`
miss.

### The First-Principles Lens: Who Is Acting, and What Is the Baseline Blind To?

Good signals rarely come from randomly mutating formulas or throwing hundreds
of features at a black-box ML model. They come from asking three concrete
questions about **market participants and information flow**:

1. **Who has information, and what action do they take first?**
   Think about the sequence of events when the true value of an asset moves up
   by 2 bps:
   - *T = 0 ms:* Fast market makers on a leading exchange detect the move (from
     another venue, an index, or a correlated asset). Their resting asks are
     now mispriced — if they do not cancel immediately, an informed taker will
     snipe them for a guaranteed loss (*adverse selection*). So their very
     first action is to **smash cancel on the ask** and **join or step up on
     the bid**.
   - *T = 5–50 ms:* Aggressive takers sweep whatever stale ask liquidity is
     still left (`TradePacketAccumulatorImpulse`), and the leader's best ask
     finally ticks up (`lead_mids` moves).
   - *T = 50–1000 ms:* Slower venues and on-chain books reprice to catch up.

2. **What is our current baseline blind to?**
   Look at the existing Signals at *T = 0–50 ms*:
   - `lead_mids` only changes *after* an entire price level breaks.
   - `Microprice` sees the *static snapshot* of the book, not *how it got
     there* — a thin ask looks identical whether it has been thin for ten
     seconds, got eaten by a trade, or just had five market makers yank their
     quotes in unison.
   - `TradePacketAccumulatorImpulse` sees only *aggressive* fills, missing all
     non-trade book activity.

3. **Can we measure the missing action cleanly?**
   Nothing in the library measured **signed passive flow** — the stream of
   limit-order additions and cancellations near the touch, with aggressive
   trades stripped out. Across liquid order-book markets on centralized
   exchanges, those non-trade book updates happen far more frequently than
   trades and often precede midpoint moves. That is our hypothesis for
   `PassiveOFIImpulse`.

Notice how every later refinement in Section 5 (`add` vs. `cancel`, `queue` vs.
`reprice`, sub-second decay, top-`N` levels, square-root compression) came from
applying this exact same lens again — asking *what part of our new signal is
still noisy, what part is redundant with the baseline, and what participant
behavior explains the gap*.

### Two Traps to Avoid Before Writing Any Code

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

## 5. The Research Loop on Real Data

With v1 compiling in release mode (`ALGO_MM_CARGO_PROFILE=release`), we moved
to a research host with real multi-venue recordings, following
[Signal Research Best Practices](../core-workflow/signal-research-best-practices.md).

Before looking at the numbers, it helps to understand **how a signal researcher
actually evaluates an experiment** — because the instincts that work in
general ML often mislead you in short-horizon trading.

### 5.1 How to Run a Clean Experiment (and Read the Numbers)

**1. Start with linear regression (OLS / Ridge), not neural nets or GBDTs.**
In signal research, your goal is to *understand and engineer the feature*, not
hide a weak feature behind a nonlinear model. A simple linear model exposes
bugs immediately: wrong signs, extreme outliers, and collinearity with existing
features jump straight out of the coefficients and t-stats. (Production
valuations in `algo-trading` are linear combinations anyway, so if a feature
does not help linearly, it cannot ship without extra transformation.)

**2. Calibrate your sense of scale for short-horizon R².**
If you are used to ML benchmarks where 0.90+ accuracy is normal, a 1-second
crypto return table can look shocking at first:
- Most of a 1-second return is unpredictable future news and random order
  arrivals. On a leading venue, even a strong standalone signal often has only
  **0.5%–3% OOS R²** on its own.
- On top of a strong baseline (`own_imb + lead_mids`), an **incremental OOS
  ΔR² of +0.5% to +3.0%** across hundreds of thousands of rows is a *major*
  discovery; `+0.02%` is noise.
- **Negative OOS R²** means your model's predictions are *worse than predicting
  zero* — almost always a sign of either severe overfitting or unclipped
  outliers blowing up squared error.

**3. Inspect five diagnostics on every run — never just one R² number:**
- *Feature distribution* (`min`, `max`, `p99`, `p99.9`, `% zeros`): are a
  handful of extreme rows going to hijack squared-error loss?
- *Train vs. OOS gap:* if train R² is 8% and OOS R² is -2%, something is
  memorizing noise or blowing up on tails.
- *Coefficient signs and t-stats:* a t-stat is roughly the signal-to-noise
  ratio of a learned weight (`beta / std_err`). Does the sign agree with your
  economic story?
- *Incremental ΔR² over the real baseline:* how much does adding the Signal
  improve `own_imb + lead_mids`?
- *Stability across days and assets:* does the same idea work on both
  tight-spread majors and wider-spread alts?

With that toolkit in hand, here is how each step of the `PassiveOFIImpulse`
research loop actually unfolded.

### 5.2 Economic Unit Test: Verify the Contemporaneous Mechanism First

Before tuning forward horizons or decay half-lives, run a fast **economic unit
test**: does your Signal move *contemporaneously* with price? If passive OFI
does not even explain price changes over the *same* 10-second window, either
the Rust implementation has a bug or the mechanism is not real — there is no
point spending hours optimizing forward predictions.

Over 48 hours of MON recordings (`2026-12-05` and `2026-12-06`, `N = 17,218`
non-overlapping 10-second windows per venue), `PassiveOFIImpulse` easily passed
this sanity check across every CEX venue:

| Venue | Trade Flow R² | `PassiveOFI(band=15, notional)` | `PassiveOFI(band=15, normalized)` | `PassiveOFI(band=0, normalized)` | `Trade + b15_norm` |
| --- | ---: | ---: | ---: | ---: | ---: |
| `BINANCE.MONUSDTP` | 16.5% | **54.6%** | 44.9% | 44.1% | 51.0% |
| `BYBIT.MONUSDTP` | 11.8% | **52.7%** | 29.1% | 39.3% | 42.8% |
| `BYBIT.MONUSDT` | 6.8% | **42.3%** | 37.5% | 38.1% | 41.6% |
| `COINBASE.MONUSD` | 3.4% | 12.4% | **19.2%** | 12.0% | **23.6%** |
| `OKX.MONUSDT` | 2.8% | 41.8% | **51.6%** | 30.1% | **52.9%** |

This confirms the phenomenon is real and 2.5×–15× stronger than aggressive
trade flow alone — *not* yet that it predicts future prices.

### 5.3 Debugging Like a Researcher: Two Bugs Caught by Diagnostics

Next, we ran a forward-looking regression on 48 hours of aligned 1-second rows
(`n = 169,168`), strictly training on Day 1 (`83,376` rows) and evaluating out
of sample on Day 2 (`85,792` rows). Two immediate failures showed up, and both
were diagnosed directly from the 5-item checklist above:

**1. An inverted t-stat means "check your target," not "flip the sign."**
To fit a valuation offset `fair_value(t) - Midpoint(t)`, we use the future
markout mark `Microprice(t + h)` as a noisy, unbiased proxy for true fair
value. In our first pass, we accidentally regressed against
`Microprice(t + h) - Microprice(t)` instead. Both static microprice imbalance
and BBO OFI came back with massive **negative** t-stats (`t = -18` to `-46`).

Whenever a regression weight is strongly significant in the *opposite*
direction of your economic story, treat it like a bug — do not shrug and accept
a negative beta. Here, the target had a mechanical leak: a passive bid add
*immediately* pushes `Microprice(t)` up toward the ask, so if the midpoint does
not follow, `Microprice(t + h) - Microprice(t)` mechanically mean-reverts.
Switching the target to `Microprice(t + h) - Midpoint(t)` broke that coupling
and immediately restored sensible signs.

**2. A huge train-vs-OOS gap means "inspect the feature tails."**
Why normalize flow by resting book depth in the first place? Because a `$50k`
cancel means very different things when resting depth is `$20k` vs. `$5M`, and a
linear model needs a single stationary weight across changing liquidity
regimes.

In v1, `unit="normalized"` divided `ΔOFI_notional` by `prev_depth_notional`.
It looked reasonable in-sample, then produced terrible OOS squared error.
Checking the feature's `p99.9` and `max` immediately exposed why: whenever
resting depth momentarily thinned to a few dollars right before a large quote
arrived, `ΔOFI / prev_depth` spiked to `10,000+`. Because OLS minimizes
*squared* error, a single row that is `100×` larger than typical gets
`10,000×` the weight and hijacks the entire fit. (Conversely, when a narrow
band was momentarily empty and new liquidity stepped in, `prev_depth == 0`
forced it to emit `0.0`.)

**Fix:** normalize by `max(prev_depth_notional, new_depth_notional)`. Every
transition is strictly bounded in `[-1, 1]`, handles empty-to-filled bands
cleanly, and needs no ad-hoc clipping.

### 5.4 Thinking From Market Participants: Why `add` and `cancel` Are Different Events

Once the target and normalization were clean, we hit a subtler diagnostic:
`PassiveOFI(net)` had 40–55% contemporaneous R², yet its forward OOS R² was
much more modest.

**General rule:** when a composite signal moves strongly with contemporaneous
price but looks weak or unstable forward, ask whether you accidentally summed
two different participant behaviors with different forward dynamics.

Picture what actually happens on the order book during a 2-second window:
- **A passive cancel** is often a fast market maker realizing their resting ask
  is about to be sniped by an informed taker. They smash cancel *urgently* to
  avoid a guaranteed loss. Even before a trade prints, that defensive cancel is
  a high-conviction warning that price is moving up.
- **A passive add** is a mix of genuine buying interest, slow passive traders
  fishing for spread capture, and transient spoofing. If price does not follow,
  many passive adds simply cancel back out or get run over — so adds partially
  mean-revert.

Summing them into `component="net"` forces both actions to share a single
regression weight and lets opposite-sign effects partially cancel out.
Splitting `PassiveOFIImpulse` into `component="add"` and `component="cancel"`
let the regression weight defensive cancels separately from passive adds.

On the 48-hour Day 1 → Day 2 OOS split (`BINANCE.MONUSDTP`, `BYBIT.MONUSDTP`,
and `OKX.MONUSDT` as leaders with `1s` / `2s` / `5s` EMAs):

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

Focus on the last three columns: on top of `own_imb + lead_mids`, leader
`PassiveOFIImpulse` delivered **2.7×–7×** the incremental OOS R² lift of leader
aggressive trades, and splitting `add` vs `cancel` jumped standalone Day 2 OOS
R² on `BYBIT.MONUSDTP` from `1.92%` to `8.99%` (1s).

### 5.5 Running an Honest Iteration Loop Without Fooling Yourself

Once you have a working v1 signal, the biggest danger in quant research is
**silent overfitting through iteration**: every time you look at a test set,
tweak a formula, and re-test on the same data, *you* become the optimizer
fitting to that test day's noise or that single asset's tick size.

To prevent that, we built a **4-asset benchmark** spanning tight-spread majors
and wider-spread alts (**ETH**, **SOL**, **HYPE**, and **MON** — 12 venue
targets, >1M 1-second rows across 6 days):

- **Expanding chronological CV folds (`Nov 15–18`):** Never use random k-fold
  on time series — adjacent timestamps are autocorrelated, so random splits
  leak future information into training.
- **60-second purge gap** between train and validation: prevents rolling EMAs
  and forward targets from bleeding across the fold boundary.
- **Inner CV for Ridge `alpha`:** regularizes correlated features without
  peeking at the validation fold.
- **Locked holdout (`Nov 21–22`):** untouched during all iterations and opened
  only once at the very end to verify that the final design truly generalizes.

With that guardrail in place, we applied the first-principles lens from
Section 1 three more times — each time starting from a specific weakness in the
signal, not a random parameter sweep:

1. **Statistical insight: squared error hates heavy tails → `power = 0.5`.**
   *Why we tried it:* Inspecting the feature distribution showed that even
   bounded notional updates have heavy right tails. In MSE regression, a single
   whale update `100×` larger than normal exerts `10,000×` the squared pull —
   and economically, market impact is concave (a `10×` larger order does not
   carry `10×` more directional information; empirical impact scales roughly
   as `sqrt(size)`). Applying `sign(x) * sqrt(|x|)` to each level adds **zero
   extra model parameters**.
   *Verdict:* Beat linear (`power = 1.0`) across every target on ETH and MON.

2. **Microstructure insight: market makers quote by book rank, not a fixed bps ruler → `levels = 3` with weight `1 / (1 + rank)`.**
   *Why we tried it:* Comparing ETH against MON exposed a scaling flaw in
   `band_bps = 15`. On a tight-spread major like ETH (1 bps spread), 15 bps
   reaches 50+ levels deep into noisy resting liquidity; on a wider-spread
   altcoin, 15 bps might cover only 1–2 levels. Market makers place and pull
   quotes relative to the *touch* (level 0, 1, 2), not an arbitrary basis-point
   ruler. Switching to top-`N` **book rank** (`levels = 3`) with parameter-free
   harmonic weights `1 / (1 + rank)` made the Signal naturally invariant to
   tick size and spread, and runs in `O(N)` per update.
   *Verdict:* Beat fixed `band_bps` across both tight-spread majors (ETH, SOL)
   and wider-spread assets (HYPE, MON).

3. **Baseline-blind-spot + timescale insight: `reprice` duplicates `lead_mids`, and queue warnings decay in milliseconds → 4-way `queue` vs `reprice` + `100ms`/`500ms` EMAs.**
   *Why we tried it:* Go back to the question in Section 1: *what is the
   baseline (`own_imb + lead_mids`) already seeing?* When a resting level at
   the touch is completely wiped out or a new inside price is quoted
   (`reprice`), the leader midpoint *just moved* — so `reprice` flow is partly
   redundant with `lead_mids`. What the baseline is completely blind to is
   `queue_cancel` and `queue_add` happening *at an existing price level before
   the BBO breaks*. Separating those four components (`queue_add`,
   `queue_cancel`, `reprice_add`, `reprice_cancel`) isolates the pre-tick
   signal cleanly.

   At the same time, look at the latency timeline from Section 1: the warning
   window between a fast market maker pulling their queue and the rest of the
   market repricing is **hundreds of milliseconds**, not 5 seconds. A 5-second
   EMA smears a 200ms warning across 25× too much stale history. Adding
   `100ms` and `500ms` EMAs (pure Python composition via `TimeClock` +
   `Accumulator` + `EMA`) matched the decay timescale to the actual lifetime of
   the information.

   *Verdict on the locked holdout:* Lifted 1s incremental ΔR² on **12/12
   targets** over BBO `add`/`cancel` (e.g., `ETH binp` `+0.24% → +0.82%`,
   `SOL binp` `+1.20% → +2.97%`, `HYPE binp` `+1.16% → +2.02%`, `HYPE cb`
   `+1.26% → +3.18%`, `MON cb` `+6.59% → +8.03%`).

**Just as important — what cross-asset CV saved us from shipping:**

- *Per-side depth normalization* (normalizing bid flow by bid depth and ask
  flow by ask depth): sounded cleaner and actually helped MON, but degraded ETH
  by >2× because 1-lot flickers on the momentarily thin side of a deep book
  blew up. Without multi-asset CV, we would have shipped a regression for
  majors.
- *Rolling 10s EWMA depth denominator* (trying to smooth instantaneous depth
  noise): dead heat against `max(prev_depth, new_depth)` — not worth the extra
  state and hyperparameter.
- *Tunable geometric rank decay* (`r^rank`): no better than parameter-free
  harmonic weights `1 / (1 + rank)` — always prefer the simpler formula with
  one fewer knob to overfit.

### 5.6 Transferable Principles for Your Next Signal

If you remember nothing about order-flow imbalance tomorrow, keep these five
habits for your next Signal:

1. **Design against the baseline's blind spots.** Write down what `own_imb` and
   `lead_mids` already see, then look for participant actions that happen
   *before* or *orthogonally to* those signals.
2. **Verify the contemporaneous mechanism before chasing forward R².** It is
   the fastest way to catch bugs or dead hypotheses.
3. **Treat surprising signs and train-vs-OOS gaps like bug reports.** Inverted
   t-stats usually mean target leakage or mechanical coupling; OOS blowups
   usually mean unclipped feature tails.
4. **Match the feature's geometry and timescale to the market.** Use
   scale-invariant definitions (like book rank and bounded normalization),
   concave transforms for heavy tails, and decay half-lives that match how fast
   the information actually goes stale.
5. **Kill ideas ruthlessly with multi-asset chronological CV.** If an upgrade
   adds a tunable knob without clearly beating a simpler alternative across
   multiple spread/tick regimes, leave it out.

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
- [ ] Document parameters under [Signal Library](../signals/README.md),
      add Rust unit tests and a ≥200-row signal sampling fixture test, and run
      both full test suites.
