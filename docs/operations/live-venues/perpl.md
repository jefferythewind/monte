# Perpl Live

- **Perpl is an on-chain perpetuals venue,** on the same on-chain transport
  and worker as [Crystal](crystal.md). Every order opens or adds to a position
  on its side; there are no reduce-only orders.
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
- **Two ways to send orders**, chosen in `runtime.json` alone, so switching
  needs only a config edit and a restart: `order_entry` `direct` (the
  default) sends each order as the wallet's own transaction and pays gas;
  `forwarded` sends it to Perpl's trading API, whose forwarder submits it and
  pays the gas. See [Forwarded Order Entry](#forwarded-order-entry).

Venue-neutral steps: [Running Live Strategies](../live-strategies.md).
Comparison with other venues: [Live Venues](README.md).

## Contents

- [Config](#config)
- [Funding And Account](#funding-and-account)
- [Startup Checks](#startup-checks)
- [Orders](#orders)
- [Fills](#fills)
- [Failures](#failures)
- [Forwarded Order Entry](#forwarded-order-entry)
- [Tests](#tests)

## Config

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
    chain, version dropped, does not begin the instrument's (`MON` for
    `PERPL.MONAUSDP`).
- **Price, size, and collateral decimals** are read from the exchange at
  startup. `tick_size` must land on the price grid. A price or size with more
  decimals than the market allows is rejected, never rounded.
- **Optional**: `exchange_address` (default: Perpl's mainnet exchange),
  `pending_timeout_secs` (30; must exceed 22), and `shutdown_grace_secs` (30).
  Unknown fields are rejected.
- **Every `Quoter` must set `post_only: true`**; validation refuses a Perpl
  strategy that does not. IOCs take liquidity.

## Funding And Account

- The wallet needs a Perpl account with collateral deposited; the venue
  neither creates one nor deposits.
- Use a wallet that trades only this strategy.

## Startup Checks

- **Refuses** a paused market, or an account that does not exist, is frozen,
  or has pending transactions.
- **Cancels the account's orders on the perpetual**, found through its order
  locks.
  - A lock's ID is `perp_id << 16 | order_id`, which the exchange does not
    document, so each order is read back with `getOrder` and must be the
    account's before it is canceled.
  - An order on another perpetual, or collateral still locked after the
    cancels, stops startup.
- **Reads the [account position](../live-strategies.md#position-at-startup).**

## Orders

Sending, polling in chain order, the 250 ms poll, retries, and reorg handling
work as on [Crystal](crystal.md).

- **No reduce-only orders, no expiry.** Every order opens or adds to a
  position on its side, which also reduces or flips one on the other side.
- **One order per transaction**: each request is one `execOrders` transaction,
  sent with `revertOnFail` false.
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
- **Gas limits** come from mainnet simulation; an IOC's 1,500,000 matches at
  most 8 makers.

## Fills

Perpl's events index no field, so polling reads every maker fill and order
removal on the exchange and keeps this account's.

- **Maker fills** carry their fee.
- **An IOC** is accepted when its transaction executes and reports one fill
  per maker taken, with the taker fee split between them by size. Whatever it
  did not fill expires.
- **An order the exchange removes without a request** (a clearing, a failed
  maker settlement, or an admin or liquidator cancel) is reported as expired,
  after any fill the same transaction logs for it.

## Failures

- **The account nonce moving under the venue stops it.**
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

## Forwarded Order Entry

With `"order_entry": "forwarded"`, orders go to Perpl's trading API instead
of the wallet's own transactions. The exchange's administrator submits each
one on chain and pays its gas. The host holds no wallet key.

### Setup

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

### Startup

- Signs in to the trading socket, and refuses an account that does not
  allow forwarding (with the call to make), or a key for another wallet.
- Cancels the account's open orders on the perpetual through the API (an
  order on another perpetual stops startup), then checks on chain, as
  `direct` does, that no collateral stays locked.
- Reads the market's `order_ttl_blocks` (20 when written) from the API's
  public context.

### Orders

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
  from the API, it is rejected as not sent.
- **Refusals** (`st` 7) come from the API's order updates and are rejected
  at once with a specific reason. Most come before the chain, but the API
  also reports a request that executed and failed on chain, such as a change
  of an order a fill took first, so a refused request's log can still
  arrive until its last block is loaded. One that only failed there is
  expected; one that took effect stops the venue. The reasons: `CrossesBook`
  as a post-only cross, size and price errors as local checks, `429` as rate
  limited. A replace refused after its order left the book is rejected as
  `replaced_order_gone`, whose text is fixed, so the venue logs the API's
  reason (`Perpl replace request … refused after its order left the book`).
  Forwarding not allowed, a frozen account, or a wrong chain or account stops
  the venue, since every request would fail the same way, and so does the
  account's forwarding being turned off while it runs.
- **Cancels and changes name the API's order ID**, which the API reports
  about a block after the order lands and which is not the exchange's order
  number. One requested before then waits for it, up to 10 s; a change gives
  the order a new API ID. A cancel carries size 0 (the API refuses one
  carrying the order's size).
- **Capabilities are the same as `direct`**, since both are read from the
  chain: cancels name the order, a change is one in-place request, and a
  refused change leaves the old order resting.
- **A lost socket reconnects** (within a minute, or the venue stops). Nothing
  in flight is lost: the chain says what landed, the last block bounds what
  did not, and the open-orders snapshot after sign-in restores the API's
  order IDs.

### Timing

Measured on mainnet from Tokyo (2026-11-28, 23 orders): a forwarded order
showed in a proposed block about 0.9 s after it was sent (p50), the API
reported it about one block later (1.2 s), and the block was final at about
1.4 s.

### Checked live

The request signing, the socket, and the request and refusal shapes were
exercised on mainnet with scripts before this was built: placements,
changes, size-0 cancels, a two-order REST batch, five orders landing in one
block in send order, and request IDs found as `orderDescId` on chain. The
adapter itself has not yet traded live.

## Tests

Two ignored test sets check the venue against mainnet:

- **`crates/venues/src/perpl/simulate_tests.rs`** runs its calls in simulation
  (`eth_simulateV1`) and needs no key.
- **`crates/venues/src/perpl/live_tests.rs`** trades for real on the funded
  account in `PERPL_TEST_KEY`. It places, changes, and cancels a post-only MON
  order far from the market, and buys and sells 100 MON with IOCs. On mainnet
  each step was reported within about a second, and the IOC round trip's
  reported fees and prices matched the account's change in collateral exactly.
