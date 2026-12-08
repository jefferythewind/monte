# Cboe EDGX Market Data (via Databento)

- **Cboe EDGX US equities market data is recorded via Databento,** under venue
  ID `EDGX`. For Databento's blended US equities dataset (`EQUS.MINI`, venue
  `DB`), see [Databento Blended Markets](databento.md).
- **Supported Cboe EDGX subscriptions (`EDGX.PITCH`, Cboe EDGX Depth):**
  - `EDGX.PITCH` (`mbp-10`, default, namespace `DBMBP10`): 10-level depth
    (`MBP-10`) plus `Trades` on Cboe EDGX Depth (publisher 8).
  - `EDGX.PITCH` (`mbo`, namespace `DBMBO`): full L3 order-by-order book
    (`MBO`, which carries trades inline) with live snapshot seeding and
    1-minute full book snapshots in `snapshots/` for replay seeding.
- **Other DBN schemas** (`MBP-1`, `OHLCV`, `TBBO`, `BBO`, `Statistics`,
  `Status`) are not recorded. Databento does not offer a separate `EDGX.BASIC`
  dataset; `EDGX.PITCH` is the single Cboe EDGX dataset. (Cboe's other US
  equities exchanges — [BZX](bats.md) `BATS.PITCH`, BYX `BATY.PITCH`, and EDGA
  `EDGA.PITCH` — are separate datasets.)
- **Each `(dataset, schema)` subscription is its own namespace,** so one share
  recorded from both subscriptions is two instruments: `EDGX.DBMBP10.SPY` and
  `EDGX.DBMBO.SPY`.
- **Engine handling:** `MBP-10` (`EDGX.DBMBP10.*`) resolves to
  `SourceExchange::Other("EDGX")` (every book message is a full 10-level image,
  so the Feed is valid immediately). `MBO` (`EDGX.DBMBO.*`) resolves to
  `SourceExchange::DatabentoMbo("EDGX")` (`is_order_by_order() == true`,
  `feed_waits_for_a_snapshot() == true`), so a live consumer joining
  mid-session waits up to 1 minute for the next `RecorderBookSnapshot` and
  gets the Engine's order-by-order stale-order and snapshot guards. Neither is
  capped by `max_book_depth_bps` or applies trades to the book.
- **Trade side can be unknown** (`N`); replay and the live stream infer it.
- **Backfillable.** Unlike the live-only venues, a gap can be filled from
  Databento's historical API.
- **Not simulatable.** Databento has no queue model, so the simulation spec
  refuses a simulator on its instruments.

## Contents

