# Lighter Order Entry

- **Lighter order entry trades one perp.** Orders are transactions an API
  key signs (Schnorr over ECgFp5, Poseidon2 hashes), sent over Lighter's REST
  API with no gas. Transactions and auth tokens match the official signer
  byte for byte. Spot markets cannot be traded.
- **Use a dedicated API key.** Create one for the strategy (index 4 to 254;
  0 to 3 are Lighter's apps') and put its private key in the venue's
  `private_key_env`. Its transaction nonces are one sender's: the wallet lock
  keeps a second process off the key and the account.
- **Trade on a Premium account, and mind the Volume Quota.** Premium
  (0.4 bps maker / 2.8 bps taker, 4,000–72,000 sends/min, zero cancel delay)
  is assumed by the defaults; Standard accounts are capped at 60 REST req/min
  with a 300 ms cancel/taker delay. Switch tier in the app or via
  `changeAccountTier`
  ([fees and tiers](https://docs.lighter.xyz/trading/trading-fees)).
  On Plus and Premium/Advanced accounts, the per-minute limit is not the real
  limit: every `CreateOrder`, `ModifyOrder`, `CancelAllOrders`, and
  `CreateGroupedOrders` spends 1 unit of
  [Volume Quota](https://docs.lighter.xyz/developers/reference/volume-quota)
  (single-order `CancelOrder` is free with no rate limit, and one `sendTx`
  every 15 s is free). New accounts start at 1,000 quota (switching from
  Standard resets the L1 address to 1,000); quota does not expire and is
  shared across all sub-accounts under the same L1 address. Fills earn quota
  back at 1 per 1 USD traded on most markets (including MON and USDC spot) and
  1 per 2 USD on default markets (BTC, ETH, SOL, major stocks/indices/FX), up
  to 15,000,000; quota can also be bought via `POST /api/v1/buyVolumeQuota`
  at 0.0005 USDC per quota (500 USDC per 1,000,000) up to a 30,000,000
  balance.
  A quoter that requotes far more than it trades will run dry.
- **No modify.** A Quoter reprices with a cancel and a new order; the
  key's transactions run in nonce order, so the cancel can go before the
  order is acknowledged and never overtake it.
- **Minimum sizes are large on small markets:** on MON, at least 250 MON and
  10 USDC an order.
- **A lost connection, or a send whose reply never came, is recovered;
  anything that may leave the position wrong is fatal:** a fill the strategy
  did not place, a liquidation or deleverage of the account (a fill against
  another account's liquidation is an ordinary fill), or a position
  the fills do not explain after a reconnect. An order on another market
  stops startup.

Venue-neutral steps: [Running Live Strategies](../../operations/live-strategies.md).
Comparison with other venues: [Order Entry](README.md#comparison).
Market data: [Lighter Market Data](../market-data/lighter.md).

## Contents

- [Orders](#orders)
- [Fills and Fees](#fills-and-fees)
- [Position and Margin](#position-and-margin)
- [Startup and Shutdown](#startup-and-shutdown)
- [Failures and Recovery](#failures-and-recovery)
- [Configuration](#configuration)
- [Implementation Notes](#implementation-notes)
  - [Nonces](#nonces)
  - [Checked Live](#checked-live)

## Orders

- **Client order indexes**: each order carries one the venue picks before
  sending it (the run's start in milliseconds times 100, then a counter), and
  cancels name it. The key's transactions execute in nonce order, so a
  cancel can go out before Lighter acknowledges the order and still never
  overtake it.
- **Batching**: requests queued together go out as one `sendTxBatch` (at
  most 50 transactions), cancels first, each transaction with the key's next
  nonce. One batch is in flight at a time, so the nonces reach Lighter in
  order, and requests that arrive meanwhile wait for the next. A cancel (or
  the strategy's cancel-all) of an order still waiting removes it locally and
  is accepted at once: neither the order nor its cancel is sent, which saves
  nonces and REST budget. A batch counts as one request against the
  account's REST budget.
- **Speed bumps**: the whole batch waits for its slowest transaction, and a
  post-only order sent after a cancel waits for it. On Premium neither waits;
  on a Standard account a reprice lands 300 ms after it is sent.
- **No modify.** `price_change_mode: modify` is refused: the adapter sends
  no modify. `ModifyOrder` keeps the order's index rather than giving the
  new order its own, which the order manager's parent and child need, and on
  a Standard account it waits as long as a cancel.
- **`post_only` Quoters** send post-only orders; resting orders need not be
  post-only. A post-only order that would cross is cancelled by the matching
  engine (`canceled-post-only`): a rejection, counted toward the
  [submit-reject policy](../../architecture/prod-strategy-architecture.md#submit-rejects).
- **An IOC's unfilled remainder expires.**
- **Tick**: `tick_size` must be a whole number of the market's price tick
  (`10^-price_decimals`: 0.00001 on MON, about 10 bps). A price off the
  market's tick is rejected, never rounded.
- **Sizes** are whole steps of `10^-size_decimals` (0.1 MON), at least
  `min_base_amount` (250 MON) and worth at least `min_quote_amount` (10
  USDC). The strategy sizes reducing orders by these, and a simulation reads
  the same limits from the recording's market definition.
- **A price off the tick, an off-step size, or an order under the minimums
  fails fast**, before anything is sent: these count as local checks, so
  three in a row stop the strategy.
- **Send times**: each action record carries its batch's send start, once
  signed, and the API server's reply (`send_start_ts`,
  `send_done_ts`; see
  [Latency Timestamps](../../core-workflow/post-trade-analysis.md#latency-timestamps)),
  so the strategy writes it once the batch is answered.
- **Nothing else paces sends**: one over the account's rate limit or Volume
  Quota (error code `23000` on WebSocket, or HTTP 429 on REST) is rejected as
  `rate_limited`, which backs the strategy off the venue rather than stopping
  it.

## Fills and Fees

- **Acceptance**: an `account_orders` update (`open`), or the order's first
  trade, accepts an order.
- **Fills** come from `account_all_trades`, counted once each by trade ID.
  Each trade names our client order index, so it always finds its order.
- **Order end**: an update that ends an order (filled or cancelled) says how
  much of it filled; the order ends only once its trades add up to that. A
  cancel the strategy did not ask for, such as self-trade prevention, is
  reported as an expiry.
- **Fees** come from each trade's maker or taker rate (in millionths) times
  its notional, so there is no fee config: `maker_fee_bps` or
  `taker_fee_bps` is refused. A simulation defaults to a Premium account's
  0.4 / 2.8 bps; a Standard account pays none.

## Position and Margin

- **Margin mode and leverage** are the account's, as set on Lighter; the
  adapter does not change them.
- **One account, one strategy**: the account's position is the strategy's,
  so sub-accounts give strategies their own.
- **Starting position** is read from the account; see
  [Position At Startup](../../operations/live-strategies.md#position-at-startup).
- **Fatal**: a fill the strategy did not place, a liquidation or deleverage
  of the account (a fill against another account's liquidation is an
  ordinary fill), or a position the trades do not add up to; see
  [Failures and Recovery](#failures-and-recovery).

## Startup and Shutdown

Startup, before any order:

1. Reads the market from `orderBooks`, checks its instrument ID and the tick.
2. Reads the public key Lighter holds for the API key (`apikeys`) and stops
   unless it is this private key's.
3. Reads the key's transaction nonce (`nextNonce`).
4. Lists the account's orders on every market (`accountActiveOrders`). An
   order on another market stops startup. Cancels this market's by order
   index and reads the account again.
5. Reads the
   [account position](../../operations/live-strategies.md#position-at-startup).
6. Opens the websocket and subscribes to the account's `account_orders` on
   the market, `account_all_trades`, and `account_tx`, the private ones with
   an auth token the key signs.

Shutdown:

- **A graceful shutdown** cancels with one `CancelAllOrders` for the market
  (the `cancel_all` capability), after anything still queued. Lighter reports
  each order it removes as `canceled`, which ends each as `CancelAccepted`.
- **`shutdown_grace_secs`** (default 10) bounds the wait.
- **On a fatal, and dropping the venue with orders still open,** the venue
  reads the nonce and sends one cancel-all for the market.

## Failures and Recovery

- **A lost or silent connection, or a send whose outcome is unknown, is
  recovered.** The venue reconnects, reads the nonce again, cancels every
  order on the market with one cancel-all, settles each open order from the
  account's active and recently ended orders and its trade history, and
  checks the account's position against the trades it counted. Submits
  meanwhile are rejected.
- **The connection is replaced every 6 hours**, before its subscriptions'
  7-hour auth token runs out: a second connection subscribes, then the first
  closes.
- **Rejections**:
  - A batch the API server refuses consumed no nonce, so its orders are
    rejected (margin, rate limit: venue errors) and the next batch reuses the
    nonces.
  - A nonce refusal reads the nonce again.
  - A transaction the sequencer drops unapplied rejects its order and reads
    the nonce again.
  - One applied with an error (a duplicate client order index, an invalid
    price) consumed its nonce and rejects its order.
  - Rate limits and Volume Quota: error code `23000` (WebSocket) and HTTP 429
    (REST) are `rate_limited`, which backs the strategy off.
- **Fatal**, since the position may no longer match the venue: a fill the
  strategy did not place, a liquidation or deleverage of the account (a
  fill against another account's liquidation is an ordinary fill), an
  update or trade the order state cannot explain, a websocket error, our
  signature refused, a recovery that cannot settle an acknowledged order, or
  a position the trades do not add up to.
- **On a fatal**, the venue reads the nonce and sends one cancel-all for the
  market.
- **Jurisdictions**: Lighter refuses transactions from some jurisdictions,
  whatever the account.

## Configuration

```json
{
  "strategy_id": "Strategy:lighter_mon",
  "venue": {
    "type": "Lighter",
    "instrument": "LIGHTER.MONUSDCP",
    "tick_size": 0.00001,
    "market_index": 91,
    "account_index": 12345,
    "api_key_index": 4,
    "max_order_quantity": 5000,
    "max_order_quote_notional": 100
  }
}
```

- **`market_index`** is the market's index (91 for the MON perp), the native
  ID the recorder's recorded instruments entry lists. Startup reads the
  market's definition from `orderBooks` and checks that Lighter names it
  `instrument`. Spot markets are refused.
- **`account_index`** is the account traded (`accountsByL1Address` lists an
  address's accounts; the first is the master account). **`api_key_index`**
  is the API key's index on it.
- **`tick_size`** and sizes: see [Orders](#orders).
- **`private_key_env`** names the variable holding the API key's private
  key.
- **Optional**: `network` (`mainnet`, the default, or `testnet`) and
  `shutdown_grace_secs` (10). Unknown fields are rejected.
- **No fee keys**: `maker_fee_bps` and `taker_fee_bps` are refused.
- **`price_change_mode: modify`** is refused.

Funding and account:

- **Collateral**: deposit USDC to the account first; the venue does not
  deposit or transfer. It trades the account's margin mode and leverage as
  set on Lighter.
- **API key**: register one per strategy (`ChangePubKey`, signed once with
  the account's Ethereum key, as Lighter's SDKs do), and keep its private key
  only in the strategy's `--secrets-env` file. An API key can trade but not
  withdraw. Lighter can restrict a key to markets and IP addresses
  (`setApiKeyRestrictions`): do so.
- **Account tier**: Premium; see the introduction.
- **One account, one strategy**: use sub-accounts to give strategies their
  own positions.

## Implementation Notes

- **Code**: `crates/venues/src/lighter/`: `live.rs` and `live/` (session,
  recovery), `orders.rs` and `orders/`, `signing.rs` (Schnorr over ECgFp5),
  `tx.rs` (transactions), and `units.rs`. `crates/venues/src/lighter.rs` holds
  the market definition and naming rule shared with the recorder. Tests are
  in `order_entry_tests.rs`.
- **Capabilities** (`monte_core::venue_capabilities`, `LIGHTER`): client
  order indexes, no modify, cancels before the ack, fills report fees, and
  `cancel_all: true` (`CancelAllOrders` scoped to the market).
- **Tests**: the adapter is tested against a local stand-in for Lighter,
  built from its docs and SDKs. `live_venue_reports_each_order_a_cancel_all_removes`
  (`#[ignore]`, trades on mainnet) pins the shutdown cancel-all.

### Nonces

Two nonces must never repeat, and neither does:

- **The transaction nonce**, Lighter's sequence number per API key, comes
  from `nextNonce` at startup and one counter after it. A refusal that
  consumed none gives its nonces back; anything that leaves it unknown (a
  nonce refusal, a dropped transaction, a lost connection) reads it again
  before the next batch.
- **The signature nonce `k`** of each Schnorr signature. Two signatures that
  shared `k` over different messages would give away the API key, which is
  how unofficial Lighter signers leaked keys in November 2026. Each `k` is
  `SHA3-512(domain, key, message, 32 bytes from the OS) mod n`, so neither a
  failed random source nor a repeated message repeats it, and the signer
  refuses to sign if a `k` ever repeats. `R = k·G` repeats exactly when `k`
  does, so checking `k` covers `R`. Signatures are not verified before
  they are sent; the venue refuses one that does not verify, which stops
  the venue. The official signer draws `k` uniformly
  from Go's `crypto/rand`.

### Checked Live

This list was written on 2026-11-28 and may be out of date: real orders have
since been sent through the adapter, so items under "not yet checked" may
have been exercised.

On mainnet, at minimum size, from 2026-11-28
(`live_venue_reports_each_order_a_cancel_all_removes`):

- startup: the market and tick, the API key against the account's, and the
  position;
- post-only orders signed by our signer, accepted and acknowledged on
  `account_orders` with their client order index;
- the shutdown's one `CancelAllOrders`, and a `canceled` update for each
  order it removed.

Not yet checked live, as of that date:

- a refusal's body and HTTP status, a rate-limited send's HTTP 429, and
  that the hashes Lighter returns are ours;
- `account_all_trades` and `account_tx` payloads: the trade's client order
  indexes and fee rates, and `event_info`'s `ae`;
- fills and the position, post-only crossing (`canceled-post-only`), an IOC
  that partly fills, and the reject texts;
- a cancel of one order, the startup sweep of resting orders, recovery after
  a disconnect, and the 6-hourly connection renewal;
- the `accountInactiveOrders` and `trades` reads recovery uses (their
  pagination), and `account`'s position fields.
