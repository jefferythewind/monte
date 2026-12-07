# Bitget Market Data

- **We record Bitget spot and USDT-settled linear perpetuals.**
- **Level book, incremental (`books50`).** Bitget v3 public WebSocket
  (`wss://ws.bitget.com/v3/ws/public`) sends a full 50-level-per-side venue
  snapshot on subscribe (`action: "snapshot"`) followed by `seq`/`pseq`-sequenced
  level changes every ~20 ms (`action: "update"`). The recorder keeps the local
  book and writes a full book image every minute so replay can seed close to any
  start time.
- **All sizes are in base units.** Both spot and USDT-settled linear perpetuals
  state order book and trade quantities directly in the base asset (`BASE_UNIT_VENUES`),
  so no `instrument-metadata.json` contract multiplier entries are needed.
- **Trades lead the book.** `publicTrade` publishes with ~1 ms venue lag while
  `books50` pushes on a 20 ms cadence, so trades reliably arrive before the book
  update that removes their liquidity. Local trade book-cleaning
  (`SourceExchange::trades_lead_the_book`) is **enabled**, and the simulator
  uses `QueueModel::Levels` with zero book lead.
- **Millisecond venue time.** `books50` (`data[].ts`) and `publicTrade`
  (`data[].T`) stamp matching-engine timestamps on one clock in `timestampNs`
  (exposed as `venue_timestamp_ns` during replay), and the outer envelope
  publish timestamp (`ts`) is preserved in `eventTimestampNs`.
- **Live-only.** Bitget cannot be backfilled: a stopped recorder leaves a gap.

## Contents

