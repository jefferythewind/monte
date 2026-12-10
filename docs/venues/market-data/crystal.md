# Crystal Market Data

- **Crystal is an on-chain spot venue on Monad.** Everything we record comes
  from its router's event logs and on-chain order queues.
- **Order by order.** The recorder keeps a per-order book with raw on-chain
  sizes, which feeds both the archive and the live stream.
- **Two streams per market**: an event stream (`incremental`) and a snapshot
  stream (`snapshot`, the full book every minute).
- **The book is read from the chain and repaired.** The recorder seeds by
  walking the contract's on-chain FIFO order queues, and at each window
  boundary replaces its book with a fresh walk if they differ.
- **CLOB only**: any AMM depth is not represented.
- **Bid sizes are stored in quote units**, ask sizes in base units; replay
  converts both to base units.
- **Only finalized blocks are recorded**, so the archive and the `default`
  live stream are never reorganized away. A `proposed` channel publishes
  about 0.55 s sooner from proposed blocks.

Shared on-chain recording behavior (modes, windows, snapshots, resume,
finalized blocks, the proposed channel):
[On-chain Recording Engine](../../reference/market-data-spec/onchain-engine.md).
Order entry: [Crystal Order Entry](../order-entry/crystal.md).

## Contents

- [Instruments](#instruments)
- [Book and Trades](#book-and-trades)
  - [Events](#events)
  - [What Replay and Live Build](#what-replay-and-live-build)
  - [Clock](#clock)
- [Gaps and Validity](#gaps-and-validity)
  - [Seeding and Verification](#seeding-and-verification)
- [Recording and Development](#recording-and-development)
  - [Segments](#segments)
  - [Configuration](#configuration)

## Instruments

- **Native ID**: the Crystal market contract address. Recorded instruments
  list market addresses,
  `{"instruments": [{"market_address": "0x39fA..."}]}`.
- **Naming**: each is resolved on the router (`getMarket`, the tokens'
  `symbol()` and `decimals()`) and named by the rule in
  `crates/venues/src/crystal/definition.rs`: base token symbol, quote token
  symbol, with the router's wrapped native token (`weth()`) named `MON`.
- **Market definition**: every segment's header carries the definition under
  `market_definition`.
- **Quantities are in base units** after replay's conversion, so Crystal
  needs no `instrument-metadata.json` entry.
- **Older segments** name their market through the market directory's
  `legacy-market.json` sidecar (see
  [market definitions](../../architecture/market-definitions.md#older-segments-sidecars)),
  which replay and the segment catalog read after the header.

## Book and Trades

### Events

The recorder fetches logs for the router address, filtered to each market,
and decodes two order-by-order events, each carrying the maker order id:

- **`OrdersUpdated`:** batched per transaction; each entry is an order place,
  cancel, or size decrease.
- **`Fill`:** one per maker order a taker consumes, with the remaining order
  size and the fill quantity.

Other rules:

- **The aggregate `Trade` log is dropped**: per-`Fill` trades carry the same
  volume order by order.
- **Order:** events apply in chain order, block number then log index.
- **Order ids** are the on-chain order pointer. Cloid orders encode
  `(cloid << 41) | userId`, matching the id field in the events.

### What Replay and Live Build

- **Crystal replays as `SourceExchange::Crystal`.**
- **`OrdersUpdated` entries** become order add, cancel, and decrease updates
  (generic `OrderBookUpdate`).
- **Each `Fill`** becomes a combined trade-and-order update
  (`TradeOrderUpdate::Crystal`), so a trade and the depth it removed arrive
  together.
- **Only CLOB orders are tracked**, so any AMM depth is not represented.
- **The live stream** publishes on `md.crystal.<symbol>.default`, for example
  `md.crystal.monusdc.default`, and on `.proposed`.
- **Order entry does not use these trades for fills**; it polls its own logs.
  See [Crystal Order Entry](../order-entry/crystal.md#fills-and-fees).

### Clock

- **Packets run on receive time**: a following recorder stamps each block
  when it receives it and archives that as `receivedTimestampNs`; backfilled
  rows have none and replay on block time (`timestampNs`). Snapshots are
  stamped on the minute of block time. See
  [Timestamp Basis](../../reference/market-data-spec/README.md#timestamp-basis).
- **A block arrives about 2 s after its whole-second block time** on the
  `default` channel, since only finalized blocks are recorded.

## Gaps and Validity

- **Nothing is lost to a restart or disconnect.** The recorder re-seeds from
  the chain and resumes into the same segment; see
  [Resume](../../reference/market-data-spec/onchain-engine.md#resume).
- **Any past range can be backfilled**, given an archive RPC endpoint; see
  [Crystal backfill](../../operations/data-backfill/crystal.md).
- **A quiet market sends nothing for minutes**: the recorder publishes only
  blocks that touch the market, plus a book snapshot every minute, so a live
  feed is stale only after 90 s without an envelope. A quiet Crystal MON
  market has gone over 5 minutes without an update. See
  [Feed Validity](../../architecture/feed-validity.md).

### Seeding and Verification

- **The seed walks each price level's on-chain FIFO queue:** `getPriceLevels`
  for occupied prices, then `getPriceLevel.fillNext` and each order's
  `fillAfter` via `getOrder` / `getOrderByCloid`.
- **Where:** for a bounded backfill, at the block before `START_BLOCK`. On a
  live resume, each market at the block of its own newest archived snapshot,
  with the engine holding back any market that is ahead. With nothing
  archived, a live run starts empty.
- **The walk asserts** that per-order sizes sum to the contract's aggregate at
  every level.
- **Every call is pinned to the block hash** and retried with backoff (1 s to
  16 s) when a node answers `Block requested not found`.
- **At each window boundary** (for recent blocks) the walked range of the book
  is compared with a fresh walk, under a 10 s engine deadline. A difference is
  logged, and the walk replaces the book before the window is published, so the
  next window's first snapshot carries the repair. Old blocks are skipped, and
  RPC errors or timeouts are logged without stopping recording.
- **The walk is bounded**: 100 ticks from the best price and 100 levels per
  side by default (`CRYSTAL_DISTANCE`, `CRYSTAL_MAX_LEVELS`), plus a 1,000-order
  cap during window-boundary verification (and a 100,000-order cycle guard
  during initial seeding).
- **Replay** seeds from the latest snapshot at or before the requested start
  (for signal sampling, `init_ts`), then applies events after that snapshot's
  block, reading each `(block_number, log_index)` log from only the first file
  that contains it.

## Recording and Development

Shared on-chain recorder settings, recorded-instruments lookup, and
environment: [On-chain Venue Recording](../../operations/recorder-setup/onchain.md).
The engine: [On-chain Recording Engine](../../reference/market-data-spec/onchain-engine.md).

- **Binary**: `crystal_recorder` (package `monte-market-data-recorder`),
  run as `monte-recorder-crystal.service` from the `recorders` entry in the
  production services config.
- **Code**: `crates/market_data/src/crystal/` (decoding, the event book, the
  seed walk, normalization, and replay).
- **Backfill**: run the recorder with `END_BLOCK`; commands, RPC needs,
  validation, and test coverage are in
  [Crystal backfill](../../operations/data-backfill/crystal.md).
- **Batching:** log requests are chunked to `BATCH_BLOCKS` blocks because the
  RPC caps the `eth_getLogs` range.

### Segments

```text
data/
  crystal/
    incremental/
      <market_address>/
        YYYY/MM/DD/
          <segment_start_ns>_<segment_end_ns>.avro
    snapshot/
      <market_address>/
        YYYY/MM/DD/
          <segment_start_ns>_<segment_end_ns>.avro
```

- **`<market_address>`** is the lowercase hex market contract address.
- **Schemas:**
  [crystal_market_event.avsc](../../../crates/market_data/schemas/crystal_market_event.avsc)
  and
  [crystal_orderbook_snapshot.avsc](../../../crates/market_data/schemas/crystal_orderbook_snapshot.avsc).
- **Sizes are raw venue units:** quote-denominated for bids, base-denominated
  for asks. Replay converts them to base units with the market decimals.
- **Snapshot orders** are listed by side, price, and queue position.

### Configuration

- **The router** is Crystal's mainnet router unless `CRYSTAL_ROUTER_ADDRESS`
  overrides it.
- **Data** is stored under `MARKET_DATA_ROOT/crystal`.
- **Engine settings** apply: `START_BLOCK`, `END_BLOCK`, `FOLLOW`,
  `SEGMENT_SECONDS`, `BATCH_BLOCKS`, `AVRO_CODEC`, `AVRO_ZSTD_LEVEL`,
  `MARKET_DATA_SEGMENT_SPOOL` (required; `none` to run unregistered on
  purpose), `MARKET_DATA_RECORDED_INSTRUMENTS` (required; the path of a JSON
  file listing market addresses), and `NATS_URL`.

| Variable | Effect |
| --- | --- |
| `CRYSTAL_DISTANCE`, `CRYSTAL_MAX_LEVELS` | How far the book walk reads, in ticks from the best price and in levels per side. Both default to 100. |
| `CRYSTAL_RPC_HTTP_URL` / `RPC_URL` | HTTP JSON-RPC endpoint; defaults to `https://rpc.monad.xyz`. Backfills need an archive endpoint that serves historical state for the seed walk. |
| `CRYSTAL_RPC_WS_URL` / `RPC_WEBSOCKET_URL` | Websocket endpoint for `monadNewHeads`; defaults to `wss://rpc.monad.xyz`. |
| `CLICKHOUSE_URL` | Optional log source for bounded backfills; empty opts out. |
