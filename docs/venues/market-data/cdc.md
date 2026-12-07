# Crypto.com (CDC) Market Data

- **We record Crypto.com Exchange spot pairs (`CCY_PAIR`) and linear perpetual
  swaps (`PERPETUAL_SWAP`).**
- **Level book, incremental (`SNAPSHOT_AND_UPDATE`).** The
  `book.<instrument_name>.50` channel sends a full 50-level venue snapshot on
  subscribe (`channel: "book"`) followed by `pu`/`u`-sequenced level deltas
  every 10 ms (`channel: "book.update"`). The recorder keeps the local book and
  writes a full book image every minute so replay can seed close to any start
  time.
- **Base-unit sizes.** Both spot pairs and perpetual swaps (`contract_size ==
  "1"`) report quantities in base units; `CDC` is in `BASE_UNIT_VENUES` and
  needs no `instrument-metadata.json` entry. Dated `FUTURE` contracts and any
  perpetual with `contract_size != "1"` are refused at startup.
- **Trades lead the book.** Public trades (`trade.<instrument_name>`) push
  immediately while book updates batch on a 10 ms cadence, so live trades
  arrive ahead of the book update that reflects them (the latest prior book
  update's `tt` trails `trade.t` by a median of 9 to 10 ms). Local trade
  book-cleaning (`SourceExchange::trades_lead_the_book`) is **enabled**. The
  simulator's level-queue model (`QueueModel`) is left disabled (`None`) until
  multi-hour recordings establish queue-model measurements.
- **Millisecond venue time plus publish time.** Book rows store Crypto.com's
  matching-engine last-update time (`tt`, falling back to `t`) in `timestampNs`
  (exposed as `venue_timestamp_ns` during replay) and the message publish time
  (`t`) in `eventTimestampNs`. Trade rows store trade execution time (`t`) in
  `timestampNs`.
- **Live-only.** Crypto.com cannot be backfilled: a stopped recorder leaves a
  gap.

## Contents

- [Instruments](#instruments)
- [Book and Trades](#book-and-trades)
- [Gaps and Validity](#gaps-and-validity)
- [Recording and Development](#recording-and-development)

## Instruments

- **Native ID:** `{"instrument_name": "BTC_USD"}` for spot, or
  `{"instrument_name": "BTCUSD-PERP"}` for a perpetual swap. Crypto.com's
  native `instrument_name` is globally unique across spot and perpetuals.
- **Instrument ID:** base and quote joined without separators, plus `P` for a
  perpetual (`CDC.BTCUSD` for `BTC_USD`, `CDC.BTCUSDT` for `BTC_USDT`,
  `CDC.BTCUSDP` for `BTCUSD-PERP`, `CDC.MONUSD` for `MON_USD`, `CDC.MONUSDP`
  for `MONUSD-PERP`), defined in `crates/venues/src/cdc.rs`.
- **Market definition:** each segment's header carries `instrument`, `kind`
  (`spot` or `perp`), `instrument_name`, `base`, `quote`, `tick_size`
  (`price_tick_size`), `qty_step` (`qty_tick_size`), `price_decimals`
  (`quote_decimals`), and `qty_decimals` (`quantity_decimals`) under
  `market_definition`; see
  [Market Definitions](../../architecture/market-definitions.md).
- **Which markets can be recorded:** the recorder resolves every entry against
  `GET https://api.crypto.com/exchange/v1/public/get-instruments` at startup
  and refuses unlisted symbols, dated `FUTURE` instruments, non-unit
  `contract_size`, unsafe directory characters (such as `@`), or duplicate
  instrument names.

## Book and Trades

### The book

- **Venue endpoint:** unified Exchange v1 public WebSocket
  `wss://stream.crypto.com/exchange/v1/market`.
- **Book channel (`book.<instrument_name>.50`):** subscribed with
  `book_subscription_type: "SNAPSHOT_AND_UPDATE"` and
  `book_update_frequency: 10` (10 ms). Sends a 50-level-per-side venue snapshot
  (`channel: "book"`) on subscribe followed by incremental deltas
  (`channel: "book.update"`) carrying `pu` (previous update ID) and `u`
  (current update ID). Zero-size levels remove the price level from the book.
- **Minute book images:** the recorder maintains a local book per market and
  archives a full `Snapshot` row every minute (`timestampNs ==
  receivedTimestampNs`, `eventTimestampNs == null`, so `replay::venue_time`
  returns `None`).
- **Book depth cap:** the Engine caps CDC books to `max_book_depth_bps`
  (default 200 bps); see
  [How Much Book The Engine Keeps](../../concepts/market-data.md#how-much-book-the-engine-keeps).

### Trades

- **`trade.<instrument_name>`** returns the last 50 historical trades in the
  initial subscribe reply (carrying the subscribe request's positive `id`) and
  then pushes live trades with `id: -1`. The recorder drops the initial
  historical reply (`id > 0`) and also guards against stale prints with
  `INITIAL_LOOKBACK_SECONDS` (default 5 s).
- **Side normalization:** Crypto.com reports `s` as the taker (aggressor) side
  (`"BUY"` / `"SELL"`).
- **Ordering within a batch:** Crypto.com sends multi-trade `data` arrays
  newest-first; the recorder reverses descending batches so trades are archived
  and published oldest-first.

### Trades against the book

- **Trades lead the book.** On the fixture recordings of `BTC_USD` (683
  trades) and `BTCUSD-PERP` (398 trades) from 2026-12-07, no trade arrived
  after a book update stamped later than the trade, and the next change at the
  traded level cut it in 82% of spot trades and 88% of perpetual trades. See
  [Handling Leading Trades](../../analysis/leading-trades.md#cdc)
  for the per-level breakdown.
- **Local trade book-cleaning:** `SourceExchange::trades_lead_the_book` is
  `true` for CDC.
- **In simulation:** CDC is market-data-only (`QueueModel` is `None`) until
  multi-hour level-queue measurements are established.

### Clock

Replay runs on `receivedTimestampNs` (socket-read time) and populates
`venue_timestamp_ns` from `timestampNs` (book `tt`, falling back to `t`; trade
`t`). Book publish time (`t`) is preserved in `eventTimestampNs` (`null` on
trades and synthetic minute images). `supports_venue_time` is `false` until
multi-hour recordings characterize clock stability and drift. Live runs on the
strategy's receive time.

### Venue stream and transport benchmark

Crypto.com Exchange v1 exposes `book.<instrument_name>.<depth>` in
`SNAPSHOT_AND_UPDATE` (delta) and `SNAPSHOT` (full periodic refresh) modes at
configurable depths and cadences. We benchmarked the available options side by
side on live `BTC_USD` and `BTCUSD-PERP` over 10 seconds on 2026-12-07 from the
same host:

| Subscription mode | Depth | Cadence (ms) | Messages (2 markets) | `rx - tt` p50 / p95 (ms) | `rx - t` p50 / p95 (ms) | Notes |
| --- | ---: | ---: | ---: | --- | --- | --- |
| `SNAPSHOT_AND_UPDATE` | 50 | 10 | 1,204 book + 89 trade | 78 / 92 | 72 / 87 | **Chosen:** deepest and fastest delta stream, 0 seq gaps |
| `SNAPSHOT_AND_UPDATE` | 10 | 10 | 1,166 book | 77 / 103 | 72 / 98 | Same latency as depth 50, 5x shallower |
| `SNAPSHOT_AND_UPDATE` | 50 | 100 | 141 book | 81 / 102 | 75 / 80 | 8.5x coarser cadence |
| `SNAPSHOT` | 50 | 500 | 32 book | 81 / 104 | 75 / 80 | 37x coarser cadence, loses intra-interval changes |
| `SNAPSHOT_AND_UPDATE` | 150 | 10 | 0 | — | — | Rejected (`code: 40003: Unsupported depth/interval combination`) |

**Chosen venue stream:** `book.<instrument_name>.50` with
`book_subscription_type: "SNAPSHOT_AND_UPDATE"` and `book_update_frequency: 10`,
plus `trade.<instrument_name>`.

## Gaps and Validity

- **Book sequence gaps:** on `pu != last_u` (for `u > last_u`), the recorder
  invalidates the market's local book, emits an empty-snapshot unseed marker so
  live and replay consumers hold the feed invalid until resynced, stops
  archiving deltas for that market, and sends `unsubscribe` + `subscribe` on
  `book.<instrument_name>.<depth>` to trigger a fresh full `book` snapshot.
  Three consecutive gaps on one market exit the recorder with an error.
  Stale/duplicate updates (`u <= last_u`, including no-change heartbeats) are
  ignored without resyncing.
- **Feed seeding:** `SourceExchange::feed_waits_for_a_snapshot` is `true`
  because CDC writes a full venue snapshot on subscribe and a minute book image
  from its first recording.
- **Heartbeats and silence:** Crypto.com sends `public/heartbeat` roughly every
  30 s; the recorder replies immediately with `public/respond-heartbeat`. Any
  WebSocket error, EOF, `Close` frame, or 90 s of silence exits the recorder
  with an error so systemd restarts it and any recording gap shows in the
  segment filenames.

## Recording and Development

- **Binary:** `cdc_recorder` (`crates/market_data/src/cdc/`), run as one
  service unit (`monte-recorder-cdc.service`) on the unified WebSocket.
- **Startup delay:** waits 1 s after connecting before sending subscribe
  requests, per Crypto.com's WebSocket calendar-second rate-limit guidance.
- **Environment variables:**
  - `CDC_BOOK_DEPTH`: `50` (default) or `10`.
  - `CDC_BOOK_UPDATE_FREQUENCY_MS`: `10` (default), `100`, or `500`.
  - `CDC_WS_URL`, `CDC_REST_URL`: optional endpoint overrides (tests default to
    local fakes).
  - Standard recorder vars: `MARKET_DATA_ROOT`, `MARKET_DATA_SEGMENT_SPOOL`,
    `MARKET_DATA_RECORDED_INSTRUMENTS`, `SEGMENT_SECONDS`, `AVRO_CODEC`.
- **On-disk layout:**
  `cdc/events/<instrument_name>/YYYY/MM/DD/<start>_<end>.avro`
  (for example `cdc/events/BTC_USD/2026/12/07/...avro` and
  `cdc/events/BTCUSD-PERP/2026/12/07/...avro`).
- **Schema:** `crates/market_data/schemas/cdc_market_event.avsc`, replayed via
  `crates/market_data/src/replay/cdc.rs` and the shared `level_archive` reader.
