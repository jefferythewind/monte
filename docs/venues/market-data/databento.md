# Databento Market Data

- **Recorded as a signal input only.** Databento is the market data vendor
  we record US equities from, venue ID `DB`. It is not a venue we trade:
  there is no order entry.
- **Top of book and trades.** Each dataset's recorder subscribes to the
  dataset's top of book (`MBP-1` or `CMBP-1`) and `Trades` for public trade
  prints. Every book message is a full image of the best bid and ask; there
  is no depth.
- **Each dataset is its own namespace,** so one share recorded from two
  datasets is two instruments: `DB.EQUSM.ANT` and `DB.XNASB.ANT`.
- **The Engine treats it as a plain book:** not capped by
  `max_book_depth_bps`, no wait for a book image, and no trade applied to the
  book.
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

| Dataset | Namespace | Top of book | Trades |
| --- | --- | --- | --- |
| `EQUS.MINI` | `EQUSM` | `MBP-1`: a composite of the smaller venues licensed for it; not Nasdaq or NYSE | Its venues' prints, anonymized |
| `XNAS.BASIC` | `XNASB` | `CMBP-1`: Nasdaq's own best bid and ask | Nasdaq's own prints (publisher 81). The archive also holds PSX, Texas, and the FINRA/Nasdaq TRFs' off-exchange prints (publishers 82 and 83, which can print well away from the book), but the instrument does not carry them, live or in replay |

- **Native ID: the raw symbol** (`raw_symbol`), trimmed and uppercase, such
  as `SPY`.
- **Instrument ID:** `DB.<namespace>.<symbol>`, from the naming rule in
  `crates/venues/src/databento.rs`. The namespace is the dataset's (`EQUSM`
  for `EQUS.MINI`); the symbol is the raw symbol keeping only letters and
  digits. `BRK.B` in `EQUS.MINI` is `DB.EQUSM.BRKB`. Split an instrument ID
  on its first dot only: the symbol is `EQUSM.BRKB`.
- **Market definition:** each segment's header carries instrument, raw
  symbol, dataset, kind, base, and quote under `market_definition`, so a
  symbol any installation recorded replays and registers. See
  [Market Definitions](../../architecture/market-definitions.md).
- **Units:** the datasets in `DATASETS` (`crates/venues/src/databento.rs`)
  are US equity datasets whose sizes are shares, so Databento instruments
  need no `instrument-metadata.json` entry.
- **No lookup before recording.** Databento's only symbol lookup is its
  keyed historical API. Instead the live recorder exits with an error if the
  gateway reports it could not resolve a raw symbol, or has not sent a symbol
  mapping for every raw symbol 60 seconds after the session starts. A
  backfill's historical requests refuse such a symbol themselves.
