# Uniswap v3 (UNIV3) Order Entry

- **Uniswap v3 is an on-chain CLMM on Monad.** Orders go through a thin,
  owner-only executor contract (`contracts/MonteClmmExecutor.sol`) holding
  pre-funded trading inventory, while the strategy EOA holds only gas `MON`.
- **Two order kinds**:
  - **IOC (`Aggressor`)**: single-pool swaps (`v3Swap`) capped by
    `sqrtPriceLimitX96`.
  - **Limit (`Quoter`, `post_only: true`)**: single-sided concentrated-liquidity
    positions (`v3PlaceLimit`) snapped to `tick_spacing` with configurable width
    `range_tick_spacings` (default `1`).
- **Auto-burn on full range crossing**: when any pool `Swap` moves the pool's
  tick strictly past a resting position's far edge, the worker immediately
  submits `v3CancelLimit` to lock in the fill before price can reverse.
- **Native atomic modify and `cancelAll`**: `v3ReplaceLimit` atomically burns,
  collects, and mints at the new tick range (leaving the parent resting if the
  new range crosses), and `v3CancelAll` removes every active position on the
  pool in one transaction.

Venue-neutral steps: [Running Live Strategies](../../operations/live-strategies.md).
Market data: [Uniswap v3 Market Data](../market-data/univ3.md).

## Contents

- [Orders](#orders)
- [Fills and Fees](#fills-and-fees)
- [Position and Margin](#position-and-margin)
- [Startup and Shutdown](#startup-and-shutdown)
- [Failures and Recovery](#failures-and-recovery)
- [Configuration](#configuration)
- [Implementation Notes](#implementation-notes)

## Orders

- **IOC swaps**: `Side::Buy` runs `exactOutput` for `quantity` of `token0`;
  `Side::Sell` runs `exactInput` for `quantity` of `token0`. Both cap execution
  at `sqrtPriceLimitX96` converted from `limit_price` net of the pool's fee.
  Zero-output swaps report `Expired`.
- **Limit orders (add-liquidity)**: every `Quoter` must set `post_only: true`.
  - `Side::Buy` snaps `tickUpper <= price_tick` on the pool's `tick_spacing`
    grid (`tickLower = tickUpper - range_tick_spacings * tick_spacing`) and
    deposits 100% `token1`.
  - `Side::Sell` snaps `tickLower >= price_tick` (`tickUpper = tickLower +
    range_tick_spacings * tick_spacing`) and deposits 100% `token0`.
  - If the pool's `currentTick` is inside or on the wrong side of the range
    when the transaction lands, `MonteClmmExecutor` reverts with
    `PostOnlyWouldCross()`.
- **Client order IDs (`cloid`)**: each order gets a `u64` cloid assigned before
  sending, enabling pre-ack cancels and atomic `v3ReplaceLimit`.

## Fills and Fees

- **Swaps**: `SwapExecuted` reports exact `(amount0, amount1)`. The adapter
  emits pre-fee average execution price and positive `fee_quote`.
- **LP limit orders**: fills are emitted on burn/collect (`LimitCanceled` or
  `LimitReplaced`) using exact realized `(amount0, amount1, fee0, fee1)`.
  Accrued LP fees are reported as a **negative `fee_quote`** (maker rebate).
- **Default simulation fees** (`default_fee_bps` in `crates/venues/src/fees.rs`):
  parsed from the instrument's `_<pips>` suffix (`maker = -pips / 100`,
  `taker = +pips / 100`, e.g. `-30 / +30` bps for `UNIV3.143.MONUSDC_3000`).

## Position and Margin

- **Spot venue**: `target_base_quantity` is required.
- **Pre-funded executor custody**: trading balances (`token0`, `token1`) live in
  `MonteClmmExecutor` and are read via `balanceOf(executor)` (`wallet_balances`),
  while EOA gas `MON` is tracked separately via `native_balance`.

## Startup and Shutdown

- **Startup**: validates the pool against Monad's Uniswap v3 factory via
  `univ3::definition::fetch_definition`, refuses an account with pending
  transactions, and sweeps any pre-existing active positions on the pool via
  `v3CancelAll` (`resting_at_startup`).
- **Shutdown and fatal errors**: cancels all resting positions via `v3CancelAll`
  (and `sweep_after_fatal` if the venue latches unhealthy).

## Failures and Recovery

- Uses the shared [`evm::transport`](../../../crates/venues/src/evm/transport.rs)
  and [`evm::live`](../../../crates/venues/src/evm/live.rs) worker: off-thread
  RPC reads, retryable block-cursor polling, and outside-sender nonce detection.
- Custom errors from `MonteClmmExecutor` map to specific `RejectReason`s
  (`PostOnlyWouldCross`, `OrderNotLive`, `InvalidPrice`, `InvalidSize`,
  `InvalidOrder`).

## Configuration

```json
{
  "type": "Univ3",
  "instrument": "UNIV3.143.MONUSDC_3000",
  "tick_size": 0.00001,
  "pool_address": "0x...",
  "executor_address": "0x...",
  "range_tick_spacings": 1,
  "target_base_quantity": 1000.0
}
```

## Implementation Notes

- Contract: `contracts/MonteClmmExecutor.sol`
- Shared CLMM core: `crates/venues/src/clmm/{math,abi,venue,live}.rs`
- UNIV3 connector & runtime wiring: `crates/venues/src/univ3/oe.rs`,
  `crates/runtime/src/univ3.rs`
- Simulator model: `QueueModel::Clmm` in `crates/simulator/src/simulator/`
