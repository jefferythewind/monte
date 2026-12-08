# Databento Blended Markets (`EQUS.MINI`)

- **Databento is the market data vendor we record US equities from.** This page
  covers Databento's blended US equities feed (`EQUS.MINI`), venue ID `DB`.
  For single-exchange feeds recorded via Databento, see
  [NASDAQ](nasdaq.md) (`XNAS.BASIC`, `XNAS.ITCH`),
  [NYSE](nyse.md) (`XNYS.PILLAR`),
  [NYSE Arca](arca.md) (`ARCX.PILLAR`),
  [Cboe BZX (BATS)](bats.md) (`BATS.PITCH`),
  [Cboe EDGX](edgx.md) (`EDGX.PITCH`), and
  [IEX](iex.md) (`IEXG.TOPS`).
- **Supported schema.** `EQUS.MINI` records `MBP-1` (top of book) plus
  `Trades`; every book message is a full top-1 image. Other DBN schemas
  (`OHLCV`, `TBBO`, `BBO`, `Imbalance`, `Statistics`, `Status`) are not
  recorded.
- **Each `(dataset, schema)` subscription is its own namespace,** so `EQUS.MINI`
  instruments live under `DB.EQUSM.<symbol>` (for example `DB.EQUSM.SPY`),
  separate from single-exchange subscriptions (`XNAS.DBCMBP1.*`,
  `XNAS.DBMBP10.*`, `XNAS.DBMBO.*`, `ARCX.DBMBP10.*`, `ARCX.DBMBO.*`,
  `BATS.DBMBP10.*`, `BATS.DBMBO.*`, `XNYS.DBMBP10.*`, `XNYS.DBMBO.*`,
  `IEXG.DBMBP1.*`, `EDGX.DBMBP10.*`, `EDGX.DBMBO.*`).
- **Engine handling:** `EQUS.MINI` (`MBP-1`) resolves to
  `SourceExchange::Other("DB")`: every book message is a full top-of-book
  image, so the Feed is valid immediately, and it is neither capped by
  `max_book_depth_bps` nor adjusted for trades.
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
| `EQUS.MINI` | `mbp-1` (default) | `EQUSM` | `MBP-1`: top of book, composite of the smaller venues licensed for it; not Nasdaq or NYSE | Its venues' prints, anonymized |

- **Native ID: the raw symbol** (`raw_symbol`), trimmed and uppercase, such
  as `SPY`.
- **Instrument ID:** `DB.<namespace>.<symbol>`, from the naming rule in
  `crates/venues/src/databento.rs`. The namespace identifies the subscription
  (`EQUSM` for `EQUS.MINI`); the symbol is the raw symbol keeping only letters
  and digits. `BRK.B` in `EQUS.MINI` is `DB.EQUSM.BRKB`. Split an instrument ID
  on its first dot only: the symbol is `EQUSM.BRKB`.
- **Market definition:** each segment's header carries instrument, raw
  symbol, dataset, kind, base, and quote under `market_definition`, so a
  symbol any installation recorded replays and registers. See
  [Market Definitions](../../architecture/market-definitions.md).
- **Units (US equities only):** `DATASETS` (`crates/venues/src/databento.rs`)
  is restricted to US equity datasets whose sizes are shares (base units), so
  Databento instruments need no `instrument-metadata.json` entry. Futures and
  options datasets (e.g. `GLBX.MDP3`) are contract-sized and refused until
  multipliers are wired in.
- **No lookup before recording.** Databento's only symbol lookup is its
  keyed historical API. Instead the live recorder exits with an error if the
  gateway reports it could not resolve a raw symbol, or has not sent a symbol
  mapping for every raw symbol 60 seconds after the session starts. A
  backfill's historical requests refuse such a symbol themselves.
- **Renamed:** Databento markets were first recorded as
  `DATABENTO.<symbol>`, all from `EQUS.MINI`. Unlike Kuru's rename, the
  archive was rewritten to the new names, so nothing persisted keeps the old
  one.

## Book and Trades

### The book

- **Venue channels:** `MBP-1` paired with `Trades`.
- **Full top-of-book image on every message:** every book message is a full
  top-1 image, so every one replays as a `BookSnapshot` and the book is
  complete from the first book packet.
- **Avro schema:** all Databento subscriptions record events into the same
  Avro schema (`databento_market_event.avsc`), with separate union branches for
  `Bbo`, `Trade`, `Book`, and `Mbo`; every row keeps its `publisherId`.
