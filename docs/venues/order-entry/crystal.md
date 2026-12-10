# Crystal Order Entry

- **Crystal is an on-chain spot venue on Monad.** Each order is the wallet's
  own transaction through Crystal's router, paying its own gas. No funded
  order has been placed through the adapter yet.
- **Orders carry a client order ID (cloid)** chosen before sending, so an
  order can be canceled or replaced before its ack.
- **`deposited_balances` is required** and decides how the account is funded:
  `true` settles from Crystal deposited balances, `false` from the wallet
  through a router approval.
- **Every `Quoter` must set `post_only: true`,** and prices have at most five
  significant figures; validation refuses a Crystal strategy without
  post-only.
- **Startup refuses an account with pending transactions or a cloid order in
  another market,** and cancels the account's cloid orders in this one.
- **The wallet must be used only by the strategy.** A manual transaction
  moves the account nonce and stops the run. Once unhealthy the venue refuses
  even shutdown cancels, and instead sweeps the account's resting orders
  itself.

Venue-neutral steps: [Running Live Strategies](../../operations/live-strategies.md).
Comparison with other venues: [Order Entry](README.md#comparison).
Market data: [Crystal Market Data](../market-data/crystal.md).

## Contents

- [Orders](#orders)
  - [Modify](#modify)
- [Fills and Fees](#fills-and-fees)
- [Position and Margin](#position-and-margin)
- [Startup and Shutdown](#startup-and-shutdown)
- [Failures and Recovery](#failures-and-recovery)
- [Configuration](#configuration)
- [Implementation Notes](#implementation-notes)

## Orders

- **Post-only only for Quoters**: every `Quoter` must set `post_only: true`.
- **Prices have at most five significant figures.** At MON/USDC near 0.03,
  use a tick of `0.000001`; raise it tenfold if the price passes 0.1. A price
  the chain would reject comes back as an order rejection.
- **No gas estimate**: a call that would revert, such as a post-only order
  that would cross, reverts on chain and comes back as a rejection.
- **Refused before sending** (off tick, below minimum size): also a rejection,
  not a fatal error, since nothing was sent. Both kinds count toward the
  [submit-reject policy](../../architecture/prod-strategy-architecture.md#submit-rejects).
- **Cancel before the ack**: the cloid is chosen at submit, so a cancel can be
  sent while the submit is still pending.
  - The account's later nonce lands it after the submit.
  - If the submit reverts, the cancel finds nothing under the cloid
    (`cancelOrder` then succeeds with no event), and only the rejection is
    reported.
  - The cloid stays reserved until the cancel's receipt.
- **No cancel-all**: each cancel is its own action.

### Modify

One `replaceOrder` cancels the old order and rests the new one under the same
cloid.

- **Both are reported once the replace's block executes.** Until then the old
  order cannot be canceled or modified.
- **The new order can be canceled by the cloid.** If the replace reverts, that
  cancel removes the old order instead, which is reported expired.
- **The old order owns the cloid until then**: a fill before is the old
  order's, after is the new order's.
- **A replace that reverts** rejects the new order and leaves the old one
  resting, for the Quoter to keep or reprice. A successful cancel or replace of
  a locally live order that emits no matching on-chain change stops the venue
  (triggering a fatal sweep), as it proves local state missed an event.

## Fills and Fees

Fills come from the venue's own log polling, filtered to this account. The
strategy process does not derive fills from live stream trades as on KURU2,
which would count each fill twice.

- **Chain order**: polling loads blocks in order and never past one a send
  still in flight could land in, so own receipts and other users' fills apply
  in chain order.
- **Cadence**: it polls when a send returns, otherwise every 250 ms.
- **Reads off the worker**: polling's reads run on their own thread, so an
  order request goes out between any two of them instead of waiting for the
  whole poll.
- **Missing blocks**: a node answers an empty log list for a block it does not
  have yet. So an empty answer for the newest block waits for the next block;
  behind the head, polling checks the header's `logsBloom` (and our own
  receipts) before trusting `[]`, verifying matching blocks with
  `eth_getBlockReceipts` and retrying until the receipts' blooms reproduce the
  header's.
- **No confirmations**: orders are reported as soon as their block executes.
- **Default fees** for simulation are a 0.5 bps maker rebate and 3.5 bps
  taker, Crystal's standard pairs; stable pairs pay 0 / 1, given in the
  simulation spec (`default_fee_bps` in `crates/venues/src/fees.rs`).

## Position and Margin

- **Spot: the starting position comes from config.** `target_base_quantity`
  is required; see
  [Position At Startup](../../operations/live-strategies.md#position-at-startup).
- **Funding depends on `deposited_balances`**: Crystal deposited balances, or
  the wallet through a router approval. They need different funding, so
  neither is a default.

## Startup and Shutdown

- **Reads the market parameters** (scale factor, tick, minimum size, token
  decimals) from the router, and rejects a `tick_size` off the market's price
  grid.
- **Refuses an account with pending transactions.**
- **Cancels the account's cloid orders in the market.** The router lists
  cloid orders across markets, so one in another market stops startup
  instead.
- **Shutdown cancels** each order with its own cancel, within
  `shutdown_grace_secs` (30).
- **After a fatal error**, shutdown cancels are refused and the worker sweeps
  the account instead; see [Failures and Recovery](#failures-and-recovery).

## Failures and Recovery

- **The account nonce moving under the venue stops it**, so a manual
  transaction from the same wallet ends the run.
- **Any send error the node returns**, including a nonce error, stops the
  strategy.
- **A reorg after reporting is not undone**: polling detects it and fails.
- **A failed poll is retried**; 20 consecutive failures stop the order-entry
  worker with an execution error.
- **Once unhealthy, the venue refuses every request**, including shutdown
  cancels. Instead its worker sweeps the account at once, as startup does:
  once every transaction in flight has returned, it reads the account's cloid
  orders, cancels them from the account's own transactions, and confirms none
  is left (`Crystal swept its resting orders after its fatal error`). A sweep
  that fails is logged (`could not sweep its resting orders`); then check the
  account by hand.

## Configuration

```json
{
  "strategy_id": "Strategy:crystal_monusdc",
  "venue": {
    "type": "Crystal",
    "instrument": "CRYSTAL.MONUSDC",
    "tick_size": 0.000001,
    "market_address": "0x39fAE95717cfD4bdA22317F1c124660A166b6BEc",
    "deposited_balances": true,
    "target_base_quantity": 2000,
    "max_order_quantity": 500,
    "max_order_quote_notional": 20
  }
}
```

- **`deposited_balances`** is required: `true` settles from Crystal deposited
  balances, `false` from the wallet through a router approval. They need
  different funding, so neither is a default.
- **`target_base_quantity`**: required; see
  [Position At Startup](../../operations/live-strategies.md#position-at-startup).
- **Optional**: `router_address` (default: Crystal's mainnet router),
  `pending_timeout_secs` (30; must exceed 22, the longest a send can run),
  and `shutdown_grace_secs` (30).
- **Unknown fields are rejected**, including `confirmations` and
  `gas_limit_cap`, which older configs set: Crystal no longer waits for
  confirmations or estimates gas.
- **Market parameters** (scale factor, tick, minimum size, token decimals) are
  read from the router at startup.
- **`tick_size`** is the price step the strategy rounds to; startup rejects
  one off the market's price grid.
- **Every `Quoter` must set `post_only: true`**; validation refuses a Crystal
  strategy that does not.
- **Secrets**: the wallet key and `RPC_URL`.

## Implementation Notes

- **One thread per transaction**: each is sent through one
  `eth_sendRawTransactionSync` call, as on KURU2 `direct` (see
  [Sending](../../architecture/prod-strategy-architecture.md#sending) and
  [Nonces](../../architecture/prod-strategy-architecture.md#nonces)). So
  `send_start_ts` and `send_done_ts` in `actions.csv` are the call's start
  and receipt times.
- **Code**: `crates/venues/src/crystal/`; order entry runs on the
  `crystal-oe` thread, and the on-chain worker and fatal-error sweep it
  shares with Perpl are in `crates/venues/src/evm/live.rs`.
- **Gas limits** (`crates/venues/src/crystal/abi.rs`): limit and replace
  350,000, cancel 250,000, IOC 600,000.
- **Capabilities** (`monte_core::venue_capabilities`): client order IDs
  (the cloid, assigned before sending, which `replaceOrder` keeps),
  post-only required, no cancel-all (`batchOrders` takes a cancel action per
  order).
- **Checked live**: no funded order has been placed through the adapter yet.
