# KURU2 Market Data

- **KURU2 is Kuru's second-generation spot protocol on Monad mainnet**
  (chain 143), with contracts, events, and an archive separate from
  [Kuru](kuru.md)'s. Everything we record comes from the chain's event logs.
- **Order by order, plus passive bands.** The recorder keeps a per-order book
  with raw on-chain sizes plus passive-band depth, which feeds both the
  archive and the live stream.
- **Two streams per market**: an event stream (`incremental`, one row per
  decoded record) and a snapshot stream (`snapshot`, the full book every
  minute).
- **Only finalized blocks are recorded**, so the archive and the `default`
  live stream are never reorganized away. A `proposed` channel publishes
  about 0.55 s sooner from proposed blocks.
- **The book cannot be read from the chain.** The contract has no per-order
  book view, so the recorder rebuilds the book from events alone, and a fresh
  archive must start at the markets' deployment. It checks the result
  against `getL2Book` once per window but cannot repair a difference.
- **`minSizeAfterBlock` stale-size caps are not modeled**, so an order using
  one can overstate depth.

Shared on-chain recording behavior (modes, windows, snapshots, resume,
finalized blocks, the proposed channel):
[On-chain Recording Engine](../../reference/market-data-spec/onchain-engine.md).
Order entry: [KURU2 Order Entry](../order-entry/kuru2.md).

## Contents

