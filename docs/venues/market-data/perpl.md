# Perpl Market Data

- **Perpl is an on-chain perpetuals venue on Monad.** Everything we record
  comes from its exchange contract's event logs, read over Monad JSON-RPC.
- **Order by order.** The recorder keeps a derived order-by-order book per
  market, which feeds both the archive and the live stream.
- **Two streams per market**: an order event stream (`order_events`) and a
  snapshot stream (`orderbook_snapshots`, the full book every minute).
- **The event stream holds lifecycle events as well as book changes**:
  requests, failures, and position closes are recorded beside the events
  that move the book.
- **Orders can expire.** The recorder writes a synthetic `OrderExpired` row
  when an order's expiry block passes, though the chain logs nothing then.
- **Only finalized blocks are recorded**, so the archive and the `default`
  live stream are never reorganized away. A `proposed` channel publishes
  about 0.55 s sooner from proposed blocks.

Shared on-chain recording behavior (modes, windows, snapshots, resume,
finalized blocks, the proposed channel):
[On-chain Recording Engine](../../reference/market-data-spec/onchain-engine.md).
Order entry: [Perpl Order Entry](../order-entry/perpl.md).

## Contents

- [Instruments](#instruments)
- [Book and Trades](#book-and-trades)
  - [Events](#events)
  - [Expiry](#expiry)
  - [Queue Priority](#queue-priority)
  - [Clock](#clock)
- [Gaps and Validity](#gaps-and-validity)
  - [Seeding](#seeding)
- [Recording and Development](#recording-and-development)
  - [Segments](#segments)
  - [Order Event Schema](#order-event-schema)
  - [Snapshot Schema](#snapshot-schema)
  - [Configuration](#configuration)

## Instruments

- **Native ID**: the numeric Perpl market ID, the exchange's `perpId`.
  Recorded instruments list market IDs, `{"instruments": [{"market_id": 10}]}`.
- **Naming**: each is resolved on the exchange (`getPerpetualInfo`, and
  `getExchangeInfo` for the collateral) and named by the rule in
  `crates/venues/src/perpl/definition.rs`: `<BASE><COLLATERAL>P`, without a
  relisting's version (`SOL_v2` is `PERPL.SOLAUSDP`).
- **Paused perpetuals are skipped** with a warning, so a retired listing never
  takes its live one's name and one paused market never stops the others
  recording. A market paused at startup is recorded from the next restart or
  edit of the recorded instruments file.
- **Market definition**: every segment's header carries the definition under
  `market_definition`.
- **Quantities are in base units**, so Perpl needs no
  `instrument-metadata.json` entry.
- **Older segments** name their market through the market directory's
  `legacy-market.json` sidecar (see
  [market definitions](../../architecture/market-definitions.md#older-segments-sidecars)),
  which replay and the segment catalog read after the header.
- **Order entry** finds a market's `perpId` in
  `crates/market_data/config/perpl-market-ids.json`, not from the chain; see
  [Perpl Order Entry](../order-entry/perpl.md#configuration).

## Book and Trades

### Events

The recorder fetches logs for the exchange instance address and decodes:

- `OrderRequest` and `OrderRequestV2`
- `OrderPlaced`, `OrderChanged`, `OrderCancelled`, `OrderCancelledByAuthority`
- `MakerOrderFilled` and `MakerOrderFilledV2`
- `TakerOrderFilled` and `TakerOrderFilledV2`
- `ClearingOrder`
- `OrderPostFailed`, `UnableToCancelOrder`, `MakerOrderSettlementFailed`
- `OrderBatchCompleted`, `PositionClosed`

- **Chain order**: events apply by block number, transaction index, log
  index.
- **Within a transaction**, `OrderRequest` context fills in later order events
  that lack the full market or order context.
- **What moves the book**: for book state alone, apply `OrderPlaced`,
  `OrderChanged`, `OrderCancelled`, `OrderCancelledByAuthority`,
  `MakerOrderFilled`, relevant `ClearingOrder` rows,
  `MakerOrderSettlementFailed`, and synthetic `OrderExpired` rows. Treat the
  rest as diagnostics or trade and position context.
- **`ClearingRemainingOrderLockBeyondBalance`** is context, not a depth
  removal.
- **Replay** reads Perpl as `SourceExchange::Perpl`; a maker fill becomes a
  combined trade-and-order update (`TradeOrderUpdate::Perpl`), so a trade
  and the depth it removed arrive together.

### Expiry

- **`OrderPlaced` carries a nullable `expiryBlock`.** Legacy placements
  recover it from the preceding `OrderRequest` in the same transaction.
- **Synthetic `OrderExpired` rows** follow all real events in the expiry
  block, including blocks with no market logs, with transaction and log
  indices of `i64::MAX`.
- **An order is executable during its expiry block.** Snapshots before that
  block keep it.
- **Expired orders leave displayed depth**, but their metadata stays in
  `expired_orders.json` so a later change can recover the order's side.
- **Auxiliary events still advance the replay block clock.** Old files without
  expiry rows remove expired depth at the next known block; exact empty-block
  timing needs a rebuild.
- **Every path reports an expiry as `OrderExpired`:** live recording, replay
  of a recorded row, and replay pruning of an old file without one. The label
  does not depend on file vintage or mode. Like other removals it carries
  `order_qty_after` of zero.

### Queue Priority

Same-price quantity reductions keep FIFO priority; increases and price
changes lose it. Snapshots, replay, the live stream, and simulation all keep
this queue sequence.

### Clock

- **Packets run on receive time**: a following recorder stamps each block
  when it receives it and archives that as `receivedTimestampNs`; backfilled
  rows have none and replay on block time (`timestampNs`). Snapshots are
  stamped on the minute of block time. All timestamps are UTC. See
  [Timestamp Basis](../../reference/market-data-spec/README.md#timestamp-basis).
- **A block arrives about 2 s after its whole-second block time** on the
  `default` channel, since only finalized blocks are recorded.
- **The live stream** publishes on `md.perpl.<symbol>.default` and
  `.proposed`.

## Gaps and Validity

- **Nothing is lost to a restart or disconnect.** The recorder re-fetches
  from its newest archived book snapshot and resumes into the same segment;
  see [Resume](../../reference/market-data-spec/onchain-engine.md#resume).
- **Any past range can be backfilled**, and bounded backfills can run in
  parallel, since each seeds from a walk of the contract's book; see
  [Perpl backfill](../../operations/data-backfill/perpl.md).
- **Recorded history can be repaired**; see
  [Repairing recorded history](../../operations/data-backfill/perpl.md#repairing-recorded-history).
- **A quiet market sends nothing for minutes**: the recorder publishes only
  blocks that touch the market, plus a book snapshot every minute, so a live
  feed is stale only after 90 s without an envelope. See
  [Feed Validity](../../architecture/feed-validity.md).

### Seeding

There is no checkpoint of the book.

- **By default the recorder walks the contract's order book**
  (`PERPL_SEED_FROM_CHAIN`, on unless `false`): for a bounded backfill at the
  block before `START_BLOCK`, for a live resume at the block of the archive's
  newest snapshot, and for a fresh live start with an empty archive at the
  block before `START_BLOCK` (or before the finalized head when `START_BLOCK`
  is omitted).
- **If the walk is off or fails**, it seeds from the archive's newest
  snapshot.
- **A bounded backfill or fresh live start with a failed walk and an empty
  archive** refuses to start unless `ALLOW_EMPTY_BOOK_START=true`.
- **Expired-order metadata is the one state the archive cannot rebuild**: a
  later change names an expired order without its side or type. It is written
  to `MARKET_DATA_ROOT/perpl/checkpoint/expired_orders.json` after each window
  is published and loaded into every seeded book.

## Recording and Development

Shared on-chain recorder settings, recorded-instruments lookup, and
environment: [On-chain Venue Recording](../../operations/recorder-setup/onchain.md).
The engine: [On-chain Recording Engine](../../reference/market-data-spec/onchain-engine.md).

- **Binary**: `perpl_recorder` (package `monte-market-data-recorder`), run
  as `monte-recorder-perpl.service` from the `recorders` entry in the
  production services config.
- **Code**: `crates/market_data/src/perpl/` (decoding, book, expiry,
  seeding, replay, and the snapshot check against the chain in `verify.rs`).
- **Backfill**: `backfill.py --exchange perpl`, or the recorder with
  `END_BLOCK`; parallel ranges, RPC needs, validation, and repairs are in
  [Perpl backfill](../../operations/data-backfill/perpl.md).
- **Deploy consumers first when adding a `source_event_type`.**
  `OrderExpired` is a live `source_event_type` token, and the live consumer
  rejects tokens it does not know, so consumers must be rebuilt before a
  recorder that emits it is deployed.

### Segments

```text
data/
  perpl/
    order_events/
      <market_id>/
        YYYY/MM/DD/
          <segment_start_ns>_<segment_end_ns>.avro
    orderbook_snapshots/
      <market_id>/
        YYYY/MM/DD/
          <segment_start_ns>_<segment_end_ns>.avro
    checkpoint/
      expired_orders.json
```

- **`<market_id>`** is the numeric Perpl market id.
- **`YYYY/MM/DD`** is the segment start in UTC.
- **`expired_orders.json`** holds expired-order metadata; see
  [Seeding](#seeding).
- **Schemas:**
  [perpl_order_event.avsc](../../../crates/market_data/schemas/perpl_order_event.avsc)
  and
  [perpl_snapshot.avsc](../../../crates/market_data/schemas/perpl_snapshot.avsc).
- **OCF metadata** is the
  [engine's](../../reference/market-data-spec/onchain-engine.md#ocf-metadata):
  `exchange` is `PERPL`, `instrument` such as `PERPL.MONAUSDP`, and `market`
  the numeric market id.

### Order Event Schema

Each row has one `eventType`, common block and log fields, `marketId` and
`symbol`, and one payload. Which rows move the book is in
[Events](#events).

### Snapshot Schema

The full order-by-order book once per minute. Each row has
`snapshotTimestampNs`, `marketId`, `symbol`, the last included block and log
position, `bids`, and `asks`.

Each order has `orderId`, `accountId`, `orderType`, raw and display price, raw
and display lot size, optional expiry block, queue sequence, and the last
block and log position that updated it.

### Configuration

- **The exchange** is Perpl's mainnet deployment unless
  `PERPL_INSTANCE_ADDRESS` or `INSTANCE_ADDRESS` overrides it.
- **Data** is stored under `MARKET_DATA_ROOT/perpl`; `MARKET_DATA_ROOT` is
  required.

| Variable | Effect |
| --- | --- |
| `RPC_URL` / `HTTP_RPC_URL` | HTTP JSON-RPC endpoint; defaults to `https://rpc.monad.xyz`. |
| `RPC_WEBSOCKET_URL` / `WS_RPC_URL` | Websocket endpoint for live wakeups; defaults to `wss://rpc.monad.xyz`. |
| `CONFIRMATIONS` | Ignored, and logged as ignored; the recorder follows finalized blocks. |
| `START_BLOCK` | First block for a bounded backfill, required with `END_BLOCK`. Live, only the fallback when nothing is archived. |
| `END_BLOCK` | Final block for a bounded backfill. Omitted, the recorder runs live. |
| `WRITE_START_NS` | Optional inclusive persisted timestamp lower bound. |
| `WRITE_END_NS` | Optional exclusive persisted timestamp upper bound. |
| `SEGMENT_SECONDS` | File rotation interval; default 900. |
| `BATCH_BLOCKS` | Blocks per log request; default 100. |
| `AVRO_CODEC` | Avro OCF codec. |
| `AVRO_ZSTD_LEVEL` | Optional zstandard level, 1 to 22; default 3. |
| `MARKET_DATA_SEGMENT_SPOOL` | Required; `none` to run unregistered on purpose. |
| `MARKET_DATA_RECORDED_INSTRUMENTS` | Required; path of a JSON file, `{"instruments": [...]}`, listing market IDs. |
| `PERPL_SEED_FROM_CHAIN` | `false` seeds from the archive only. |
| `RPC_TIMEOUT_SECS` | HTTP/websocket RPC timeout. |
| `CLICKHOUSE_URL` | Optional historical log source for bounded backfills. |
