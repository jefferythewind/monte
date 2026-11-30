# Perpl Order Entry

- **Perpl is an on-chain perpetuals venue on Monad,** on the same on-chain
  transport and worker as [Crystal](crystal.md). Every order opens or adds to
  a position on its side; there are no reduce-only orders.
- **Two ways to send orders**, chosen in `runtime.json` alone, so switching
  needs only a config edit and a restart: `order_entry` `direct` (the
  default) sends each order as the wallet's own transaction and pays gas;
  `forwarded` sends it to Perpl's trading API, whose forwarder submits it and
  pays the gas. See [Forwarded Order Entry](#forwarded-order-entry).
- **`leverage` is required, with no default,** because the exchange reads zero
  as its own maximum. Every order is placed at it.
- **A new market needs a commit:** order entry looks the instrument up in
  `crates/market_data/config/perpl-market-ids.json`, and startup refuses one
  that is not there.
- **The wallet needs a Perpl account with collateral deposited,** used only
  by this strategy; the venue neither creates one nor deposits. Every
  `Quoter` must set `post_only: true`.
- **Startup cancels the account's orders on the perpetual,** and refuses a
  paused market, a missing or frozen account, pending transactions, or an
  order on another perpetual. A manual transaction from the wallet stops the
  run.
- **The exchange reuses order numbers**, so a late cancel can hit a later
  order of this account; see [Failures and Recovery](#failures-and-recovery).

Venue-neutral steps: [Running Live Strategies](../../operations/live-strategies.md).
Comparison with other venues: [Order Entry](README.md#comparison).
Market data: [Perpl Market Data](../market-data/perpl.md).

## Contents

- [Orders](#orders)
  - [Forwarded Orders](#forwarded-orders)
- [Fills and Fees](#fills-and-fees)
- [Position and Margin](#position-and-margin)
- [Startup and Shutdown](#startup-and-shutdown)
- [Failures and Recovery](#failures-and-recovery)
- [Configuration](#configuration)
  - [Funding and Account](#funding-and-account)
  - [Forwarded Order Entry](#forwarded-order-entry)
- [Implementation Notes](#implementation-notes)

## Orders

Sending, polling in chain order, the 250 ms poll, retries, and reorg handling
work as on [Crystal](crystal.md#fills-and-fees).

- **No reduce-only orders, no expiry.** Every order opens or adds to a
  position on its side, which also reduces or flips one on the other side.
- **Every `Quoter` must set `post_only: true`**; validation refuses a Perpl
  strategy that does not. IOCs take liquidity.
- **One order per transaction** (`direct`): each request is one `execOrders`
  transaction, sent with `revertOnFail` false.
  - A request the exchange refuses does not revert but logs why, for example
    `OrderPostFailed` for a post-only order that would cross. That reason comes
    back in the rejection.
  - A reverted transaction, such as out of gas, is also a rejection.
  - Both count toward the
    [submit-reject policy](../../architecture/prod-strategy-architecture.md#submit-rejects).
- **Modify**: one `Change` request moves the resting order to the new price
  and size under the same exchange order ID.
  - Both orders are reported once the change's block executes; until then
    neither can be canceled or modified.
  - A fill before execution is the old order's, after it the new order's.
  - A change that would cross fails, leaves the old order resting, and comes
    back as a rejected new order.
- **Cancels and changes name the exchange's order ID**, which only the ack
  provides; there are no client order IDs and no cancel-all (`execOrders`
  takes a `Cancel` per order).
- **Tick and size**: price, size, and collateral decimals are read from the
  exchange at startup. `tick_size` must land on the price grid. A price or
  size with more decimals than the market allows is rejected, never rounded.
- **Leverage above the market's cap** comes back as an order rejection.
- **An IOC matches at most 8 makers**, the most its 1,500,000 gas limit
  covers (`direct`).

### Forwarded Orders

With `"order_entry": "forwarded"`:

- **Sending goes through the API; what happened comes from the chain.** A
  forwarded request's log carries our request ID as its `orderDescId`, so
  the venue reads acceptances, changes, cancels, and fills from the
  exchange's logs exactly as for its own transactions. The forwarder may put
  several of our requests in one transaction.
- **Request IDs** are per account and strictly increasing: the first is the
  time in milliseconds, or above the account's last forwarded ID if that is
  higher. A request refused as `OrderDescIdTooLow` (another client used the
  account) is sent once more under a new ID.
- **Each request may execute until `order_ttl_blocks` past the head.** Once
  polling has loaded that block with nothing from the request on chain or
  from the API, it is rejected as not sent. The head is the API's, which
  normally trails the chain by about two blocks but has fallen 20 behind
  (seen 2026-11-30), so a request can be sent with a window already closed.
- **Cancels and changes name the API's order ID**, which the API reports
  about a block after the order lands and which is not the exchange's order
  number. One requested before then waits for it, up to 10 s; a change gives
  the order a new API ID. A cancel carries size 0 (the API refuses one
  carrying the order's size).
- **Capabilities are the same as `direct`**, since both are read from the
  chain: cancels name the order, a change is one in-place request, and a
  refused change leaves the old order resting.
- **Timing**: measured on mainnet from Tokyo (2026-11-28, 23 orders), a
  forwarded order showed in a proposed block about 0.9 s after it was sent
  (p50), the API reported it about one block later (1.2 s), and the block was
  final at about 1.4 s.
- **Refusals** are covered in
  [Failures and Recovery](#failures-and-recovery).

## Fills and Fees

Perpl's events index no field, so polling reads every maker fill and order
removal on the exchange and keeps this account's. This holds in both modes.

- **Maker fills** carry their fee.
- **An IOC** is accepted when its transaction executes and reports one fill
  per maker taken, with the taker fee split between them by size. Whatever it
  did not fill expires.
- **An order the exchange removes without a request** (a clearing, a failed
  maker settlement, or an admin or liquidator cancel) is reported as expired,
  after any fill the same transaction logs for it.
- **Default fees** for simulation are 0.45 bps maker and 3.45 bps taker:
  tier 1, under $5M over 14 days (`default_fee_bps` in
  `crates/venues/src/fees.rs`).

## Position and Margin

- **The starting position is read from the account**; see
  [Position At Startup](../../operations/live-strategies.md#position-at-startup).
- **`leverage`** sets the collateral each order locks; every order is placed
  at it.
- **Positions net**: an order on one side reduces or flips a position on the
  other side; there are no reduce-only orders.
- **The account's collateral** is the only funding; the venue neither creates
  an account nor deposits.

## Startup and Shutdown

- **Refuses** a paused market, or an account that does not exist, is frozen,
  or has pending transactions.
- **Refuses an instrument not in `perpl-market-ids.json`**, or one whose
  symbol on chain, version dropped, does not begin the instrument's (`MON`
  for `PERPL.MONAUSDP`).
- **Cancels the account's orders on the perpetual**, found through its order
  locks.
  - A lock's ID is `perp_id << 16 | order_id`, which the exchange does not
    document, so each order is read back with `getOrder` and must be the
    account's before it is canceled.
  - An order on another perpetual, or collateral still locked after the
    cancels, stops startup.
- **Reads the
  [account position](../../operations/live-strategies.md#position-at-startup).**
- **Forwarded startup**:
  - Signs in to the trading socket, and refuses an account that does not
    allow forwarding (with the call to make), or a key for another wallet.
  - Cancels the account's open orders on the perpetual through the API (an
    order on another perpetual stops startup), then checks on chain, as
    `direct` does, that no collateral stays locked.
  - Reads the market's `order_ttl_blocks` (20 when written) from the API's
    public context.
- **Shutdown cancels** each order with its own `Cancel`, within
  `shutdown_grace_secs` (30).

## Failures and Recovery

- **The account nonce moving under the venue stops it** (`direct`), so a
  manual transaction from the wallet ends the run.
- **Reused order numbers.** The exchange numbers resting orders itself and
  reuses a number once its order leaves the book, so the venue finds an order
  by number only while it rests.
  - A cancel that lands after the order filled, on a later order of this
    account that took its number, cancels that one instead, reported as its
    expiry.
  - A change that lands that way would move the later order, which the venue
    cannot report, so it stops the strategy.
- **Once unhealthy, the venue refuses every request**, including shutdown
  cancels. Instead it sweeps the account at once, as startup does: it reads
  what the account rests on the perpetual, cancels it, and confirms none is
  left (`Perpl swept its resting orders after its fatal error`). It first
  waits out requests in flight, so none lands after the read: in direct mode
  until every transaction has returned, in forwarded mode up to 30 s until
  every request is past its last block. A sweep that fails is logged
  (`could not sweep its resting orders`); then check the account by hand.
- **Forwarded refusals** (`st` 7) come from the API's order updates and are
  rejected at once with a specific reason.
  - Most come before the chain, but the API also reports a request that
    executed and failed on chain, such as a change of an order a fill took
    first, so a refused request's log can still arrive until its last block
    is loaded. One that only failed there is expected; one that took effect
    stops the venue.
  - The reasons: `CrossesBook` as a post-only cross, size and price errors as
    local checks, `429` as rate limited.
  - A replace refused after its order left the book is rejected as
    `replaced_order_gone`, whose text is fixed, so the venue logs the API's
    reason (`Perpl replace request … refused after its order left the book`).
  - `WrongAccountForOrder` on a cancel or change means its order is gone:
    a fill freed the order's ID and the exchange gave it to another
    account's order in the same block (seen 2026-11-29). It is rejected as
    `order_not_live`, or a change as `replaced_order_gone` once the fill has
    landed.
  - Forwarding not allowed, a frozen account, or a wrong chain stops the
    venue, since every request would fail the same way, and so does the
    account's forwarding being turned off while it runs.
- **A forwarded request from the account that the venue is not waiting on
  stops it**, since someone else is trading the account. Startup's own
  cancels are ignored. So is a copy the exchange refused: the forwarder has
  put one of our requests on chain a second time, in another transaction
  (seen 2026-11-29), and the exchange refuses the copy as
  `OrderDescIdTooLow`. So is a request the venue already rejected as past
  its last block that the forwarder put on chain anyway (seen 2026-11-30,
  two blocks late): the exchange refuses it as `ExceedsLastExecutionBlock`.
  A request whose only outcome is one of these refusals changed nothing, so
  the venue logs it and carries on; one that did anything else still stops
  it.
- **A lost forwarded socket reconnects** (within a minute, or the venue
  stops). Nothing in flight is lost: the chain says what landed, the last
  block bounds what did not, and the open-orders snapshot after sign-in
  restores the API's order IDs.
- **Direct-mode retries and reorgs** work as on
  [Crystal](crystal.md#failures-and-recovery).

## Configuration

```json
{
  "strategy_id": "Strategy:perpl_mon",
  "venue": {
    "type": "Perpl",
    "instrument": "PERPL.MONAUSDP",
    "tick_size": 0.000001,
    "leverage": 5,
    "max_order_quantity": 10000,
    "max_order_quote_notional": 200
  }
}
```

- **`leverage`** is required: every order is placed at it, and it sets the
  collateral each order locks.
  - It must be a whole number of hundredths (5, 2.5).
  - There is no default, because the exchange reads zero as its own maximum.
  - Leverage above the market's cap comes back as an order rejection.
- **The market ID (`perpId`) is not configured.** Order entry looks the
  instrument up in `crates/market_data/config/perpl-market-ids.json`; trading
  a new Perpl market means adding it there.
  - The chain cannot supply it: Perpl's contracts list no markets, and a
    relisted asset (`SOL_v2`) carries the same name as its older listing.
  - Startup refuses an instrument not in that file, or one whose symbol on
    chain, version dropped, does not begin the instrument's.
- **`tick_size`** must land on the price grid read from the exchange at
  startup.
- **Optional**: `exchange_address` (default: Perpl's mainnet exchange),
  `pending_timeout_secs` (30; must exceed 22), and `shutdown_grace_secs` (30).
  Unknown fields are rejected.
- **Every `Quoter` must set `post_only: true`**; validation refuses a Perpl
  strategy that does not.
- **Secrets** (`direct`): the wallet key and `RPC_URL`.

### Funding and Account

- The wallet needs a Perpl account with collateral deposited; the venue
  neither creates one nor deposits.
- Use a wallet that trades only this strategy.

### Forwarded Order Entry

With `"order_entry": "forwarded"`, orders go to Perpl's trading API instead
of the wallet's own transactions. The exchange's administrator submits each
one on chain and pays its gas. The host holds no wallet key.

1. **Create a trade-scoped API key** for the account's wallet at
   <https://app.perpl.xyz/apikeys>, with the wallet connected. The page gives
   an `X-API-Key` token and an Ed25519 private key; neither can be shown
   again. Perpl's programmatic enrollment needs an origin Perpl has
   whitelisted, so use the page. A key can never withdraw or transfer funds.
2. **Allow forwarding once**, from the owner wallet:
   `allowOrderForwarding(true)` on the exchange (one transaction; it emits
   `OrderForwardingUpdated(accountId, true)`). The app's One-Click Trading
   setting does the same.
3. **Put the key in the `--secrets-env` file**: `PERPL_API_KEY` (the token)
   and `PERPL_API_SECRET` (the Ed25519 secret, hex), or the names the venue's
   `api_key_env` and `api_secret_env` give. `RPC_URL` is still needed: the
   venue reads the chain. No `STRATEGY_PRIVATE_KEY`.
4. Perpl refuses the trading API from some regions, including the US.

```json
{
  "venue": {
    "type": "Perpl",
    "instrument": "PERPL.BTCAUSDP",
    "tick_size": 0.1,
    "leverage": 10,
    "order_entry": "forwarded",
    "account_address": "0x…owner wallet…"
  }
}
```

- **`account_address`** is required: the wallet that owns the account.
  Startup refuses a key enrolled for any other wallet, and position and
  balance reads use it.
- **Optional**: `api_key_env`, `api_secret_env`, and `network` (`mainnet`,
  the default, or `testnet`). `private_key_env` is refused, and the
  forwarded-only fields are refused with `direct`.
- **The wallet lock** claims `account_address`, so a direct and a forwarded
  strategy cannot trade one account.

## Implementation Notes

- **Code**: `crates/venues/src/perpl/` (forwarded order entry under
  `forward/`); the shared on-chain worker and fatal-error sweep are in
  `crates/venues/src/evm/live.rs`. Order entry runs on the `perpl-oe`
  thread, as Crystal's does on `crystal-oe`.
- **Gas limits** (`direct`, `crates/venues/src/perpl/abi.rs`) come from
  mainnet simulation: place 450,000, change 400,000, cancel 300,000, IOC
  1,500,000 (which matches at most 8 makers).
- **Capabilities** (`algo_mm_core::venue_capabilities`): no client order IDs
  (`Change` names the exchange's order ID, which only the ack provides),
  post-only required, a refused modify keeps the old order, no cancel-all.
- **Forwarded mode, checked live**: the request signing, the socket, and the
  request and refusal shapes were exercised on mainnet with scripts before
  the adapter was built: placements, changes, size-0 cancels, a two-order REST
  batch, five orders landing in one block in send order, and request IDs
  found as `orderDescId` on chain. The forwarded adapter itself has not yet
  traded live.
- **Tests**: two ignored test sets check the venue against mainnet.
  - **`crates/venues/src/perpl/simulate_tests.rs`** runs its calls in
    simulation (`eth_simulateV1`) and needs no key.
  - **`crates/venues/src/perpl/live_tests.rs`** trades for real on the funded
    account in `PERPL_TEST_KEY`. It places, changes, and cancels a post-only
    MON order far from the market, and buys and sells 100 MON with IOCs. On
    mainnet each step was reported within about a second, and the IOC round
    trip's reported fees and prices matched the account's change in
    collateral exactly.
