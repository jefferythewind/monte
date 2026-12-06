# Signal Types

Every Signal type in the `signals` crate, with its parameters, valid values,
and behavior. Every signal config has an `id` and a `type`; the parameters
below are the additional fields each type uses. How Signals work (validity,
impulses, callbacks) is in [Signals](../concepts/signals.md); how to choose
and compose them is in [Signal Library](../core-workflow/signal-library.md).

Python signal wrappers live in `src/algo_trading/signals`. They compute
deterministic signal ids as:

```text
{SignalType}:{first_16_hex_chars_of_sha256(sorted_json_params)}
```

Nested signal parameters are represented by the nested signal id when computing
the hash and when serializing the Rust config.

## Contents

- [Signal Families](#signal-families)
- [Price-Centered Signals](#price-centered-signals)
  - [Depth limits](#depth-limits)
- [Attribute Signals](#attribute-signals)
- [Counter Signals](#counter-signals)
- [Building Blocks](#building-blocks)
- [Expression Syntax](#expression-syntax)
- [Feed Subscriptions And Dependencies](#feed-subscriptions-and-dependencies)
- [Impulse Signals](#impulse-signals)

## Signal Families

Price and depth Signals:

- [`Midpoint`](#midpoint): best bid/ask midpoint.
- [`Microprice`](#microprice): best-level quantity-weighted midpoint,
  optionally without this strategy's own resting orders.
- [`PriceForSize`](#priceforsize): average fill price for a target base
  quantity.
- [`PriceForNotional`](#pricefornotional): average fill price for a target
  quote notional.
- [`PriceForRestingQuantity`](#priceforrestingquantity): depth price based on
  opposite-side resting quantity.
- [`BookField`](#bookfield): price or quantity at a zero-indexed aggregate book
  level, or the ends of the curve range a level drawn from an AMM pool covers.

Trade and metadata Signals:

- [`TradeAttrImpulse`](#tradeattrimpulse): trade `side`, `price`, `quantity`,
  or `signed_quantity`.
- [`TradePacketAccumulatorImpulse`](#tradepacketaccumulatorimpulse):
  packet-local trade `count`, `quantity`, `signed_quantity`, `average_price`,
  `notional`, `buy_notional`, `sell_notional`, `min_price`, or `max_price`.
- [`BlockchainAttr`](#blockchainattr): chain metadata such as block number,
  transaction index, log index, and transaction hash.
- [`MarketDataCounter`](#marketdatacounter): cumulative packet or update count.

Composition Signals:

- [`Invalid`](#invalid): always-invalid value.
- [`Constant`](#constant): fixed numeric value.
- [`PreviousPacket`](#previouspacket): the prior packet's pre-cleanup value.
- [`TimeClock`](#timeclock): pulse on an absolute time grid.
- [`Now`](#now): timestamp of the packet or clock event being applied.
- [`WeightedEMA`](#weightedema): weighted average on a signal clock.
- [`VolumeClockedEMA`](#volumeclockedema): average with volume-based decay.
- [`BollingerBand`](#bollingerband): exponentially weighted Bollinger bands on
  a signal clock.
- [`Accumulator`](#accumulator): rolling sum that snapshots an input at the
  pre-reset end-of-packet boundary when a snap signal is nonzero.
- [`Aggregate`](#aggregate): sum, change, min, max, mean, first, last, or count
  of an input's samples over a run, from an optional start time. With
  `EndSampler`, one row holds a window's statistics.
- [`Hold`](#hold): stores the latest input value observed when an update signal
  is nonzero, for example last trade price from trade price and quantity
  impulses.
- [`Expression`](#expression): arithmetic expression over inputs. Supports
  numeric literals, `s0`, `s1`, ... variables, arithmetic and comparison
  operators, scalar functions such as `min`, `max`, `abs`, `clamp`, `ln`,
  `sqrt`, `pow`, and lazy `if(condition, true_value, false_value)` branching.
- [`LinearCombination`](#linearcombination): weighted sum.
- [`Cond`](#cond): branch by condition.
- [`EMA`](#ema): exponentially weighted moving average updated by a clock
  signal.

## Price-Centered Signals

### Midpoint

- **Parameters:** `instrument`
- **Behavior:** Subscribes to book updates for `instrument` and emits
  `(best_bid_price + best_ask_price) / 2`. Invalid if either side is missing or
  the book is crossed.

### Microprice

- **Parameters:**
  - `instrument`
  - `exclude_own_orders`: defaults to `false`
- **Behavior:** Subscribes to book updates for `instrument` and emits
  `(best_bid * best_ask_quantity + best_ask * best_bid_quantity) / (best_bid_quantity + best_ask_quantity)`:
  the midpoint moved toward the side with less resting quantity.
  - With `exclude_own_orders`, this strategy's own resting quantity is taken
    off each level first and a level left empty is skipped; only this
    strategy's orders are excluded, not other strategies' on the same account.
    A live strategy hands the graph its orders the venue's book shows (accepted
    good-til-cancelled orders, including those with a cancel or modify
    unanswered) before each market data packet and clock tick; when a packet
    updates `instrument`'s book, dirty own orders are staged without notifying
    first so `Microprice` recomputes once against the updated book (matching
    simulation). Signal sampling and simulation replay recorded books, which
    never show the strategy's orders, so there both settings give the same
    value.
  - Invalid if either side is missing (with `exclude_own_orders`, also when the
    top 16 levels of a side are all ours), a best quantity is not positive, or
    the book is crossed; a locked book gives the shared price.

### PriceForSize

- **Parameters:**
  - `instrument`
  - `target_qty`: must be positive
  - `metric`: `bid`, `ask`, or `mean` (default `mean`)
  - `invalid_if_out_of_size`: defaults to `true`
  - `max_depth_bps` (optional): see [Depth limits](#depth-limits)
- **Behavior:** Subscribes to book updates for `instrument`.
  - `bid` walks aggregate bid depth and emits the average fill price to sell
    `target_qty`.
  - `ask` walks aggregate ask depth and emits the average fill price to buy
    `target_qty`.
  - `mean` emits the average of those two VWAP prices.
  - Invalid when the required side lacks enough displayed quantity and
    `invalid_if_out_of_size=true`. Otherwise, the outermost available level on
    each non-empty side is treated as having all remaining size.

### PriceForNotional

- **Parameters:**
  - `instrument`
  - `target_notional`: must be positive
  - `metric`: `bid`, `ask`, or `mean` (default `mean`)
  - `invalid_if_out_of_size`: defaults to `true`
  - `max_depth_bps` (optional): see [Depth limits](#depth-limits)
- **Behavior:** Subscribes to book updates for `instrument`.
  - `bid` walks aggregate bid depth by cumulative `price * quantity` (along the
    curve, for a level with a curve range) and emits the average fill price for
    a sale receiving `target_notional`.
  - `ask` walks aggregate ask depth and emits the average fill price for a
    purchase spending `target_notional`.
  - `mean` emits the average of those two VWAP prices.
  - Invalid when the required side lacks enough displayed notional and
    `invalid_if_out_of_size=true`. Otherwise, the outermost available level on
    each non-empty side is treated as having all remaining notional.

### PriceForRestingQuantity

- **Parameters:**
  - `instrument`
  - `max_depth_bps`: required, must be non-negative
  - `metric`: `bid`, `ask`, or `mean` (default `mean`)
  - `levels`: must be positive (default `1`)
  - `max_size` (optional): when present, must be positive
- **Behavior:** Subscribes to book updates for `instrument`.
  - `ask` sums quantity resting on the inside `levels` bids, optionally caps
    that quantity at `max_size`, then walks ask depth and emits the average
    fill price to buy that quantity.
  - `bid` does the symmetric calculation from inside asks into bid depth.
  - `mean` emits the average of those two prices.
  - The depth cap is measured from the quantity-weighted average price of the
    inside `levels` on the resting side. If the opposite-side walk reaches a
    price beyond `max_depth_bps`, or runs out of displayed levels, remaining
    quantity is filled at the capped price.
  - Invalid when the resting side has fewer than `levels` levels.

### Depth limits

A level drawn from an AMM pool (UNIV3, UNIV4) carries the curve range it
covers, and every signal that walks depth (`PriceForSize`,
`PriceForNotional`, `PriceForRestingQuantity`) prices such a level along its
curve: exactly what the pool would charge for that much of it, rather than
all of it at the level's far-edge price.

`PriceForSize` and `PriceForNotional` also accept `max_depth_bps`.
The default is no depth limit.
A supplied limit must be finite and non-negative.
The limit is measured from the best price on the side being consumed.

With `invalid_if_out_of_size=true`, insufficient depth makes the signal invalid.
With `false`, an excluded level causes remaining size to use the limit price.
If the book ends before the limit excludes a level, remaining size uses the last price.
This differs from `PriceForRestingQuantity`, which uses its resting-side reference price.

## Attribute Signals

### BookField

- **Parameters:**
  - `instrument`
  - `side`: `bid` or `ask`
  - `field`: `price`, `quantity`, `near_price`, or `far_price`
  - `level`: zero-based aggregate book level
- **Behavior:** Subscribes to book updates for `instrument` and emits the
  selected aggregate book field.
  - `near_price` and `far_price` are where a taker of the level starts and ends
    on an AMM pool's curve, before fees; `near_price` at level 0 is the pool's
    price. Only UNIV3 and UNIV4 levels carry them.
  - Invalid if the requested level is missing, or for `near_price` and
    `far_price` if it has no curve range.

### BlockchainAttr

- **Parameters:**
  - `instrument`
  - `attr`: `BlockNumber`, `TransactionIndex`, `LogIndex`, or `TransactionHash`
- **Behavior:** Subscribes to book updates for `instrument` and emits the
  selected blockchain attribute carried by the feed.
  - `TransactionHash` emits text; the other attributes emit integers.
  - `LogIndex` is the index of the log within the block.
  - Invalid if the feed does not currently have that attribute.

### TradeAttrImpulse

- **Parameters:**
  - `instrument`
  - `attr`: `side`, `price`, `quantity`, or `signed_quantity`
- **Behavior:** Subscribes to trade updates for `instrument`.
  - `side` emits `+1` for buys and `-1` for sells; `signed_quantity` emits side
    sign times trade size.
  - Starts valid at `0.0`. Resets to `0.0` during after-packet cleanup after
    downstream consumers can observe the trade value.

### TradePacketAccumulatorImpulse

- **Parameters:**
  - `instrument`
  - `attr`: `count`, `quantity`, `signed_quantity`, `average_price`, `notional`,
    `buy_notional`, `sell_notional`, `min_price`, or `max_price`
- **Behavior:** Aggregates trades within a packet.
  - `average_price` is quantity-weighted.
  - `notional` sums `price * quantity`; `buy_notional` and `sell_notional` sum
    it over buys and over sells.
  - `min_price` and `max_price` are the packet's trade price range. They are
    invalid until the packet's first trade and after the packet, since a packet
    without a trade has no range; every other `attr` is `0.0` there.
  - Resets during after-packet cleanup.

## Counter Signals

### MarketDataCounter

- **Parameters:**
  - `instrument`
  - `mode`: `packets` or `updates`
- **Behavior:** Subscribes to book and trade updates for `instrument` and emits
  a cumulative integer count.
  - `updates` increments on every subscribed source book callback or trade
    callback; a multi-level book batch or snapshot counts once.
  - `packets` increments once per market-data packet that contains at least one
    subscribed source book update or trade callback; this uses after-packet
    cleanup to reset its per-packet flag.
  - Synthetic book callbacks are ignored. Starts valid at `0`.

## Building Blocks

### Invalid

- **Parameters:** none
- **Behavior:** Always invalid.

### Constant

- **Parameters:** `value` (numeric)
- **Behavior:** Always emits `value`. Starts valid. Has no dependencies or feed
  subscriptions.

### TimeClock

- **Parameters:** `interval_seconds` (positive numeric)
- **Behavior:** Starts valid at `0.0`.
  - Emits `1.0` on each tick of the runtime's clock with this interval; the
    graph routes it no other clock's ticks. Every tick also runs the
    strategy's time-clock cycle, which re-prices Actors only if their valuation
    changed; see [Clock Ticks](../architecture/packet-lifecycle.md#clock-ticks).
  - Resets to `0.0` during time-clock cleanup. Useful as an EMA clock for
    fixed-time sampling.

### Now

- **Parameters:** none
- **Behavior:** Emits the graph's `now_ns`, the timestamp of the packet,
  time-clock event, or signal sampling `ClockSampler` tick being applied, as
  integer nanoseconds. Live, a packet's is the time the strategy process
  received it.
  - Updates before the event is applied and holds through the event's tail, so
    every callback for one packet reads the same value.
  - Starts invalid until the first event.
  - Arithmetic in `Expression` converts it to a float, which rounds a current
    timestamp to a multiple of 256 ns.

### Cond

- **Parameters:** `condition`, `signal_if_true`, `signal_if_false` (signal ids)
- **Behavior:** Emits `signal_if_true` when `condition != 0.0`, otherwise emits
  `signal_if_false`. Valid only when `condition` and the selected branch are
  valid.

### Accumulator

- **Parameters:**
  - `input_signal`, `snap_signal`: signal ids
  - `reset_signal`: signal id (optional, may be omitted or `null`)
- **Behavior:** Maintains a rolling numeric value starting at `0.0`.
  - During the pre-reset end-of-packet phase, a nonzero `reset_signal` resets
    to `0.0`. Otherwise, a nonzero `snap_signal` adds `input_signal`.
  - Invalid if a required dependency is invalid or non-numeric.

### Aggregate

- **Parameters:**
  - `input_signal`: signal id
  - `mode`: `sum`, `delta`, `min`, `max`, `mean`, `first`, `last`, or `count`
  - `sample_signal`: signal id (optional, may be omitted or `null`)
  - `start_ns`: integer nanoseconds (optional, may be omitted or `null`)
- **Behavior:** Samples `input_signal` during every pre-reset end-of-packet
  phase, which a time-clock tick also runs, or, with `sample_signal`, each time
  `sample_signal` turns valid and nonzero, as a `TimeClock` does on each tick.
  - Leaves out samples while `now_ns < start_ns`, so replay's book seeding and
    warmup before a window do not count, and samples whose input is invalid or
    not finite.
  - `sum` and `count` add each sample, or one per sample. `delta` adds the
    input's change since its previous sample, taking it as `0.0` before the
    first, so over a `MarketDataCounter` it is the window's increase; samples
    before `start_ns` move its baseline only. These start valid at `0.0`.
  - `min`, `max`, `mean`, `first`, and `last` start invalid and become valid
    with the first counted sample.
  - Never resets: aggregate a new window with a new run, sampled by
    `EndSampler`.

### Hold

- **Parameters:** `input_signal`, `update_signal` (signal ids; `update_signal`
  must be numeric to trigger)
- **Behavior:** Holds the most recent valid `input_signal` value observed when
  `update_signal` is valid, finite, and nonzero.
  - Starts invalid. Keeps the prior held value when `update_signal` is zero or
    invalid.
  - Becomes invalid if a triggered update occurs while `input_signal` is
    invalid.

### PreviousPacket

- **Parameters:** `input_signal` (signal id)
- **Behavior:** Publishes the value that `input_signal` had at the pre-cleanup
  end of the previous packet.
  - Starts invalid. Captures the input value during every pre-reset
    end-of-packet phase, then exposes it during after-packet cleanup so current
    end-of-packet consumers still see the previous packet.

### Expression

- **Parameters:**
  - `expression`: formula string (see [Expression Syntax](#expression-syntax))
  - `signals`: ordered list of signal ids
- **Behavior:** Evaluates `expression` using `s0`, `s1`, ... as variables for
  the listed signals. Valid only when every referenced signal needed for
  evaluation is valid.

### EMA

- **Parameters:** `input`, `clock`, `length` (signal ids)
- **Behavior:** Updates only when `clock` is valid and nonzero.
  - Uses `length = max(length, 2.0)` and `alpha = 2.0 / (length + 1.0)`.
  - The first valid clocked input initializes the EMA. Later updates emit
    `alpha * input + (1.0 - alpha) * previous`.

### WeightedEMA

- **Parameters:** `input`, `weight`, `clock`, `length` (signal ids; `weight`
  must be non-negative when sampled)
- **Behavior:** Updates only when `clock` is valid and nonzero.
  - Maintains decayed `input * weight` and decayed `weight` using the same EMA
    alpha as `EMA`, then emits their ratio.
  - Useful for size-weighted recent trade price, e.g. `input=trade_price`,
    `weight=trade_quantity`.

### VolumeClockedEMA

- **Parameters:**
  - `input`, `weight`, `half_life`: signal ids (`weight` must be non-negative
    and `half_life` positive when sampled)
  - `bias_corrected` (optional, default `false`)
- **Behavior:** Updates only when `weight` is valid, finite, and positive.
  - Uses `alpha = 1.0 - 2.0^(-weight / half_life)`, then emits
    `alpha * input + (1.0 - alpha) * previous`, seeded with the first input.
  - With `bias_corrected`, starts from zero and divides by the same average of
    a constant 1, so the first input counts only for its own volume instead of
    all earlier history.
  - `half_life` is measured in the same units as `weight`, so a single large
    update has the same effect as many same-price smaller updates with the same
    total volume.

### BollingerBand

- **Parameters:**
  - `input`, `clock`, `length`, `num_std`: signal ids (`num_std` must be
    non-negative when read)
  - `output`: `middle`, `upper`, `lower`, or `percent_b`
- **Behavior:** Samples `input` exactly when `EMA` with the same `input`,
  `clock`, and `length` would, with the same alpha, so `middle` equals that
  `EMA`.
  - Also tracks the exponentially weighted variance: on each sample,
    `diff = input - previous_mean`,
    `variance = (1 - alpha) * (variance + alpha * diff^2)`. The first sample
    sets the variance to `0`, so the band starts narrow and widens over roughly
    `length` samples.
  - `upper`/`lower` emit `middle ± num_std * sqrt(variance)`; `percent_b` emits
    `(input - lower) / (upper - lower)` for the last sampled input (`0` at
    `lower`, `1` at `upper`) and is invalid while the band has zero width.
  - A clocked update with `input` or `length` invalid invalidates the output
    and restarts from the next valid sample. `middle` ignores `num_std`; an
    invalid or negative `num_std` invalidates the other outputs.
  - Each `output` is its own Signal with its own state.

### LinearCombination

- **Parameters:** `weights`, `signals` (must have the same length)
- **Behavior:** Emits `sum(weights[i] * signals[i])`. Invalid if any dependency
  is invalid.

## Expression Syntax

`Expression` supports:

- variables: `s0`, `s1`, `s2`, ...
- numeric literals
- parentheses
- arithmetic: `+`, `-`, `*`, `/`
- unary negation: `-x`
- unary logical negation: `!x`
- comparisons: `>`, `>=`, `<`, `<=`, `==`, `!=`
- functions:
  - `min(x, ...)`: minimum of one or more values.
  - `max(x, ...)`: maximum of one or more values.
  - `exp(x)`: `e^x`.
  - `abs(x)`: absolute value.
  - `clamp(x, lo, hi)`: `x` bounded to `[lo, hi]`. If `lo > hi` or any
    argument is `NaN`, the result is `NaN`.
  - `ln(x)`: natural logarithm.
  - `sqrt(x)`: square root.
  - `pow(x, y)`: `x^y`.
  - `sign(x)`: `-1.0` for negative values, `0.0` for zero, `1.0` for positive
    values, and `NaN` for `NaN`.
  - `if(condition, true_value, false_value)`: emits `true_value` when
    `condition != 0.0`, otherwise emits `false_value`.

Comparisons emit `1.0` for true and `0.0` for false. Unary `!` emits `1.0`
when its input is `0.0`, otherwise `0.0`.

`if(...)` evaluates only the selected branch after evaluating the condition. An
invalid signal in the unselected branch does not make the expression invalid.

## Feed Subscriptions And Dependencies

Signals that read directly from market data explicitly subscribe to a feed:

- book-update subscribers: `PriceForSize`, `PriceForNotional`,
  `PriceForRestingQuantity`, `Midpoint`, `Microprice`, `BookField`, `BlockchainAttr`,
  `MarketDataCounter`
- trade-update subscribers: `TradeAttrImpulse`,
  `TradePacketAccumulatorImpulse`, `MarketDataCounter`

Book-update subscribers receive both single-level and multi-level book
callbacks; see
[Market-Data Callbacks](../concepts/signal-callbacks.md#market-data-callbacks).

Signals that depend on other signals declare signal dependencies:

- `Cond`
- `Accumulator`
- `Aggregate`
- `Hold`
- `PreviousPacket`
- `Expression`
- `EMA`
- `WeightedEMA`
- `VolumeClockedEMA`
- `BollingerBand`
- `LinearCombination`

How subscriptions and dependencies differ is in
[Dependencies Vs Feed Subscriptions](../concepts/signals.md#dependencies-vs-feed-subscriptions);
the exact callback order is in
[Packet Lifecycle](../architecture/packet-lifecycle.md).

## Impulse Signals

`TradeAttrImpulse` and `TradePacketAccumulatorImpulse` are the current impulse
signals: their value lasts only for the packet that produced it. See
[Impulses](../concepts/signals.md#impulses).