- **Renamed:** Databento markets were first recorded as
  `DATABENTO.<symbol>`, all from `EQUS.MINI`. Unlike Kuru's rename, the
  archive was rewritten to the new names, so nothing persisted keeps the old
  one; see [Renamed archive](#renamed-archive).

## Book and Trades

### The book

- **Venue channels:** `MBP-1` (`EQUS.MINI`) or `CMBP-1` (`XNAS.BASIC`), and
  `Trades`.
- **Every book message is a venue snapshot of the best bid and ask,** so
  every one replays as a `BookSnapshot` and the book is complete from the
  first book packet. Its rate has not been measured.
- **`CMBP-1` has no sequence number or order counts,** so those are recorded
  as absent and zero. Both datasets record into the same Avro schema, and
  every row keeps its `publisherId`.
- **The Engine keeps it all and corrects nothing.** Databento resolves to
  `SourceExchange::Other`: not capped by `max_book_depth_bps`, does not wait
  for a book image, and applies no trade to its book. See
  [How Much Book The Engine Keeps](../../concepts/market-data.md#how-much-book-the-engine-keeps)
  and [Adjusting Books for Trades](../../concepts/market-data.md#adjusting-books-for-trades).

### Trades

- **One trade per message,** from `Trades`.
- **Which publishers' trades an instrument carries** is `trade_publishers`
  on its dataset in `crates/venues/src/databento.rs` (every publisher on
  `EQUS.MINI`; Nasdaq alone on `XNAS.BASIC`). A print it does not carry
  still takes a publisher sequence, published as an empty envelope, and
  never reaches trade-side inference.
- **Trade side.** Some equity trade rows report side `N`. The recorder
  stores that raw unknown side. Live publish and historical replay infer a
  buy or sell side from the current BBO, then from the tick rule, so trade
  signals stay signed.
- **Trades without a positive price and size** are dropped by the
  normalizer (`level_events::is_print`); see
  [Trades](../../architecture/venue-book-messages.md#trades).

### Simulation

- **No queue model.** `QueueModel::for_instrument` returns none for
  `SourceExchange::Other`, so a simulation cannot place orders on a
  Databento instrument. It sends only its best level, so an order of ours
  off the touch would always be out of view; see
  [Enabling another venue](../../concepts/simulator-fill-model/level-venue-measurements.md#enabling-another-venue).
  Databento instruments still drive signals in signal sampling and
  simulation.

### Clock

- **Replay runs on `tsRecvNs`,** and keeps `tsEventNs`. Databento's receive
  time is `ts_recv` as the DBN message carries it, which is Databento's
  gateway, not our host. Every other websocket venue uses the recorder's own
  clock. See
  [Clock field per venue](../../reference/market-data-spec/README.md#clock-field-per-venue).
- **Live runs on the strategy's receive time;** see
  [Which Clock A Packet Runs On](../../concepts/market-data.md#which-clock-a-packet-runs-on).

## Gaps and Validity

- **Seeding:** none needed. Every book message is a whole top of book, so a
  live feed is complete within milliseconds. See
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
  One recorder records one dataset, over its own live session, so each
  dataset runs as its own unit (`algo-mm-recorder-<name>`), generated from
  the production services config. Shared settings are in
  [Live Recording Setup](../../operations/recorder-setup/README.md).
- **`DATABENTO_API_KEY`** must be set in the recorder environment.
- **`DATABENTO_DATASET`** names the dataset (default `EQUS.MINI`). It must be
  one of the US equity datasets in `DATASETS`. The production services
  config requires every Databento unit to set
  `"extra_env": {"DATABENTO_DATASET": "<dataset>"}`, and refuses two units
  with one dataset. The generated unit sets it, never the shared environment
  file, which would give every unit the same dataset.
- **Recorded instruments:** the file `MARKET_DATA_RECORDED_INSTRUMENTS`
  names lists raw symbols, trimmed and uppercase, and nothing else:

  ```json
  { "instruments": [{ "raw_symbol": "SPY" }, { "raw_symbol": "QQQ" }] }
  ```

### Output

```text
MARKET_DATA_ROOT/
  db/
    <namespace, lowercase: equsm>/
      events/
        <raw_symbol>/
          YYYY/
            MM/
              DD/
                <segment_start_ns>.avro
                <segment_start_ns>_<segment_end_ns>.avro
```

- **Each dataset's recorder locks only its own namespace directory,** so two
  datasets record side by side.
- **The live bus source is `DB`,** and the symbol includes the namespace
  (`EQUSM.SPY`).

### Backfill

`databento_backfill` in `algo-mm-market-data-backfill` backfills a timestamp
range:

- **Range:** `WRITE_START_NS` and `WRITE_END_NS`. No block, RPC, or
  checkpoint settings.
- **Symbols:** the raw symbols of the recorded instruments file
  `MARKET_DATA_RECORDED_INSTRUMENTS` names.
- **Source:** the historical API at `DATABENTO_HISTORICAL_URL` (default
  `https://hist.databento.com`).
- **Output:** the same segments as live recording.

Running it through `backfill.py`, its other settings, and the stage,
verify, promote flow are in
[Data Backfill](../../operations/data-backfill/README.md#databento).

### Renamed archive

Databento markets were first recorded as `DATABENTO.<symbol>` under
`databento/events/`, all from `EQUS.MINI`.
`scripts/market_data/rename_databento_archive.py` rewrites such an archive
to the names above; each step is a dry run without `--apply`:

1. Stop the Databento recorder, so no segment is open.
2. `rewrite --market-data-root <root>` writes each segment to its new path
   with a new header (only the header changes: the data blocks are copied
   byte for byte and checked). Segments recorded before definitions gain one
   from their sidecar.
3. `register --market-data-root <root> --database-url <url>` indexes the new
   segments as `upload_pending` and deletes the old rows, in one transaction.
   It refuses if the index holds an old segment the rewrite did not produce.
4. Start the recorder on this build; let the upload timer upload the new
   segments.
5. `cleanup --market-data-root <root> --database-url <url> --remote <remote>`
   waits until every new segment is uploaded, then deletes the old objects
   and catalog manifests, exports and uploads the manifests of every date the
   archive covers, and deletes the old local tree.

A research host with its own copy runs `rewrite`, then `cleanup` without
`--database-url` and `--remote`, which checks the rewrite and deletes only
the old local tree. The rewrite is deterministic, so its files match the
uploaded ones byte for byte.