- [Instruments](#instruments)
- [Book and Trades](#book-and-trades)
- [Gaps and Validity](#gaps-and-validity)
- [Recording and Development](#recording-and-development)

## Instruments

- **Native ID:** `{"category": "spot" | "perp", "symbol": "BTCUSDT"}`. Spot and
  USDT perpetual markets share the same `BTCUSDT` spelling, so `category` is
  required.
- **Instrument ID:** the native symbol for spot, and the symbol plus `P` for a
  USDT perpetual (`BITGET.BTCUSDT` for spot, `BITGET.BTCUSDTP` for USDT
  perpetual), defined in `crates/venues/src/bitget.rs`.
- **Market definition:** resolved from `GET /api/v3/market/instruments`
  (`category=SPOT` or `category=USDT-FUTURES`). Each segment's header carries
  `instrument`, `category`, `symbol`, `base`, `quote`, `tick_size`, `qty_step`,
  `min_size`, and `min_notional` under `market_definition`; see
  [Market Definitions](../../architecture/market-definitions.md).
- **Base-unit sizing:** both spot and USDT-settled linear perpetuals report
  sizes directly in base units, so `BITGET` is in `BASE_UNIT_VENUES`.
- **Which markets can be recorded:** the recorder refuses unlisted symbols,
  delivery/non-perpetual contracts, non-USDT-settled perpetuals, invalid symbol
  spellings, or duplicate instrument names.

## Book and Trades

### The book

- **Venue channels:** `books50` (default, 20 ms cadence) or `books` (full depth,
  50 ms cadence) plus `publicTrade` on `wss://ws.bitget.com/v3/ws/public`, with
  `instType` set to `"spot"` or `"usdt-futures"`.
- **`books50`:** sends a 50-level-per-side venue snapshot immediately on
  subscribe (`action: "snapshot"`) and incremental diffs at ~20 ms cadence
  (~48–49 msg/s) carrying `seq` and `pseq` (previous sequence number). Bitget
  explicitly sends `"0"` sizes for levels that leave the top 50.
- **Minute book images:** the recorder maintains a local book per market and
  archives a full `Snapshot` row every minute (`timestampNs == receivedTimestampNs`,
  so `replay::venue_time` returns `None`, and `eventTimestampNs` is `null`).
- **Book depth cap:** the Engine caps Bitget books to `max_book_depth_bps`
  (default 200 bps); see
  [How Much Book The Engine Keeps](../../concepts/market-data.md#how-much-book-the-engine-keeps).

### Trades

- **`publicTrade`** emits `action: "update"` frames containing an array of trade
  objects (`i` trade ID, `p` price, `v` base-unit size, `S` `"buy"`/`"sell"`
  aggressor side, `T` fill timestamp in ms).
- **Chronological ordering:** Bitget sends multi-trade `publicTrade` arrays in
  reverse chronological order (newest first). The parser reverses each batch so
  rows are archived and published in chronological order.
- **Defensive snapshot filtering:** any `action: "snapshot"` frame on
  `publicTrade` is ignored so historical trades are never archived as live
  prints.
- **Trades without a positive price and size** are dropped by the normalizer
  (`level_events::is_print`), so replay and the live stream agree.

### Trades against the book

- **Trades lead the book.** Measured on live `BTCUSDT` spot and USDT perpetual
  streams on 2026-12-07: `publicTrade` publish lag (`outer_ts - T`) was 1 ms p50
  (2–5 ms p99), while `books50` pushes on a 20 ms cadence. Across 238 spot
  trades and 1,771 perpetual trades over 25 s each, 100.0% arrived with
  `T >= last_book_ts` (0.0% after the book update stamped past the trade).
- **Local trade book-cleaning:** `SourceExchange::trades_lead_the_book` is
  `true` for Bitget.
- **In simulation,** Bitget uses `QueueModel::Levels` with `images: false` and
  `book_lead_ns: 0`; see
  [Level Venue Measurements](../../concepts/simulator-fill-model/level-venue-measurements.md#bitget-spot-and-perpetual).

### Clock

Replay runs on `receivedTimestampNs` (socket-read time) and populates
`venue_timestamp_ns` from Bitget's millisecond inner event timestamp
(`data[].ts` for `books50`/`books`, `data[].T` for `publicTrade`). The recorder
also preserves Bitget's outer envelope publish timestamp (`ts`, ms) in
`eventTimestampNs` (`null` when absent on the wire or on synthetic minute
images). Book and trade timestamps share one matching-engine clock (outer
publish lag `pub - inner_ts` is 1–4 ms p50), and the venue-to-recorder delay
(`receivedTimestampNs - timestampNs`) grows in bursts: on the 2026-12-07 65 s
test recordings, trade delay was 59 / 91 / 105 ms (p50 / p90 / p99, 111 ms max)
on `BITGET.BTCUSDT` and 57 / 87 / 121 ms (300 ms max; book up to 308 ms max) on
`BITGET.BTCUSDTP`, with spot `books50` reaching 249 ms p99 in the live
benchmark below. Because both streams share one clock and the trip to the
recorder varies in bursts, `supports_venue_time` is `true` (same as Bybit and
OKX; see
[Venue Time](../../concepts/execution-and-simulator-semantics.md#venue-time)).
Live runs on the strategy's receive time.

### Venue stream and transport benchmark

Bitget exposes both v3 (`wss://ws.bitget.com/v3/ws/public`) and v2
(`wss://ws.bitget.com/v2/ws/public`) public WebSocket endpoints with multiple
depth channels (`books50`, `books`, `books5`, `books1`, `books15`). We
benchmarked them side by side on live `BTCUSDT` spot and USDT perpetual streams
for 25 seconds each on 2026-12-07 from the same host:

| Category | Venue stream / transport | Rate (msg/s) | Avg size (B/msg) | `rx - inner_ts` p50 / p90 / p99 (ms) | `pub - inner_ts` p50 / p99 (ms) | Depth (bids/asks) |
| --- | --- | ---: | ---: | --- | --- | --- |
| Spot | **v3 `books50` (20 ms, incremental)** | 47.8 | 587 | 91.0 / 142.0 / 249.0 | 4.0 / 7.0 | 50 / 50 |
| Spot | v3 `books` (50 ms, incremental) | 19.4 | 1305 | 79.0 / 91.0 / 154.0 | 4.0 / 5.0 | 1000 / 1000 |
| Spot | v3 `books5` (10 ms, snapshot) | 60.0 | 409 | 74.0 / 87.0 / 117.0 | 1.0 / 4.0 | 5 / 5 |
| Spot | v3 `books1` (1 ms, snapshot) | 97.2 | 222 | 93.0 / 142.0 / 333.0 | 2.0 / 6.0 | 1 / 1 |
| Spot | v2 `books` (50 ms, incremental) | 19.5 | 1090 | 82.0 / 101.0 / 168.0 | 2.0 / 5.0 | 500 / 500 |
| Spot | v2 `books15` (100 ms, snapshot) | 9.9 | 885 | 98.0 / 168.0 / 252.0 | 2.0 / 4.0 | 15 / 15 |
| Perp | **v3 `books50` (20 ms, incremental)** | 48.6 | 734 | 76.0 / 89.0 / 117.0 | 2.0 / 4.0 | 50 / 50 |
| Perp | v3 `books` (50 ms, incremental) | 19.6 | 2735 | 72.0 / 106.0 / 182.0 | 3.0 / 5.0 | 1000 / 1000 |
| Perp | v3 `books5` (10 ms, snapshot) | 80.5 | 387 | 70.0 / 81.0 / 102.0 | 1.0 / 3.0 | 5 / 5 |
| Perp | v3 `books1` (1 ms, snapshot) | 248.8 | 224 | 81.0 / 100.0 / 127.0 | 1.0 / 4.0 | 1 / 1 |
| Perp | v2 `books` (100 ms, incremental) | 9.8 | 4397 | 78.0 / 94.0 / 201.0 | 2.0 / 5.0 | 500 / 500 |
| Perp | v2 `books15` (100 ms, snapshot) | 9.3 | 803 | 74.0 / 99.0 / 229.0 | 2.0 / 4.0 | 15 / 15 |

**Chosen venue stream:** v3 `books50` (20 ms cadence, 50-level-per-side incremental with
`seq`/`pseq`) plus `publicTrade` on `wss://ws.bitget.com/v3/ws/public`.

- `books50` delivers 2.5× higher update cadence than v3 `books` (20 ms vs 50 ms)
  and 5× higher cadence than v2 `books` on USDT perpetuals (20 ms vs 100 ms),
  with ~55–73% smaller messages than v3 `books` and full 50-level depth per side
  (versus 1 or 5 levels on `books1`/`books5`).
- Both `books50` and `books` observed 0 sequence gaps and 0 crossed/locked books
  during benchmarking; `BITGET_BOOK_CHANNEL=books` can be selected if 1000-level
  depth is needed at 50 ms cadence.

## Gaps and Validity

- **`seq`/`pseq` sequence gaps:** on `action: "update"` where `pseq != last_seq`,
  the recorder invalidates the market's local book, stops archiving incrementals
  for that market, and sends `unsubscribe` + `subscribe` on the book topic to
  trigger a fresh `action: "snapshot"`. Three consecutive gaps on one market
  exit the recorder with an error.
- **Feed seeding:** `SourceExchange::feed_waits_for_a_snapshot` is `true`
  because Bitget writes a full venue snapshot on subscribe and a minute book
  image from its first recording.
- **Connection loss and silence:** any WebSocket error, EOF, `Close` frame, or
  60 s of silence exits the recorder with an error so systemd restarts it and
  any recording gap shows in the segment filenames. Heartbeats send plain-text
  `"ping"` every 20 s and accept `"pong"`.

## Recording and Development

- **Binary:** `bitget_recorder` (`crates/market_data/src/bitget/`), run as one
  service unit per category (`BITGET_CATEGORY=spot` and `BITGET_CATEGORY=perp`).
- **Environment variables:**
  - `BITGET_CATEGORY`: `spot` or `perp` (required in production units).
  - `BITGET_BOOK_CHANNEL`: `books50` (default, 20 ms cadence, 50 levels) or
    `books` (50 ms cadence, full depth).
  - `BITGET_SPOT_WS_URL`, `BITGET_PERP_WS_URL`, `BITGET_WS_URL`,
    `BITGET_REST_URL`: optional endpoint overrides (tests default to local fakes).
  - Standard recorder vars: `MARKET_DATA_ROOT`, `MARKET_DATA_SEGMENT_SPOOL`,
    `MARKET_DATA_RECORDED_INSTRUMENTS`, `SEGMENT_SECONDS`, `AVRO_CODEC`.
- **On-disk layout:**
  `bitget/<category>/events/<SYMBOL>/YYYY/MM/DD/<start>_<end>.avro`
  (for example `bitget/perp/events/BTCUSDT/2026/12/07/...avro`).
- **Schema:** `crates/market_data/schemas/bitget_market_event.avsc`, replayed
  via `crates/market_data/src/replay/bitget.rs` and the shared `level_archive`
  reader.