- [Instruments](#instruments)
- [Book and Trades](#book-and-trades)
  - [Events](#events)
  - [What Replay and Live Build](#what-replay-and-live-build)
  - [Clock](#clock)
- [Gaps and Validity](#gaps-and-validity)
  - [Seeding](#seeding)
  - [Verification Against the Chain](#verification-against-the-chain)
- [Recording and Development](#recording-and-development)
  - [Segments](#segments)
  - [Configuration](#configuration)

## Instruments

- **Native ID**: the market's OrderBook proxy address. Recorded instruments
  list OrderBook addresses,
  `{"instruments": [{"market_address": "0xc9dE..."}]}`.
- **Naming**: each market is resolved from its views (`getMarketParams`,
  `baseSizeMultiplier`, `passiveSpreadTicks`, `baseToken`, `quoteToken`, and
  the tokens' `symbol()` and `decimals()`) and named by the rule in
  `crates/venues/src/kuru2/definition.rs`: base token symbol, quote token
  symbol, with the zero base token named `MON` (`KURU2.MONUSDC`,
  `KURU2.XAUT0USDC`).
- **Scales come from the chain at startup**, not a config:
  `getMarketParams`, `baseSizeMultiplier`, `passiveSpreadTicks`, and the
  tokens' `decimals()`, checked against `quoteTokenDecimals`.
- **A wrong scale is refused.** A market whose `baseSizeMultiplier` and
  `size_precision` do not make one base unit would archive every price and
  size wrongly with no other symptom. `size_precision` is a decimal string in
  the definition, since it is a `uint96`.
- **Market definition**: every segment's header carries the definition under
  `market_definition`, including the tick size and passive spread replay
  needs for passive bands.
- **Quantities are in base units**, so KURU2 needs no
  `instrument-metadata.json` entry.
- **Older segments**: the ten USDC markets recorded before the header existed
  (MON, WETH, cbBTC, XAUt0, NVDAx, SPYx, QQQx, TSLAx, EWYx, ANTx) name theirs,
  with the units replay needs, through the market directory's
  `legacy-market.json` sidecar (see
  [market definitions](../../architecture/market-definitions.md#older-segments-sidecars)),
  which replay and the segment catalog read after the header.

## Book and Trades

### Events

The recorder fetches logs for each market address and decodes three events:

- **`BookUpdatesPacked`:** one record per order that rests (`BookLive`) or
  leaves the book without trading (`BookDelete`: cancel, replace, self-match
  cleanup), plus `OperationSentinel` records that only report an operation's
  outcome.
- **`TradesPacked`:** one record per maker fill, with the maker order's
  remaining size. An active record is the only record of a fill's depth
  change; a passive record is a fill against a passive band.
- **`PassiveBandUpdated`:** a passive band's new inventory. Its displayed bid
  at `lowPrice` and ask `passiveSpreadTicks * tickSize` above it are
  recomputed as the contract does.

Records apply in chain order: block number, transaction index, log index,
then the record's index within its log.

### What Replay and Live Build

- **KURU2 replays as `SourceExchange::Kuru2`.**
- **Book records:** a live one becomes an order add and a non-live one an
  order removal (generic `OrderBookUpdate`, as for Crystal).
- **Active trade records** become a combined trade-and-order update
  (`TradeOrderUpdate::Kuru2`) with the trade id, maker and taker account ids,
  and the maker fee. A zero remainder removes the whole order, including any
  dust the fill did not cover. So a trade and the depth it removed arrive
  together, in the same update.
- **Passive trade records** are a public trade only, since the band update
  already moved the book.
- **Passive depth** appears as synthetic orders `passive-bid-<lowPrice>` and
  `passive-ask-<lowPrice>`, listed after the active orders at their level in
  a snapshot.
- **On the live stream** the combined update is a `Kuru2TradeOrder`, with raw
  sizes as decimal strings because a `uint96` can exceed what a JSON number
  holds exactly. The live stream publishes on `md.kuru2.<symbol>.default`,
  for example `md.kuru2.monusdc.default`, and on `.proposed`.
- **Maker fills for order entry** come from this live stream; see
  [KURU2 Order Entry](../order-entry/kuru2.md#fills-and-fees).

### Clock

- **Packets run on receive time**: a following recorder stamps each block
  when it receives it and archives that as `receivedTimestampNs`; backfilled
  rows have none and replay on block time (`timestampNs`). Snapshots are
  stamped on the minute of block time. See
  [Timestamp Basis](../../reference/market-data-spec/README.md#timestamp-basis).
- **A block arrives about 2 s after its whole-second block time** on the
  `default` channel, since only finalized blocks are recorded.

## Gaps and Validity

- **Nothing is lost to a restart or disconnect.** The recorder re-fetches
  from its newest archived book snapshot and resumes into the same segment;
  the window boundaries do not move. See
  [Resume](../../reference/market-data-spec/onchain-engine.md#resume).
- **Any past range can be backfilled** by running the recorder with
  `END_BLOCK`, provided it can seed (below).
- **A quiet market sends nothing for minutes**: the recorder publishes only
  blocks that touch the market, plus a book snapshot every minute, so a live
  feed is stale only after 90 s without an envelope. See
  [Feed Validity](../../architecture/feed-validity.md).
- **No automatic reorg detection or rewind** is needed on the `default`
  channel, since only finalized blocks are recorded; the proposed channel
  resyncs on an abandoned proposal.

### Seeding

- **A fresh archive must start at or before the markets' deployment**, where
  an empty book is correct. The markets were created at blocks
  113639072–113639202 on 15 October 2026; the production service uses
  `START_BLOCK` 113639000.
- **ANTx came later**, at block 123023539 on 17 November 2026. An archive
  started before then has no ANTx snapshot, so backfill that market from its
  deployment before recording it live.
- **Every later run** seeds from the newest archived snapshot (for a bounded
  backfill, the newest at or before `START_BLOCK`) and replays the blocks
  after it.
- **A market with no snapshot** in an otherwise seeded archive starts empty,
  with a warning.
- **With no snapshot at all**, the recorder refuses a `START_BLOCK` after
  deployment (or none, which means the head), since an empty book there would
  miss every resting order. `ALLOW_EMPTY_BOOK_START=true` starts empty on
  purpose.
- **That deployment block is mainnet's.** The recorder reads the chain ID; on
  any other chain (testnet's block numbers are all below it) no
  `START_BLOCK` counts as before deployment, so an unseeded archive needs
  `ALLOW_EMPTY_BOOK_START=true`.
- **Replay** seeds from the latest snapshot at or before the requested start,
  then applies records after that snapshot's block, reading each
  `(block_number, transaction_index, log_index)` log from only the first file
  that contains it.

### Verification Against the Chain

- **Checked against the chain:** a replay of every event from deployment has
  matched `getL2Book`'s top five levels exactly on MON, XAUt0, and EWYx.
- **Once per window**, for blocks under ten minutes old, the top ten levels
  per side are compared with `getL2Book` at that block. A difference is
  logged but cannot be repaired from an aggregate view; a failed check never
  stops recording. A live feed on such a book is fresh and wrong, and is
  caught only if it crosses.
- **`minSizeAfterBlock` stale-size caps are not modeled.** The contract
  applies them without an event, so an order using one can overstate depth.
  The first such order in each market is logged.

## Recording and Development

Shared on-chain recorder settings, recorded-instruments lookup, and
environment: [On-chain Venue Recording](../../operations/recorder-setup/onchain.md).
The engine: [On-chain Recording Engine](../../reference/market-data-spec/onchain-engine.md).

- **Binary**: `kuru2_recorder` (package `algo-mm-market-data-recorder`), run
  as `algo-mm-recorder-kuru2.service` from the `recorders` entry in the
  production services config.
- **Code**: the recorder's venue, book, passive bands, archive, and replay
  parser are in `crates/market_data/src/kuru2/`; events are decoded with the
  packed codec in `algo_mm_venues::kuru2::packed`
  (`crates/venues/src/kuru2/packed.rs`), which order entry also uses.
- **Backfill**: run the recorder with `END_BLOCK`. A bounded backfill reads
  logs from the ClickHouse mirror when `CLICKHOUSE_URL` is set, which has no
  `eth_getLogs` range cap.

### Segments

```text
data/
  kuru2/
    incremental/
      <market_address>/
        YYYY/MM/DD/
          <segment_start_ns>_<segment_end_ns>.avro
    snapshot/
      <market_address>/
        YYYY/MM/DD/
          <segment_start_ns>_<segment_end_ns>.avro
```

- **`<market_address>`** is the lowercase hex OrderBook proxy address.
- **Incremental rows** are one decoded record each, sentinels included, with
  its `recordIndex` within the log. Values are raw contract units, so a row
  round-trips to the record exactly.
- **Snapshots** hold every resting order, by side, price, and queue position,
  and every passive band.
- **Schemas:**
  [kuru2_market_event.avsc](../../../crates/market_data/schemas/kuru2_market_event.avsc)
  and
  [kuru2_orderbook_snapshot.avsc](../../../crates/market_data/schemas/kuru2_orderbook_snapshot.avsc).

### Configuration

- **Backfills resolve markets as of `START_BLOCK`**, or as of `END_BLOCK` for
  a market deployed after `START_BLOCK`, which is how a fresh archive starting
  before deployment resolves its markets.
- **Data** is stored under `MARKET_DATA_ROOT/kuru2`.
- **Engine settings** apply: `START_BLOCK`, `END_BLOCK`, `FOLLOW`,
  `SEGMENT_SECONDS`, `BATCH_BLOCKS`, `AVRO_CODEC`, `AVRO_ZSTD_LEVEL`,
  `MARKET_DATA_SEGMENT_SPOOL` (required; `none` to run unregistered on
  purpose), `MARKET_DATA_RECORDED_INSTRUMENTS` (required; the path of a JSON
  file listing market addresses), and `NATS_URL`.
- **Keep `BATCH_BLOCKS` at or below 4096**, the engine's block-header cache;
  a larger batch skips the header prefetch. 2000 suits a backfill; production
  follows with 100.

| Variable | Effect |
| --- | --- |
| `KURU2_RPC_HTTP_URL` / `RPC_URL` | HTTP JSON-RPC endpoint; defaults to `https://rpc.monad.xyz`. |
| `KURU2_RPC_WS_URL` / `RPC_WEBSOCKET_URL` | Websocket endpoint for `monadNewHeads`; defaults to `wss://rpc.monad.xyz`. |
| `CLICKHOUSE_URL` | Optional log source for bounded backfills; empty opts out. |