- [Instruments](#instruments)
- [Book and Trades](#book-and-trades)
- [Gaps and Validity](#gaps-and-validity)
- [Recording and Development](#recording-and-development)

## Instruments

| Dataset | Schema (`DATABENTO_SCHEMA`) | Namespace | Book | Trades |
| --- | --- | --- | --- | --- |
| `EDGX.PITCH` | `mbp-10` (default) | `DBMBP10` | `MBP-10`: 10-level depth on Cboe EDGX Depth | Cboe EDGX Depth prints (publisher 8) |
| `EDGX.PITCH` | `mbo` | `DBMBO` | `MBO`: full L3 order-by-order book on Cboe EDGX Depth, plus 1-minute snapshots in `snapshots/` | Inline `MBO` `Trade` records (`Fill` records are archived but not emitted as duplicate trades or book reductions) |

- **Native ID: the raw symbol** (`raw_symbol`), trimmed and uppercase, such
  as `SPY`. `EDGX.PITCH` uses the Nasdaq symbology convention (for example
  `BRK.B`).
- **Instrument ID:** `EDGX.<namespace>.<symbol>`, from the naming rule in
  `crates/venues/src/databento.rs`. The namespace identifies the subscription
  (`DBMBP10` for `EDGX.PITCH` `mbp-10`, `DBMBO` for `EDGX.PITCH` `mbo`); the
  symbol is the raw symbol keeping only letters and digits. `BRK.B` on
  `EDGX.PITCH` `mbo` is `EDGX.DBMBO.BRKB`. Split an instrument ID on its first
  dot only: the symbol is `DBMBO.BRKB`.
- **Market definition:** each segment's header carries instrument, raw
  symbol, dataset, kind, base, and quote under `market_definition`, so a
  symbol any installation recorded replays and registers. See
  [Market Definitions](../../architecture/market-definitions.md).
- **Units (US equities only):** `DATASETS` (`crates/venues/src/databento.rs`)
  is restricted to US equity datasets whose sizes are shares (base units), so
  Cboe EDGX instruments need no `instrument-metadata.json` entry.
- **No lookup before recording.** Databento's only symbol lookup is its
  keyed historical API. Instead the live recorder exits with an error if the
  gateway reports it could not resolve a raw symbol, or has not sent a symbol
  mapping for every raw symbol 60 seconds after the session starts. A
  backfill's historical requests refuse such a symbol themselves.

## Book and Trades

### The book

- **Venue channels:** `MBP-10` paired with `Trades`; or `MBO` (which carries
  trades inline).
- **Level subscription (`MBP-10`):** every book message is a full image of
  top-10 levels, so every one replays as a `BookSnapshot` and the book is
  complete from the first book packet.
- **Order-by-order subscription (`MBO`):** live recording subscribes with
  `use_snapshot(true)` to seed the resting book on connect, writes every raw
  MBO record (`Add`, `Modify`, `Cancel`, `Clear`, `Trade`, `Fill`) to
  `events/`, and writes a full resting-book snapshot every minute to
  `snapshots/` (and publishes a `RecorderBookSnapshot` live every minute) once
  the book holds a complete image (`F_SNAPSHOT`→`F_LAST`, `Clear`, or an
  archived snapshot). Replay seeds from the latest snapshot at or before the
  start time, fast-forwards to the start, and applies the same `MboBookState`
  normalizer live uses. Each snapshot keeps every order's `queueSequence` and
  the writer's `nextQueueSequence`, so replay publishes the same
  `queue_sequence` values the live stream did. In `EDGX.PITCH` MBO, Databento
  sets `F_PUBLISHER_SPECIFIC` on `Add` records for Retail Priority Orders
  (RPOs); the raw flags byte is preserved in the archive.
- **All subscriptions record events into the same Avro schema**
  (`databento_market_event.avsc`), with separate union branches for `Bbo`,
  `Trade`, `Book`, and `Mbo`; every row keeps its `publisherId`. MBO snapshots
  use `databento_orderbook_snapshot.avsc`.
- **The Engine keeps it all and corrects nothing.** `MBP-10` resolves to
  `SourceExchange::Other("EDGX")` and `MBO` resolves to
  `SourceExchange::DatabentoMbo("EDGX")`: neither is capped by
  `max_book_depth_bps`, and neither applies trades to its book. See
  [How Much Book The Engine Keeps](../../concepts/market-data.md#how-much-book-the-engine-keeps)
  and [Adjusting Books for Trades](../../concepts/market-data.md#adjusting-books-for-trades).
- **`mbp-10` vs. `mbo` benchmarks:** both schemas derive from the same Cboe
  EDGX Depth stream. Historical parity and latency/volume measurements against
  Databento data (and live gateway-to-host delivery latency) have not yet been
  benchmarked.

### Trades

- **One trade per message,** from `Trades` (or inline `Action::Trade` in
  `MBO`; `MBO` `Action::Fill` records are archived without emitting a second
  trade or mutating the book, since Databento pairs fills with `Cancel`
  records).
- **Publishers:** `EDGX.PITCH` has a single publisher (publisher 8, Cboe EDGX
  Depth), so `trade_publishers` is empty in `crates/venues/src/databento.rs`
  and the instrument carries every trade.
- **Trade side.** Some equity trade rows report side `N`. The recorder
  stores that raw unknown side. Live publish and historical replay infer a
  buy or sell side from the current BBO, then from the tick rule, so trade
  signals stay signed.
- **Trades without a positive price and size** are dropped by the
  normalizer (`level_events::is_print`); see
  [Trades](../../architecture/venue-book-messages.md#trades).

### Simulation

- **No queue model.** `QueueModel::for_instrument` returns none for
  `SourceExchange::Other` and `SourceExchange::DatabentoMbo`, so a simulation
  cannot place orders on a Cboe EDGX instrument. Cboe EDGX instruments still
  drive signals in signal sampling and simulation.

### Clock

- **Replay runs on `tsRecvNs`,** and keeps `tsEventNs`. Databento's receive
  time is `ts_recv` as the DBN message carries it, which is Databento's
  gateway, not our host. Every other websocket venue uses the recorder's own
  clock. See
  [Clock field per venue](../../reference/market-data-spec/README.md#clock-field-per-venue).
- **Live runs on the strategy's receive time;** see
  [Which Clock A Packet Runs On](../../concepts/market-data.md#which-clock-a-packet-runs-on).

## Gaps and Validity

- **Seeding:**
  - `MBP-10` needs no seeding: every book message is a full top-10 image, so a
    live Feed is complete within milliseconds.
  - `MBO` seeds on connect via Databento's `use_snapshot(true)` stream, and
    publishes a `RecorderBookSnapshot` (and writes to `snapshots/`) every
    minute so a live consumer joining mid-session or a historical replay seeds
    within a minute. See
    [How each venue seeds](../../architecture/market-data-feeds.md#how-each-venue-seeds).
- **Backfill fills gaps.** A stopped recorder's gap can be backfilled from
  Databento's historical API; see [Backfill](#backfill).
- **Unresolved symbols end the recorder** (see
  [Instruments](#instruments)).
- **Feed validity** (unseeded, stale, crossed, gapped) is common to every
  venue; see [Feed Validity](../../architecture/feed-validity.md).

## Recording and Development

### Recorder

- **Binary:** `databento_recorder` (`crates/market_data/src/databento.rs`).
  One recorder records one `(dataset, schema)` subscription, over its own live
  session, so each runs as its own unit (`monte-recorder-<name>`), generated
  from the production services config. Shared settings are in
  [Live Recording Setup](../../operations/recorder-setup/README.md).
- **`DATABENTO_API_KEY`** must be set in the recorder environment.
- **`DATABENTO_DATASET`** must be `EDGX.PITCH`.
- **`DATABENTO_SCHEMA`** (optional) selects `mbp-10` (default) or `mbo`. The
  production services config requires every Databento unit to set
  `"extra_env": {"DATABENTO_DATASET": "EDGX.PITCH"}` (plus optional
  `"DATABENTO_SCHEMA"`), and refuses two units recording the same
  `(dataset, schema)` pair.
- **Recorded instruments:** the file `MARKET_DATA_RECORDED_INSTRUMENTS`
  names lists raw symbols, trimmed and uppercase, and nothing else:

  ```json
  { "instruments": [{ "raw_symbol": "SPY" }, { "raw_symbol": "QQQ" }] }
  ```

### Output

```text
MARKET_DATA_ROOT/
  edgx/
    <namespace, lowercase: dbmbp10 | dbmbo>/
      events/
        <raw_symbol>/
          YYYY/MM/DD/<segment_start_ns>_<segment_end_ns>.avro
      snapshots/           # MBO subscriptions only (1-minute resting-book snapshots)
        <raw_symbol>/
          YYYY/MM/DD/<segment_start_ns>_<segment_end_ns>.avro
```

- **Each subscription's recorder locks only its own namespace directory,** so
  `edgx/dbmbp10` (`mbp-10`) and `edgx/dbmbo` (`mbo`) can record side by side.
- **The live stream source is `EDGX`,** and the symbol includes the namespace
  (`DBMBP10.SPY`, `DBMBO.SPY`).

### Backfill

`databento_backfill` in `monte-market-data-backfill` backfills a timestamp
range:

- **Range:** `WRITE_START_NS` and `WRITE_END_NS`. For `MBO` backfills, the
  recorder first seeds the resting book from `DATABENTO_MBO_SEED_START_NS`
  (default: the most recent `20:30 America/New_York` — `01:30 UTC` in EST,
  `00:30 UTC` in EDT — at or before `WRITE_START_NS`, inside Cboe EDGX's daily
  `20:00–20:55 ET` 23/5 maintenance pause before overnight order queueing
  begins at `20:55 ET` and trading at `21:00 ET`) up to `WRITE_START_NS`,
  writes an initial snapshot at `WRITE_START_NS`, and writes 1-minute snapshots
  throughout `[WRITE_START_NS, WRITE_END_NS)`. Note that seeding from
  `20:30 America/New_York` downloads pre-window MBO volume on metered plans;
  set `DATABENTO_MBO_SEED_START_NS` explicitly only to a timestamp known to
  begin on an empty book (or containing a `Clear`).
- **Symbols:** the raw symbols of the recorded instruments file
  `MARKET_DATA_RECORDED_INSTRUMENTS` names.
- **Source:** the historical API at `DATABENTO_HISTORICAL_URL` (default
  `https://hist.databento.com`).
- **Output:** the same segments as live recording.

Running it through `backfill.py --exchange edgx`, its other settings, and the
stage, verify, promote flow are in
[Data Backfill](../../operations/data-backfill/README.md#databento).
