# KuCoin Market Data

- **We record KuCoin spot and linear perpetuals** (USDT- and USDC-settled).
- **Level book, incremental (UTA OBU).** The UTA WebSocket V2 `obu` channel
  (`depth: "increment@10ms"`, `rpiFilter: 0`) sends an immediate 500-level
  in-band venue snapshot on subscribe (`t: "snapshot"`) followed by
  `O`/`C`-sequenced incremental level changes every 10 ms (`t: "delta"`). The
  recorder keeps the local book and writes a full book image every minute so
  replay can seed close to any start time.
- **Perpetual sizes are contracts,** scaled to base units by the instrument's
  `instrument-metadata.json` multiplier (`unitSize`).
- **Trades do not reliably lead the book on futures.** On spot, `trade` arrives
  ~5 ms ahead of the 10 ms-aggregated `obu` update (`0%` `book_M > trade_M`); on
  linear perpetuals, ~10% of trades arrive after an `obu` update with a newer
  matching-engine timestamp (`book_M > trade_M`) and ~45% print inside the
  non-RPI BBO touch. Local trade book-cleaning
  (`SourceExchange::trades_lead_the_book`) is therefore **disabled**.
- **Nanosecond venue time and publish time.** UTA pushes both the
  matching-engine timestamp (`d.M`, stored in `timestampNs` and exposed as
  `venue_timestamp_ns` during replay) and the outer publish timestamp (`P`,
  preserved in `eventTimestampNs`) in Unix epoch nanoseconds.
- **Live-only.** KuCoin cannot be backfilled: a stopped recorder leaves a gap.

## Contents

