# Live Market Data Recording Setup

This page describes the implemented live recorders.
The venue sections list repository defaults and overrides.
They do not guarantee that a public endpoint remains available.

Live-only venues:

- Binance
- Bybit
- Coinbase
- HelloTrade
- Hyperliquid
- Lighter
- OKX

The on-chain venues (Crystal, KURU2, Perpl, and Drake) backfill from chain
RPC; their storage contracts are in [SPEC.md](SPEC.md). Kuru is retired and
no longer recorded, but its contract is documented there too, for the archived
segments that still replay. Databento backfills from its historical API.
See [Data backfill](../../docs/operations/data-backfill.md).
For live-only venues, stopped recording leaves a gap.
An independent recording can supply the missing data.

## Contents

- [Recording Contract](#recording-contract)
- [Shared Environment](#shared-environment)
- [Venue Configs](#venue-configs)
  - [Databento](#databento)
  - [Binance](#binance)
  - [Lighter](#lighter)
  - [Bybit](#bybit)
  - [Coinbase](#coinbase)
  - [HelloTrade](#hellotrade)
  - [Hyperliquid](#hyperliquid)
  - [On-chain venues](#on-chain-venues)
  - [Kraken](#kraken)
  - [OKX](#okx)
- [Build And Smoke Test](#build-and-smoke-test)
- [Supervision Checklist](#supervision-checklist)
- [Finalizer And Repair](#finalizer-and-repair)
- [Replay Readiness](#replay-readiness)

## Recording Contract

The rotating WebSocket recorders and Databento use this contract.
The on-chain venues use the shared
[on-chain recording engine](SPEC.md#on-chain-recording-engine) instead.

Each rotating writer:

- Reads market definitions from a JSON config file, and records only its
  recorded instruments. `MARKET_DATA_RECORDED_INSTRUMENTS` is the path of a
  JSON file, `{"instruments": ["COINBASE.MONUSD"]}`, listing instrument IDs
  that config defines. There is no "all": the variable is required, and an ID
  the config does not define (or, in a one-category recorder, one of the
  other category) is a startup error. Hyperliquid lists coins instead and
  resolves its own markets; see [Hyperliquid](#hyperliquid).
- Reads `MARKET_DATA_ROOT` for the root output directory. `DATA_DIR` is accepted
  only as a legacy fallback.
- Writes Avro OCF event files under `MARKET_DATA_ROOT/<venue>/...`.
- Requires `MARKET_DATA_SEGMENT_SPOOL` and announces each finalized file to it
  (`none` records without registering).
- Takes an exclusive lock (`.writer.lock`) on `MARKET_DATA_ROOT/<venue>` at
  start, so a second recorder or backfill on the same tree fails. A recorder
  limited to one category (`BINANCE_CATEGORY`, `BYBIT_CATEGORY`,
  `OKX_CATEGORY`: `spot` or `perp`) takes the venue lock shared and
  `<venue>/<category>` exclusively, so the spot and perp processes run side by
  side but not beside a whole-venue writer or a second one of their category.
- Exits with an error when the venue closes its websocket, so the service
  manager restarts it. Production runs Binance, Bybit, and OKX as one unit per
  category: in one process, a connection that ended in one category was left
  unrecorded while the other kept the process alive.
- Queues Avro row appends onto bounded background writer threads before
  publishing to the live stream; rotation, shutdown, and clean exits wait for queued rows before
  finalizing files.
- Creates active files as `STARTNS.avro`.
- Starts the first CEX websocket file at the recording start timestamp.
- Rotates at even `SEGMENT_SECONDS` boundaries (default 900). For example,
  `SEGMENT_SECONDS=900` rotates at `:00`, `:15`, `:30`, and `:45`, so the first
  file after process start can be shorter than 15 minutes.
- Finalizes closed files as `STARTNS_STOPNS.avro`, where `STOPNS` is the
  window end, or for the last file of a run, the time the recorder stopped.
- Finalizes its open files on SIGINT or SIGTERM, at the time it stopped.
  systemd stops recorder units with SIGINT.
- Does not resume an earlier run's file after a restart mid-window: that file
  ends where the earlier run stopped and the new run's file starts where it
  began, so the gap shows in the names.
- At start, finalizes any `STARTNS.avro` an earlier run of the same market left
  open (a crash, a kill, a host restart), named for its last readable row. A
  half-written last block is dropped and the rows before it kept; a file with
  no readable rows is removed.

The finalizer binary is not part of the normal recording path. A healthy recorder
renames files itself whenever it rotates or stops, and on its next start it
finalizes files a crash left open. During an active
recording, the only expected `STARTNS.avro` files are the files currently open for
writing.

All timestamps are UTC epoch nanoseconds.

## Shared Environment

Export these values in the shell that starts the recording process:

```sh
export MARKET_DATA_ROOT=/data/market_data
export AVRO_CODEC=zstandard
export MARKET_DATA_SEGMENT_SPOOL=/data/algo-mm-segment-spool
```

Optional shared controls:

```sh
SEGMENT_SECONDS=900
RUN_SECONDS=60
INITIAL_LOOKBACK_SECONDS=5
MARKET_DATA_CONFIG_REFRESH_SECONDS=60
```

Notes:

- `SEGMENT_SECONDS` defaults to 900, the production setting, aligned to even
  15-minute UTC boundaries. Production services still set it explicitly.
- `MARKET_DATA_SEGMENT_SPOOL` is required; a recorder without it fails at
  start. Set it to `none` for a run that should not be registered, such as a
  smoke test.
- `MARKET_DATA_RECORDED_INSTRUMENTS` is required too, and is per recorder
  rather than shared: set it on each unit, never in a shared environment file.
  Generated units take it from each recorder's `instruments`; see
  [Deployment](../../docs/operations/deployment.md#recorded-instruments).
- Omit `RUN_SECONDS` for persistent recordings.
- `RUN_SECONDS` is useful for smoke tests.
- Recorders with config-refresh support check the file mtime every 60 seconds and
  parse changed configs in a background task. Set
  `MARKET_DATA_CONFIG_REFRESH_SECONDS` or `CONFIG_REFRESH_SECONDS` to tune that
  check interval, or set it to `0` to disable refresh. Refresh adds newly
  configured markets that the recorded instruments name to the running
  websocket subscription and opens matching recorders. Changing
  `MARKET_DATA_RECORDED_INSTRUMENTS` takes a restart. Removing markets or changing websocket/depth settings still requires
  a restart.
- `AVRO_CODEC` defaults to `zstandard`. Every recorder accepts `zstandard`,
  `zstd`, `deflate`, and `null`.
- `AVRO_ZSTD_LEVEL` sets the zstandard level, 1 to 22; unset uses zstd's
  default, 3. Setting it with any other codec is a startup error. Level 19
  writes about 20% fewer bytes than the default on exchange order books, for
  roughly ten times the compression CPU (about 0.2 of a core across every
  recorder in the busiest window measured). Compression runs on each
  recorder's writer thread, so it never holds up the feed, and zstd reads
  back at the same speed whatever the level.
- Prefer venue-specific config variables such as
  `KRAKEN_MARKET_DATA_CONFIG` over the generic `MARKET_DATA_CONFIG` when more
  than one recorder is supervised from the same environment.

## Venue Configs

Checked-in canonical configs live under
[config](config/). Use these as the starting point for production recordings.

| Venue | Binary | Config env var | Checked-in config |
| --- | --- | --- | --- |
| Binance | `binance_recorder` | none; lists categories and symbols, see [Binance](#binance) | [config/binance-market-data.json](config/binance-market-data.json), for replaying older segments |
| Bybit | `bybit_recorder` | none; lists categories and symbols, see [Bybit](#bybit) | [config/bybit-market-data.json](config/bybit-market-data.json), for replaying older segments |
| Coinbase | `coinbase_recorder` | none; lists product IDs, see [Coinbase](#coinbase) | [config/coinbase-market-data.json](config/coinbase-market-data.json), for replaying older segments |
| Crystal | `crystal_recorder` | none; lists market addresses, see [On-chain venues](#on-chain-venues) | [config/crystal-market-data.json](config/crystal-market-data.json), for replaying older segments |
| Databento | `databento_recorder` | none; lists raw symbols, see [Databento](#databento) | [config/databento-market-data.json](config/databento-market-data.json), for replaying older segments |
| Drake | `drake_recorder` | none; lists market IDs, see [On-chain venues](#on-chain-venues) | [config/drake-market-data.json](config/drake-market-data.json), for replaying older segments |
| HelloTrade | `hellotrade_recorder` | none; lists symbols, see [HelloTrade](#hellotrade) | [config/hellotrade-market-data.json](config/hellotrade-market-data.json), for replaying older segments |
| Hyperliquid | `hyperliquid_recorder` | none; lists coins, see [Hyperliquid](#hyperliquid) | [config/hyperliquid-market-data.json](config/hyperliquid-market-data.json), for replaying older segments |
| Kraken | `kraken_recorder` | none; lists pairs, see [Kraken](#kraken) | [config/kraken-market-data.json](config/kraken-market-data.json), for replaying older segments |
| KURU2 | `kuru2_recorder` | none; lists market addresses, see [On-chain venues](#on-chain-venues) | [config/kuru2-market-data.json](config/kuru2-market-data.json), for replaying older segments |
| Lighter | `lighter_recorder` | none; lists market indexes, see [Lighter](#lighter) | [config/lighter-market-data.json](config/lighter-market-data.json), for replaying older segments |
| OKX | `okx_recorder` | none; lists instrument IDs, see [OKX](#okx) | [config/okx-market-data.json](config/okx-market-data.json), for replaying older segments |
| Perpl | `perpl_recorder` | none; lists market IDs, see [On-chain venues](#on-chain-venues) | [config/perpl-market-data.json](config/perpl-market-data.json), for replaying older segments |

### Databento

Databento support records US equity data. Set `DATABENTO_API_KEY` in the
recorder environment. The recorder reads no checked-in config: its recorded
instruments file lists raw symbols, trimmed and uppercase, and nothing else:

```json
{ "instruments": [{ "raw_symbol": "SPY" }, { "raw_symbol": "QQQ" }] }
```

- `DATABENTO_DATASET` names the dataset (default `EQUS.MINI`, which every
  older segment was recorded from). It must be one of the US equity datasets
  in `EQUITY_DATASETS` (`crates/venues/src/databento.rs`), whose sizes are
  shares, so Databento instruments need no `instrument-metadata.json` entry.
- The instrument ID comes from the naming rule in
  `crates/venues/src/databento.rs`: the raw symbol keeping only letters and
  digits, `BRK.B` as `DATABENTO.BRKB`.
- Databento's only symbol lookup is its keyed historical API, so a symbol is
  not looked up before recording. Instead the live recorder exits with an
  error if the gateway reports it could not resolve a raw symbol, or has not
  sent a symbol mapping for every raw symbol 60 seconds after the session
  starts. A backfill's historical requests refuse such a symbol themselves.
- Each segment's header carries the market's definition as JSON under
  `market_definition`: instrument, raw symbol, dataset, kind, base, and
  quote. Replay and the segment catalog read it, so a symbol no checked-in
  config lists still replays and registers.

The recorder subscribes to Databento `MBP-1` for top-of-book updates and
`Trades` for public trade prints.

Databento also supports timestamp-range historical backfill through the
`databento_backfill` binary in `algo-mm-market-data-backfill`. The backfill
recorder uses `WRITE_START_NS` and `WRITE_END_NS`, writes the same Avro event files
as live recording, and does not use block, RPC, or checkpoint settings. It
backfills the raw symbols of the recorded instruments file
`MARKET_DATA_RECORDED_INSTRUMENTS` names, from the historical API at
`DATABENTO_HISTORICAL_URL` (default `https://hist.databento.com`).

Some Databento equity trade rows can report side `N`. The recorder stores that raw
unknown side in Avro. Live publish and historical replay infer a buy or sell side
from the current BBO, and then from the tick rule, so the shared trade signal
model can still emit signed trade signals.

The on-disk event stream is written as Avro OCF files under:

```text
MARKET_DATA_ROOT/
  databento/
    events/
      <raw_symbol>/
        YYYY/
          MM/
            DD/
              <segment_start_ns>.avro
              <segment_start_ns>_<stop_ns>.avro
```

The live bus source is `DATABENTO`. Older segments, named by the checked-in
config, include `DATABENTO.SPY`, `DATABENTO.QQQ`, `DATABENTO.EWY`,
`DATABENTO.SMH`, `DATABENTO.SGOV`, `DATABENTO.NVDA`, `DATABENTO.TSLA`, and
`DATABENTO.ANT`.

### Binance

Binance reads no checked-in config. Its recorded instruments file lists each
market by category and Binance symbol, since spot and USD-M list the same
symbols:

```json
{
  "instruments": [
    { "category": "spot", "symbol": "BTCUSDT" },
    { "category": "perp", "symbol": "BTCUSDT" }
  ]
}
```

- `category` is `spot` or `perp` (the USD-M perpetual). A unit with
  `BINANCE_CATEGORY` set refuses an entry of the other category.
- At startup, and whenever the file changes, the recorder looks each market
  up on `exchangeInfo` (spot `/api/v3`, USD-M `/fapi/v1`, under the REST URLs
  below) and refuses to start on a symbol the venue does not list, or a USD-M
  symbol that is not a quote-margined perpetual.
- The instrument ID comes from the naming rule in
  `crates/venues/src/binance.rs`: spot is the symbol (`BINANCE.BTCUSDT`), a
  perpetual the symbol and `P` (`BINANCE.BTCUSDTP`). The rule has no
  exceptions.
- Each segment's header carries the market's definition as JSON under
  `market_definition`: instrument, category, symbol, base, quote, tick size,
  and step size. Replay reads it, so a market no checked-in config lists
  still replays; the segment catalog names Binance partitions from their path.
  The checked-in `config/binance-market-data.json` only covers segments
  recorded before the header existed.
- Quantities are in base units, so Binance instruments need no
  `instrument-metadata.json` entry.

Env vars:

- `BINANCE_CATEGORY`
- `BINANCE_WS_URL`
- `BINANCE_SPOT_WS_URL`
- `BINANCE_USDM_WS_URL`
- `BINANCE_PERP_WS_URL`
- `BINANCE_BOOK_STREAM`
- `BINANCE_DEPTH_LEVELS`
- `BINANCE_DEPTH_INTERVAL`
- `BINANCE_SPOT_REST_URL`
- `BINANCE_USDM_REST_URL`
- `BINANCE_DEPTH_SNAPSHOT_LIMIT`

`BINANCE_BOOK_STREAM` is `diff` (the default) or `partial`; see
`docs/reference/binance-streams.md`. `BINANCE_DEPTH_LEVELS` applies to the
partial stream; the REST URLs also serve the diff stream's depth snapshots.

Defaults:

- spot websocket: `wss://stream.binance.com:9443`
- USD-M websocket: `wss://fstream.binance.com/public`
- book stream: `diff`
- depth levels: `20`
- depth interval: `100ms`
- spot REST: `https://api.binance.com`
- USD-M REST: `https://fapi.binance.com`
- depth snapshot limit: `1000`

Output:

```text
MARKET_DATA_ROOT/binance/<category>/events/<symbol>/YYYY/MM/DD/START_STOP.avro
```

### Lighter

Lighter reads no checked-in config. Its recorded instruments file lists
market indexes, and nothing else:

```json
{ "instruments": [{ "market_index": 91 }, { "market_index": 1 }] }
```

- At startup, and whenever the file changes, the recorder looks each index
  up on `orderBooks` (`LIGHTER_REST_URL`, default
  `https://mainnet.zklighter.elliot.ai`, path `/api/v1/orderBooks`) and refuses
  to start on an index the venue does not list, or on a market whose size
  `multiplier` is not 1, so Lighter quantities are always base units and its
  instruments need no `instrument-metadata.json` entry.
- The instrument ID comes from the naming rule in
  `crates/venues/src/lighter.rs`: a perp is `<SYMBOL>USDCP` (`91`, MON, is
  `LIGHTER.MONUSDCP`), a spot market `<BASE><QUOTE>` (`weETH/USDC` is
  `LIGHTER.WEETHUSDC`).
- Each segment's header carries the market's definition as JSON under
  `market_definition`: instrument, market index, kind, the venue's symbol,
  base, quote, and size and price decimals. Replay and the segment catalog
  read it, so a market no checked-in config lists still replays and
  registers.

Env overrides:

- `LIGHTER_WS_URL`

Defaults:

- websocket: `wss://mainnet.zklighter.elliot.ai/stream?readonly=true`

Notes:

- Market indexes can be looked up at `https://explorer.elliot.ai/api/markets`
  or the documented Lighter endpoint at
  `https://apidocs.lighter.xyz/reference/get_markets`.
- The recorder subscribes to `order_book/{market_index}` and
  `trade/{market_index}`. The order book channel sends an initial full snapshot
  followed by changed aggregate levels.

Output:

```text
MARKET_DATA_ROOT/lighter/<market_type>/events/<symbol>/YYYY/MM/DD/START_STOP.avro
```

`<symbol>` is a perp's base (`MON`) or a spot market's instrument symbol
(`WEETHUSDC`).

### Bybit

Bybit reads no checked-in config. Its recorded instruments file lists each
market by category and symbol, as Bybit's API does, since spot and linear
list the same symbols:

```json
{
  "instruments": [
    { "category": "spot", "symbol": "MONUSDT" },
    { "category": "linear", "symbol": "MONUSDT" }
  ]
}
```

- `category` is `spot` or `linear` (the perpetual). A unit with
  `BYBIT_CATEGORY` set refuses an entry of the other category.
- At startup, and whenever the file changes, the recorder looks each market
  up on `/v5/market/instruments-info` (`BYBIT_REST_URL`, default
  `https://api.bybit.com`) and refuses to start on a symbol the venue does not
  list, or a linear symbol that is not a perpetual settled in its quote.
- The instrument ID comes from the naming rule in
  `crates/venues/src/bybit.rs`: spot is the symbol (`BYBIT.MONUSDT`), a
  perpetual the symbol and `P` (`BYBIT.MONUSDTP`). The rule has no exceptions.
- Each segment's header carries the market's definition as JSON under
  `market_definition`: instrument, category, symbol, base, quote, tick size,
  and quantity step. Replay reads it, so a market no checked-in config lists
  still replays; the segment catalog names Bybit partitions from their path.
  The checked-in `config/bybit-market-data.json` only covers segments
  recorded before the header existed.
- Quantities are in base units, so Bybit instruments need no
  `instrument-metadata.json` entry.

Env vars:

- `BYBIT_CATEGORY`
- `BYBIT_REST_URL`
- `BYBIT_WS_URL`
- `BYBIT_SPOT_WS_URL`
- `BYBIT_LINEAR_WS_URL`
- `BYBIT_PERP_WS_URL`
- `BYBIT_ORDERBOOK_DEPTHS`, comma-separated: the book depths to merge, any
  of `1`, `50`, `200` and `1000`

Defaults:

- spot websocket: `wss://stream.bybit.com/v5/public/spot`
- linear websocket: `wss://stream.bybit.com/v5/public/linear`
- order book depths: `1,50,200,1000`, merged into one book; see
  `src/bybit/merged_book.rs`

Output:

```text
MARKET_DATA_ROOT/bybit/<category>/events/<symbol>/YYYY/MM/DD/START_STOP.avro
```

### Coinbase

Coinbase reads no checked-in config. Its recorded instruments file lists
product IDs, and nothing else:

```json
{ "instruments": [{ "product_id": "MON-USD" }, { "product_id": "BTC-USD" }] }
```

- At startup, and whenever the file changes, the recorder looks each product
  up on the products API (`COINBASE_REST_URL`, default
  `https://api.exchange.coinbase.com`, path `/products`) and refuses to start
  on a product the venue does not list. That API lists only spot products,
  whose sizes are base units, so Coinbase instruments need no
  `instrument-metadata.json` entry.
- The instrument ID comes from the naming rule in
  `crates/venues/src/coinbase.rs`: base then quote currency, `MON-USD` as
  `COINBASE.MONUSD`.
- Each segment's header carries the market's definition as JSON under
  `market_definition`: instrument, product ID, kind, base, quote, and price
  and size increments. Replay and the segment catalog read it, so a product
  no checked-in config lists still replays and registers.

Env override:

- `COINBASE_WS_URL`

Default websocket:

- `wss://advanced-trade-ws.coinbase.com`

The recorder subscribes to:

- `level2`
- `market_trades`
- `heartbeats`

Output:

```text
MARKET_DATA_ROOT/coinbase/events/<product_id>/YYYY/MM/DD/START_STOP.avro
```

### HelloTrade

HelloTrade recording uses the unauthenticated public WebSocket at
`wss://marketdata.app.hello.trade/ws` (`HELLOTRADE_WS_URL`). The recorder reads
no checked-in config. Its recorded instruments file lists HelloTrade symbols,
the `native_id` order entry trades, and nothing else:

```json
{ "instruments": [{ "native_id": "BTC" }, { "native_id": "NVDA" }] }
```

- At startup the recorder reads the `instruments` channel's listing on a
  connection of its own and refuses to start on a symbol the venue does not
  list, or on one carrying a contract size, so HelloTrade quantities are
  always in the underlying and its instruments need no
  `instrument-metadata.json` entry.
- The instrument ID comes from the naming rule in
  `crates/venues/src/hellotrade/market.rs`: symbol, quote currency, `P`, so
  `BTC` is `HELLOTRADE.BTCUSDCP`.
- Each segment's header carries the market's definition as JSON under
  `market_definition`: instrument, symbol, numeric ID, kind, base, quote, and
  price and quantity precisions. Replay and the segment catalog read it, so a
  symbol no checked-in config lists still replays and registers. The
  checked-in [config/hellotrade-market-data.json](config/hellotrade-market-data.json)
  only covers segments recorded before the header existed.

Run `hellotrade_recorder` with `MARKET_DATA_RECORDED_INSTRUMENTS`,
`MARKET_DATA_ROOT`, and `SEGMENT_SECONDS=900`. No API key is required.
`RUN_SECONDS` bounds a diagnostic run. `AVRO_CODEC` and `AVRO_ZSTD_LEVEL` work
as for the other recorders. The production service restarts on disconnect or stale feed, and SIGINT
flushes and finalizes files. Reconnection skips the initial recent-trade snapshot
until each symbol's zero-quantity boundary arrives, avoiding duplicate prints.

The recorder records 20-level order-book snapshots at the documented 100 ms
interval, live trades, snapshot boundaries, corrections, and instrument metadata.
Depth can be 1/5/10/20/100 (`HELLOTRADE_LEVELS`, default 20) and interval
100/1000/2000 ms (`HELLOTRADE_ORDERBOOK_INTERVAL_MS`, default 100).
Avro files are stored under `hellotrade/events/<raw_symbol>/YYYY/MM/DD/` and use
[schemas/hellotrade_market_event.avsc](schemas/hellotrade_market_event.avsc).
Each record has typed receive/source timestamps, session ID, sequence, symbol,
and checkpoint flag. A typed Avro union holds book levels (including order
counts), trades with inferred side and snapshot flag, snapshot-end markers,
trade corrections, or instrument metadata. No JSON event body is stored or
parsed during replay. Replay uses
**receive time**, preserving cross-channel causality. A book checkpoint seeds
new segments; checkpoint rows are explicitly marked. The usual finalized-file
spool registers canonical symbols in Postgres for upload and dashboard coverage.

The public trade feed provides neither aggressor side nor a unique trade ID.
Direction is inferred using the available BBO and tick rule, and stored in the
archive; a trade with no inferable direction is archived but omitted from signals.
Identical live prints are preserved rather than deduplicated by price/time.
Negative quantities are trade cancellations, never sell prints. They are retained
as typed correction records and reported as live status events. Historical replay
skips corrections and reports their count per instrument and requested interval.
Replay preserves trades as originally observed: it does not retract cancelled
trades or subtract their volume because the engine cannot undo earlier trades.
Corrections never generate trade signals or modify the snapshot book.
This feed is suitable for snapshot-based research, not exact order-level queue
reconstruction. There is no historical order-book backfill adapter.

For deterministic fixture generation, set `HELLOTRADE_INPUT_JSONL` to a recording
with `received_ns` and `message` per line. Offline mode disables live publication
and resolves the recorded symbols from the instrument listing the recording
opens with.
Use an isolated data root and no segment spool when generating test archives.

Sources: [books](https://docs.hello.trade/developer-tools/websocket-api/market-data/partial-order-book),
[trades](https://docs.hello.trade/developer-tools/websocket-api/market-data/live-trades).

### Hyperliquid

Hyperliquid reads no checked-in config. Its recorded instruments file lists
coins as Hyperliquid spells them, and nothing else:

```json
{
  "instruments": [
    { "coin": "MON" },
    { "coin": "xyz:ANT" },
    { "coin": "@107" }
  ]
}
```

- At startup, and whenever the file changes, the recorder looks each coin up
  on the info API (`HYPERLIQUID_INFO_URL`, default
  `https://api.hyperliquid.xyz/info`) and refuses to start on a coin the venue
  does not list.
- The instrument ID comes from the naming rule in
  `crates/venues/src/hyperliquid.rs`, never from the host, so every
  installation names a market the same way: a main-dex perp is
  `<BASE><COLLATERAL>P` (`MONUSDCP`), a builder-dex perp sits under its dex
  (`XYZ.TSLAUSDCP`, so `HYPERLIQUID.XYZ.TSLAUSDCP`), and a spot pair is `<BASE><QUOTE>` (`@107` is
  `HYPEUSDC`). The rule has no exceptions. `xyz:ANT` and `xyz:GOLD`, recorded
  before it as `ANTUSDCP` and `GOLDUSDCP`, are now `XYZ.ANTUSDCP` and
  `XYZ.GOLDUSDCP`; the checked-in config names their older segments the same
  way.
- Each segment's header carries the market's definition as JSON under
  `market_definition`: instrument, coin, kind, dex, base, quote, and size and
  price decimals. Replay and the segment catalog read it, so a market no
  checked-in config lists still replays and registers. The checked-in
  `config/hyperliquid-market-data.json` only covers segments recorded before
  the header existed.
- Quantities are in base units, so Hyperliquid instruments need no
  `instrument-metadata.json` entry.

Env override:

- `HYPERLIQUID_WS_URL`

Default websocket:

- `wss://api.hyperliquid.xyz/ws`

The recorder subscribes to:

- `l2Book`
- `bbo`
- `trades`

Output:

```text
MARKET_DATA_ROOT/hyperliquid/events/<coin>/YYYY/MM/DD/START_STOP.avro
```

### On-chain venues

KURU2, Crystal, Perpl, and Drake read no checked-in config. Each recorded
instruments file lists the venue's native IDs, and nothing else:

```json
{"instruments": [{"market_address": "0xc9dE998e272d59a19CEA3783C8dd44f87A86405D"}]}
{"instruments": [{"market_id": 10}, {"market_id": 31}]}
```

KURU2 and Crystal take `market_address` (the OrderBook proxy, or the Crystal
market); Perpl and Drake take `market_id` (the exchange's `perpId` or
`instId`).

- At startup the recorder reads each market's views on chain and refuses to
  start on one the venue does not list, or on two the naming rule gives one
  name. A bounded backfill reads them as of `START_BLOCK`, or as of
  `END_BLOCK` for a market deployed inside the range; following the chain, at
  the latest block. Drake also re-reads them whenever the file changes.
- The instrument ID comes from the venue's naming rule in `crates/venues`,
  never from the host:
  - KURU2 and Crystal: base token symbol, quote token symbol (`XAUt0`/`USDC`
    is `XAUT0USDC`). KURU2's zero base token, and the token Crystal's router
    names in `weth()`, are the native token, `MON`.
  - Perpl: base, collateral, `P`, without a relisting's version: `SOL_v2`
    is `SOLAUSDP`. A paused perpetual is refused, so an asset's retired
    listing never takes the name of its live one.
  - Drake: the chain names no asset, so the asset each market ID trades is
    listed in `ASSETS` in `crates/venues/src/drake.rs`; a new Drake market
    needs a line there (and an `instrument-metadata.json` entry). The base
    token's symbol must contain it. The name is `<ASSET>AUSDP`.
- Every segment of every stream carries the market's definition as JSON
  under `market_definition`: the native ID, kind, base and quote, and the
  scales replay needs. Replay and the segment catalog read it, so a market
  no checked-in config lists replays and registers. The checked-in configs
  only cover segments recorded before the header existed.
- Contract addresses are protocol constants with environment overrides:
  `CRYSTAL_ROUTER_ADDRESS`, `PERPL_INSTANCE_ADDRESS`,
  `DRAKE_TRADING_ADDRESS`, `DRAKE_COMMON_HELPER_ADDRESS`, and
  `DRAKE_PLATFORM_MANAGER_ADDRESS`. Crystal's book walk limits default to 100
  ticks and 100 levels (`CRYSTAL_DISTANCE`, `CRYSTAL_MAX_LEVELS`).
- KURU2, Crystal, and Perpl quantities are in base units, so their
  instruments need no `instrument-metadata.json` entry.

### Kraken

Kraken reads no checked-in config. Its recorded instruments file lists
websocket v2 pairs, and nothing else:

```json
{ "instruments": [{ "pair": "BTC/USD" }, { "pair": "USDC/USD" }] }
```

`pair` is Kraken's websocket v2 symbol, which is what the subscribe must
carry: v2 spells Bitcoin `BTC`, and `XBT/USD` is rejected with
`Currency pair not supported`. REST `AssetPairs` still reports the old
spelling in `altname` and `wsname`, but accepts the v2 pair as its `pair`
query and keys its answer by it.

- At startup, and whenever the file changes, the recorder looks each pair
  up on `AssetPairs` (`KRAKEN_REST_URL`, default `https://api.kraken.com`)
  and refuses to start on a pair the venue does not list, or one whose
  volume is not in base units (`lot` other than `unit`), so Kraken
  instruments need no `instrument-metadata.json` entry.
- The pair's price and quantity precisions are its `pair_decimals` and
  `lot_decimals` from that answer, never the host's: the recorder computes
  Kraken's book checksum at them, so a wrong value would fail every book
  message rather than mis-scale one.
- The instrument ID comes from the naming rule in
  `crates/venues/src/kraken.rs`: the v2 pair's base then quote, `BTC/USD` as
  `KRAKEN.BTCUSD`.
- Each segment's header carries the market's definition as JSON under
  `market_definition`: instrument, pair, kind, base, quote, and the two
  precisions. Replay and the segment catalog read it, so a pair no
  checked-in config lists still replays and registers.

Env overrides:

- `KRAKEN_WS_URL`
- `KRAKEN_BOOK_DEPTH`, one of 10, 25, 100, 500 or 1000 (default 1000)

Default websocket:

- `wss://ws.kraken.com/v2`

The recorder subscribes to:

- `book` at `KRAKEN_BOOK_DEPTH`, with a snapshot
- `trade` without its snapshot of recent trades, so a reconnect does not
  archive trades a second time

Output:

```text
MARKET_DATA_ROOT/kraken/events/<pair>/YYYY/MM/DD/START_STOP.avro
```

`<pair>` is the websocket symbol with `-` for `/`, so `USDC/USD` writes under
`USDC-USD`.

The recorder exits with an error on a Close frame, on a request Kraken
rejects, after 15 seconds with no message (Kraken sends a heartbeat every
second), and after three book checksum mismatches with no verified update
between them. Supervision restarts it; a single mismatch is recovered from by
resubscribing the pair for a new snapshot. See the Kraken section of
[SPEC.md](SPEC.md#kraken-spot-public-market-data).

### OKX

OKX reads no checked-in config. Its recorded instruments file lists OKX
instrument IDs; the kind comes from the ID, `-SWAP` for a perpetual swap:

```json
{
  "instruments": [
    { "inst_id": "MON-USDT" },
    { "inst_id": "MON-USDT-SWAP" }
  ]
}
```

- A unit with `OKX_CATEGORY` set (`spot` or `perp`) refuses an instrument of
  the other kind.
- At startup, and whenever the file changes, the recorder looks each
  instrument up on `/api/v5/public/instruments` (`OKX_REST_URL`, default
  `https://www.okx.com`) and refuses to start on one the venue does not list,
  an inverse swap, or an ID that does not spell its base and quote.
- The instrument ID comes from the naming rule in `crates/venues/src/okx.rs`:
  base and quote, and `P` for a swap, where a swap's base is the currency its
  contract is valued in (`XAU-USDT-SWAP` is `OKX.XAUUSDTP`). The rule has no
  exceptions.
- Each segment's header carries the market's definition as JSON under
  `market_definition`: instrument, instrument ID, kind, base, quote, tick and
  lot size, and a swap's contract value. Replay and the segment catalog read
  it, so a market no checked-in config lists still replays and registers. The
  checked-in `config/okx-market-data.json` only covers segments recorded
  before the header existed.
- Swap sizes are contracts. Replay scales them by the instrument's
  `instrument-metadata.json` multiplier, or for a swap without an entry, by
  the contract value in its segments' definition. Live consumers read only
  `instrument-metadata.json`, so a strategy trading a new swap off the live
  stream still needs its entry there.

Env vars:

- `OKX_CATEGORY`
- `OKX_REST_URL`
- `OKX_WS_URL`
- `OKX_BOOK_CHANNEL`: defaults to `books`; supported values are `books`,
  `books5`, `bbo-tbt`, `books50-l2-tbt`, and `books-l2-tbt`.

Default websocket:

- `wss://ws.okx.com:8443/ws/v5/public`

Output:

```text
MARKET_DATA_ROOT/okx/<category>/events/<inst_id>/YYYY/MM/DD/START_STOP.avro
```

## Build And Smoke Test

Build the recorder binaries:

```sh
cargo build -p algo-mm-market-data-recorder --release --bins
cargo build -p algo-mm-market-data-backfill --release --bin finalize_market_data_files
```

Smoke-test one venue with a short recording:

```sh
echo '{"instruments": [{"coin": "MON"}]}' > /tmp/smoke-instruments.json
MARKET_DATA_ROOT=/tmp/market_data-smoke \
MARKET_DATA_SEGMENT_SPOOL=none \
MARKET_DATA_RECORDED_INSTRUMENTS=/tmp/smoke-instruments.json \
AVRO_CODEC=null \
RUN_SECONDS=60 \
cargo run -q -p algo-mm-market-data-recorder --bin hyperliquid_recorder
```

Then confirm files were written and finalized:

```sh
find /tmp/market_data-smoke/hyperliquid -name '*.avro' -type f -print
cargo run -q -p algo-mm-market-data-backfill --bin finalize_market_data_files -- \
  --dry-run \
  --unfinalized-only \
  --root /tmp/market_data-smoke/hyperliquid
```

The `--dry-run` finalizer command is only an audit step here. It should report
nothing to recover after a normal `RUN_SECONDS` smoke test, because the recorder
should have finalized its own files before exiting. Leave `--unfinalized-only`
on: without it the finalizer would rename every file to its last row.

## Supervision Checklist

For each live-only venue:

1. Decide the exact instruments to record. Add a market to the venue JSON
   config only when it does not define it yet.
2. Build or deploy the corresponding recorder binary.
3. Configure a persistent process with:
   - `MARKET_DATA_ROOT`
   - `AVRO_CODEC`
   - `SEGMENT_SECONDS=900`
   - `MARKET_DATA_SEGMENT_SPOOL`
   - `MARKET_DATA_RECORDED_INSTRUMENTS`
   - the venue-specific config env var
   - any venue-specific websocket/depth overrides
4. Send stdout/stderr to durable logs.
5. Use a restart policy for crashes only; monitor restarts as data-gap events.
6. Run one recorder per venue tree, or per category of it. The writer lock
   makes a second one fail at start.
7. Alert when no Avro file has grown recently for an expected live market.
8. Alert on active `STARTNS.avro` files that are older than the current UTC day
   unless a recorder still has them open.

For the on-chain venues, see the
[on-chain recording engine](SPEC.md#on-chain-recording-engine). Omitting
`END_BLOCK` makes the recorder follow the chain. A bounded backfill sets
`START_BLOCK` and `END_BLOCK` (inclusive, already finalized) and exits after
writing the windows it closes; `END_BLOCK` without `START_BLOCK` is rejected.
When following, these recorders learn of finalized blocks from the websocket
`monadNewHeads` subscription (polling the finalized block when it is
unavailable), then fetch their logs through HTTP RPC before applying updates.

## Finalizer And Repair

New market data recordings do not need a separate finalizer job. On rotation, on
exit (including a `RUN_SECONDS` smoke test), and on SIGINT or SIGTERM, the
recorder closes and finalizes its active Avro files itself, and a recorder that
starts finalizes files an earlier run of its markets left open.

Use `finalize_market_data_files` only as a maintenance tool:

- to audit a recording tree with `--dry-run`
- to repair files left open by a crash, host restart, or external kill
- to migrate older live files whose start timestamp did not come from the first
  recorded event

If a process is killed, crashes, or the host restarts, active files can be left
as `STARTNS.avro`; the recorder finalizes its own on its next start. To repair
them without restarting it, or for a venue that is not running, use
`--unfinalized-only`. It only touches files named for their start alone, so
segments already registered and uploaded are never renamed; it keeps the
readable rows of a file with a torn last block and removes files with none.
Check with `--dry-run` first:

```sh
cargo run -q -p algo-mm-market-data-backfill --bin finalize_market_data_files -- \
  --apply \
  --unfinalized-only \
  --root "$MARKET_DATA_ROOT/<venue>"
```

Without `--unfinalized-only`, the finalizer renames every file whose stop does
not match its last row, including finalized ones that are already registered
and uploaded. Use that mode only on a tree that is not registered yet, such as a
backfill staging root.

If some recorders are still running, build a skip list of open Avro files and pass
it to the finalizer:

```sh
lsof -Fn -c hyperliquid_recorder \
  | awk '/^n.*\.avro$/ {print substr($0,2)}' \
  > /tmp/open-avro.txt

cargo run -q -p algo-mm-market-data-backfill --bin finalize_market_data_files -- \
  --apply \
  --unfinalized-only \
  --root "$MARKET_DATA_ROOT/hyperliquid" \
  --skip-open-list /tmp/open-avro.txt
```

For older live files whose filename start was rounded to a window boundary,
repair the start side from the first Avro row while preserving the stop side.
Do not run it on current recordings: their rotated files are meant to start on
the window boundary.

```sh
cargo run -q -p algo-mm-market-data-backfill --bin finalize_market_data_files -- \
  --apply \
  --start-from-first-record \
  --root "$MARKET_DATA_ROOT/hyperliquid"
```

## Replay Readiness

Before relying on a live-only recording for research or replay:

- Verify every expected market has at least one finalized Avro file.
- Verify active `STARTNS.avro` files are either currently open or intentionally
  being recorded.
- Optionally run the finalizer with `--dry-run --unfinalized-only` and confirm it
  reports no unexpected recoveries. This is an audit, not a required step for normal recordings.
- Confirm the strategy/replay config uses the same canonical symbols as the
  venue market-data config.