- **The Engine keeps it all and corrects nothing.** `EQUS.MINI` resolves to
  `SourceExchange::Other("DB")`: it is not capped by `max_book_depth_bps`, and
  does not apply trades to its book. See
  [How Much Book The Engine Keeps](../../concepts/market-data.md#how-much-book-the-engine-keeps)
  and [Adjusting Books for Trades](../../concepts/market-data.md#adjusting-books-for-trades).

### Trades

- **One trade per message,** from `Trades`.
- **Publishers:** `EQUS.MINI` carries prints from every publisher in its
  dataset (`trade_publishers` is empty in `crates/venues/src/databento.rs`).
- **Trade side.** Some equity trade rows report side `N`. The recorder
  stores that raw unknown side. Live publish and historical replay infer a
  buy or sell side from the current BBO, then from the tick rule, so trade
  signals stay signed.
- **Trades without a positive price and size** are dropped by the
  normalizer (`level_events::is_print`); see
  [Trades](../../architecture/venue-book-messages.md#trades).

### Simulation

- **No queue model.** `QueueModel::for_instrument` returns none for
  `SourceExchange::Other`, so a simulation cannot place orders on a Databento
  instrument (`EQUS.MINI` sends only the best level and has no live trading
  adapter or queue model wired in; see
  [Enabling another venue](../../concepts/simulator-fill-model/level-venue-measurements.md#enabling-another-venue)).
  Databento instruments still drive signals in signal sampling and simulation.

### Clock

- **Replay runs on `tsRecvNs`,** and keeps `tsEventNs`. Databento's receive
  time is `ts_recv` as the DBN message carries it, which is Databento's
  gateway, not our host. Every other websocket venue uses the recorder's own
  clock. See
  [Clock field per venue](../../reference/market-data-spec/README.md#clock-field-per-venue).
- **Live runs on the strategy's receive time;** see
  [Which Clock A Packet Runs On](../../concepts/market-data.md#which-clock-a-packet-runs-on).

## Gaps and Validity

- **Seeding:** `MBP-1` needs no seeding: every book message is a full top-1
  image, so a live Feed is complete within milliseconds. See
  [How each venue seeds](../../architecture/market-data-feeds.md#how-each-venue-seeds).
- **Backfill fills gaps.** A stopped recorder's gap can be backfilled from
  Databento's historical API; see [Backfill](#backfill).
- **No `EQUS.MINI` session starts from Sunday 09:30 to Monday 06:00 UTC.**
  Databento's gateway maps no `EQUS.MINI` symbol for a session started then,
  around its Sunday 10:30 UTC restart, so the recorder waits for Monday 06:00
  before connecting. US equities do not trade in that window. A session
  already open when it begins records on until the restart ends it.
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
- **`DATABENTO_DATASET`** names the dataset (default `EQUS.MINI`). It must be
  one of the US equity datasets in `DATASETS`. The production services config
  requires every Databento unit to set
  `"extra_env": {"DATABENTO_DATASET": "<dataset>"}`, and refuses two units
  recording the same `(dataset, schema)` pair.
- **Recorded instruments:** the file `MARKET_DATA_RECORDED_INSTRUMENTS`
  names lists raw symbols, trimmed and uppercase, and nothing else:

  ```json
  { "instruments": [{ "raw_symbol": "SPY" }, { "raw_symbol": "QQQ" }] }
  ```

### Output

```text
MARKET_DATA_ROOT/
  db/
    equsm/
      events/
        <raw_symbol>/
          YYYY/MM/DD/<segment_start_ns>_<segment_end_ns>.avro
```

- **Each subscription's recorder locks only its own namespace directory,** so
  `db/equsm` can record side by side with single-exchange subscriptions
  (`xnas/dbcmbp1`, `xnas/dbmbp10`, `xnas/dbmbo`, `arcx/dbmbp10`, `arcx/dbmbo`,
  `bats/dbmbp10`, `bats/dbmbo`, `xnys/dbmbp10`, `xnys/dbmbo`, `iexg/dbmbp1`,
  `edgx/dbmbp10`, `edgx/dbmbo`).
- **The live bus source is `DB`,** and the symbol includes the namespace
  (`EQUSM.SPY`).

### Backfill

`databento_backfill` in `monte-market-data-backfill` backfills a timestamp
range:

- **Range:** `WRITE_START_NS` and `WRITE_END_NS`.
- **Symbols:** the raw symbols of the recorded instruments file
  `MARKET_DATA_RECORDED_INSTRUMENTS` names.
- **Source:** the historical API at `DATABENTO_HISTORICAL_URL` (default
  `https://hist.databento.com`).
- **Output:** the same segments as live recording.

Running it through `backfill.py`, its other settings, and the stage,
verify, promote flow are in
[Data Backfill](../../operations/data-backfill/README.md#databento).