- [Instruments](#instruments)
- [Book and Trades](#book-and-trades)
- [Gaps and Validity](#gaps-and-validity)
- [Recording and Development](#recording-and-development)

## Instruments

- **Native ID:** `{"category": "spot", "symbol": "BTC-USDT"}` for spot, or
  `{"category": "perp", "symbol": "XBTUSDTM"}` for linear perpetuals.
- **Instrument ID:**
  - Spot: base and quote joined without the hyphen (`KUCOIN.BTCUSDT`).
  - Linear perpetual: canonical base and quote plus `P`, mapping KuCoin's
    legacy `XBT` base currency spelling to `BTC` (`XBTUSDTM` ->
    `KUCOIN.BTCUSDTP`, `XBTUSDCM` -> `KUCOIN.BTCUSDCP`, `ETHUSDTM` ->
    `KUCOIN.ETHUSDTP`). Only exact `baseCurrency == "XBT"` maps to `"BTC"`;
    tokens such as `AIXBT` keep their spelling (`KUCOIN.AIXBTUSDTP`). Defined
    in `crates/venues/src/kucoin.rs`.
- **Market definition:** each segment's header carries `instrument`,
  `category`, `symbol`, `base`, `quote`, `tick_size`, `qty_step`,
  `contract_value` (`unitSize` on perpetuals), `min_size`, and `min_notional`
  under `market_definition`; see
  [Market Definitions](../../architecture/market-definitions.md).
- **Perpetual sizes are contracts.** Replay and live consumers scale them by
  the instrument's `instrument-metadata.json` multiplier, and by nothing else.
  The recorder refuses to start if a perpetual's `unitSize` is missing from or
  differs from `instrument-metadata.json`. Spot sizes are in base units and
  need no entry.
- **Which markets can be recorded:** the recorder resolves instruments from
  KuCoin's UTA REST endpoint
  (`GET /api/ua/v1/market/instrument?tradeType=SPOT|FUTURES`) and refuses
  unlisted symbols, inverse contracts (`isInverse: true`), dated delivery
  contracts (`contractType != "0"`), malformed pair names, or duplicate
  instrument names.

## Book and Trades

### The book

- **Venue channels:** `obu` (`depth: "increment@10ms"`, `rpiFilter: 0`) and
  `trade` on `wss://x-push-spot.kucoin.com` (`tradeType: "SPOT"`) and
  `wss://x-push-futures.kucoin.com` (`tradeType: "FUTURES"`). UTA public push
  endpoints require no connect token and deliver UTF-8 JSON payloads in
  WebSocket binary frames.
- **OBU (`increment@10ms`):** sends a 500-level-per-side venue snapshot on
  subscribe (`t: "snapshot"`, `O == C`) followed by 10 ms-aggregated
  incremental updates (`t: "delta"`) carrying `O` (`sequenceStart`) and `C`
  (`sequenceEnd`). KuCoin sends zero-size updates for levels that empty or fall
  outside the top 500.
- **Minute book images:** the recorder maintains a local book per market
  (shared `SequencedLocalBook`) and archives a full `Snapshot` row every minute
  (`timestampNs == receivedTimestampNs`, so `replay::venue_time` returns `None`,
  and `eventTimestampNs` is `null`).
- **Book depth cap:** the Engine caps KuCoin books to `max_book_depth_bps`
  (default 200 bps); see
  [How Much Book The Engine Keeps](../../concepts/market-data.md#how-much-book-the-engine-keeps).

### Trades

- **`trade` (`trade.SPOT` / `trade.FUTURES`)** pushes one trade object per
  message in real time with explicit `"buy"` / `"sell"` aggressor side, price
  `p`, size `q` (base units on spot, contracts on futures), matching-engine
  time `M`, and trade ID `ti` (falling back to event sequence `E`).
- **Retail Price Improvement (RPI) fills** are flagged by futures trades'
  `rpi` field, which the recorder archives as the trade payload's `rpi`
  (`null` on spot, which does not send it). The recorded `rpiFilter: 0` book
  never shows the RPI orders these trades fill. On 30 seconds of live
  `XBTUSDTM` and `ETHUSDTM` trades on 2026-12-07, 7 of 314 had `rpi: true`.
  Replay does not read the flag yet: it replays every trade as an order-book
  trade.
- **Trades without a positive price and size** are dropped by the normalizer
  (`level_events::is_print`), so replay and the live stream agree.

### Trades against the book

- **Spot trades lead; futures trades are mixed and print inside the non-RPI
  touch.** Measured on 20 seconds of live data on 2026-12-07 on `BTC-USDT`
  (n=158) and `XBTUSDTM` (n=203): on spot, 0.0% of trades arrived with
  `book_M > trade_M` (`trade` p50 `rx - M` 66.28 ms vs `obu` 71.22 ms). On
  futures, 9.9% (20/203) arrived with `book_M > trade_M` and 45.3% (92/203)
  printed inside the `rpiFilter: 0` BBO touch.
- **No local trade book-cleaning:** `SourceExchange::trades_lead_the_book` is
  `false` for KuCoin so late-arriving or inside-touch futures trades do not
  erroneously consume resting non-RPI liquidity.
- **In simulation,** KuCoin is currently market-data-only
  (`QueueModel::for_instrument` returns `None` until full level-queue
  measurements are established) and `supports_venue_time` is `false`. Live runs
  on the strategy's receive time.

### Clock

Replay runs on `receivedTimestampNs` (socket-read time) and populates
`venue_timestamp_ns` from KuCoin's nanosecond matching-engine timestamp (`d.M`).
The recorder also preserves KuCoin's outer publish timestamp (`P`) in
`eventTimestampNs` (`null` on synthetic minute book images). On live data
(2026-12-07), `P - M` was p50 7.01 ms / p99 17.30 ms on spot `obu`, p50 1.86 ms
/ p99 3.76 ms on spot `trade`, p50 4.18 ms / p99 24.07 ms on futures `obu`, and
p50 1.84 ms / p99 20.59 ms on futures `trade`.

### Venue stream and transport benchmark

KuCoin offers both **UTA WebSocket V2** direct push endpoints (`obu` at
`increment@10ms`, `depth=50`, `depth=1`) and **Classic WebSocket** endpoints
(token-authenticated via `POST /api/v1/bullet-public`, offering `/market/level2`,
`/spotMarket/level2Depth50`, `/contractMarket/level2`, and
`/contractMarket/level2Depth50`). We benchmarked them side by side on live
`BTC-USDT` spot and `XBTUSDTM` perpetual streams for 20 seconds each on
2026-12-07 from the same host:

| Category | Venue stream / transport | Rate (msg/s) | Avg size (B/msg) | `rx - M` p50 / p90 / p99 (ms) | `P - M` p50 / p99 (ms) |
| --- | --- | ---: | ---: | --- | --- |
| Spot | UTA `obu` (`increment@10ms`, 500 lvls) | 62.8 | 604 | 71.22 / 75.76 / 93.43 | 7.01 / 17.30 |
| Spot | UTA `obu` (`depth=50`, 100 ms) | 9.6 | 2566 | 69.60 / 77.99 / 102.27 | 4.09 / 37.00 |
| Spot | UTA `obu` (`depth=1`, BBO only) | 87.8 | 206 | 69.05 / 70.95 / 136.57 | 1.39 / 2.31 |
| Spot | UTA `trade` (real-time) | 8.3 | 178 | 66.28 / 68.37 / 69.98 | 1.86 / 3.76 |
| Spot | Classic `/market/level2` (unbatched) | 1050.8 | 268 | 65.99 / 67.27 / 179.60 | — |
| Spot | Classic `/spotMarket/level2Depth50` (100 ms) | 9.3 | 2543 | 72.83 / 81.25 / 105.45 | — |
| Perp | UTA `obu` (`increment@10ms`, 500 lvls) | 86.1 | 477 | 71.52 / 82.28 / 95.73 | 4.18 / 24.07 |
| Perp | UTA `obu` (`depth=50`, 100 ms) | 9.7 | 1826 | 75.73 / 83.51 / 94.09 | 11.23 / 29.43 |
| Perp | UTA `obu` (`depth=1`, BBO only) | 151.0 | 197 | 70.46 / 76.71 / 121.20 | 1.29 / 15.85 |
| Perp | UTA `trade` (real-time) | 10.5 | 176 | 69.48 / 78.33 / 87.88 | 1.84 / 20.59 |
| Perp | Classic `/contractMarket/level2` (unbatched) | 1984.9 | 184 | 69.23 / 76.33 / 269.29 | — |
| Perp | Classic `/contractMarket/level2Depth50` (100 ms) | 9.6 | 983 | 71.43 / 72.23 / 74.10 | — |

**Chosen venue stream:** UTA WebSocket V2 `obu` (`increment@10ms`, 500 levels) plus
`trade`.

- Compared with 100 ms `depth=50` snapshots (UTA or Classic), `increment@10ms`
  delivers 10x deeper books (500 vs 50 levels), 10x finer update cadence
  (10 ms vs 100 ms), 3.8-4.2x smaller messages, and 4.2 ms lower p50 latency on
  perpetuals.
- Compared with Classic unbatched `level2`, UTA `increment@10ms` avoids the
  17-23x higher message rate (1050-1985 msg/s per symbol), delivers nearly
  2-3x lower p99 latency (93-96 ms vs 180-269 ms), requires no `bullet-public`
  token refresh, and pushes an in-band WebSocket snapshot on subscribe —
  avoiding Classic Spot's authenticated REST full-snapshot requirement
  (`/api/v3/market/orderbook/level2` requires signed API credentials).
- UTA `obu` (`depth=1`) is BBO-only and lacks depth for depth-spread and book
  signals.

## Gaps and Validity

- **OBU sequence gaps:** on `O > prev_C + 1`, the recorder invalidates the
  market's local book, emits an empty `Snapshot` marker so live and replay
  consumers unseed the book, stops archiving incrementals for that market, and
  sends `UNSUBSCRIBE` + `SUBSCRIBE` on `obu` to trigger a fresh `snapshot`.
  Three consecutive gaps on one market exit the recorder with an error.
- **Feed seeding:** `SourceExchange::feed_waits_for_a_snapshot` is `true`
  because KuCoin writes a full venue snapshot on subscribe and a minute book
  image from its first recording.
- **Connection loss and silence:** the recorder sends application-level pings
  (`{"id": "...", "type": "ping"}`) every 18 s (matching KuCoin's `welcome`
  `pingInterval: 18000`). Any WebSocket error, EOF, `Close` frame, or 60 s of
  silence exits the recorder with an error so systemd restarts it and any
  recording gap shows in the segment filenames.

## Recording and Development

- **Binary:** `kucoin_recorder` (`crates/market_data/src/kucoin/`), run as one
  service unit per category (`KUCOIN_CATEGORY=spot` and `KUCOIN_CATEGORY=perp`).
- **Environment variables:**
  - `KUCOIN_CATEGORY`: `spot` or `perp` (required in production units).
  - `KUCOIN_OBU_DEPTH`: `increment@10ms` (default).
  - `KUCOIN_SPOT_WS_URL`, `KUCOIN_PERP_WS_URL`, `KUCOIN_WS_URL`,
    `KUCOIN_REST_URL`: optional endpoint overrides (tests default to local
    fakes).
  - Standard recorder vars: `MARKET_DATA_ROOT`, `MARKET_DATA_SEGMENT_SPOOL`,
    `MARKET_DATA_RECORDED_INSTRUMENTS`, `SEGMENT_SECONDS`, `AVRO_CODEC`.
- **On-disk layout:**
  `kucoin/<category>/events/<SYMBOL>/YYYY/MM/DD/<start>_<end>.avro`
  (for example `kucoin/spot/events/BTC-USDT/2026/12/07/...avro` and
  `kucoin/perp/events/XBTUSDTM/2026/12/07/...avro`).
- **Schema:** `crates/market_data/schemas/kucoin_market_event.avsc`, replayed
  via `crates/market_data/src/replay/kucoin.rs` and the shared `level_archive`
  reader.
- **Metadata check:**
  `PYTHONPATH=src python3 scripts/market_data/check_instrument_metadata.py --exchanges kucoin`
  verifies every `KUCOIN.*P` entry in `instrument-metadata.json` against
  KuCoin's live `/api/ua/v1/market/instrument?tradeType=FUTURES` `unitSize`.
