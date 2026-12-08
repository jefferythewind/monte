# IEX Market Data (via Databento)

- **IEX US equities market data is recorded via Databento,** under venue ID
  `IEXG`. For Databento's blended US equities dataset (`EQUS.MINI`, venue `DB`),
  see [Databento Blended Markets](databento.md).
- **Supported IEX subscription (`IEXG.TOPS`, IEX TOPS):**
  - `IEXG.TOPS` (`mbp-1`, default, namespace `DBMBP1`): top-of-book (`MBP-1`)
    plus `Trades` on IEX TOPS (publisher 38).
- **Historical-only on Databento live gateway.** Effective February 1, 2025,
  Databento discontinued live `IEXG.TOPS` streaming (replacing it with
  `EQUS.MINI` for live top-of-book). Historical `IEXG.TOPS` data remains
  available via `databento_backfill` (delayed 10 minutes / next day `00:00`
  ET).
- **Other DBN schemas** (`TBBO`, `BBO`, `OHLCV`, `Imbalance`, `Statistics`,
  `Status`) are not recorded. Databento does not carry IEX DEEP or any L2/L3
  depth schema (`MBP-10`, `MBO`) for IEX; `MBP-1` is the most granular book
  schema available on `IEXG.TOPS`.
- **Namespace:** `IEXG.TOPS` instruments live under `IEXG.DBMBP1.<symbol>`
  (for example `IEXG.DBMBP1.SPY`).
- **Engine handling:** `IEXG.TOPS` (`MBP-1`) resolves to
  `SourceExchange::Other("IEXG")`: every book message is a full top-of-book
  image, so the Feed is valid immediately, and it is neither capped by
  `max_book_depth_bps` nor adjusted for trades.
- **Trade side can be unknown** (`N`); replay and the live stream infer it.
- **Backfillable.** Gaps or full historical windows can be filled from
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
| `IEXG.TOPS` | `mbp-1` (default) | `DBMBP1` | `MBP-1`: top of book on IEX TOPS | IEX TOPS prints (publisher 38) |

- **Native ID: the raw symbol** (`raw_symbol`), trimmed and uppercase, such
  as `SPY`. `IEXG.TOPS` uses the Nasdaq symbology convention (for example
  `BRK.B`).
- **Instrument ID:** `IEXG.<namespace>.<symbol>`, from the naming rule in
  `crates/venues/src/databento.rs`. The namespace identifies the subscription
  (`DBMBP1` for `IEXG.TOPS`); the symbol is the raw symbol keeping only letters
  and digits. `BRK.B` on `IEXG.TOPS` is `IEXG.DBMBP1.BRKB`. Split an instrument
  ID on its first dot only: the symbol is `DBMBP1.BRKB`.
- **Market definition:** each segment's header carries instrument, raw
  symbol, dataset, kind, base, and quote under `market_definition`, so a
  symbol any installation recorded replays and registers. See
  [Market Definitions](../../architecture/market-definitions.md).
- **Units (US equities only):** `DATASETS` (`crates/venues/src/databento.rs`)
  is restricted to US equity datasets whose sizes are shares (base units), so
  IEX instruments need no `instrument-metadata.json` entry.
- **No lookup before recording.** Databento's only symbol lookup is its
  keyed historical API. A backfill's historical requests refuse an unknown
  symbol themselves; if run live, the recorder exits with an error if the
  gateway reports it could not resolve a raw symbol or has not sent a symbol
  mapping within 60 seconds.

## Book and Trades

### The book

- **Venue channels:** `MBP-1` paired with `Trades`.
- **Full top-of-book image on every message:** every book message is a full
  top-1 image, so every one replays as a `BookSnapshot` and the book is
  complete from the first book packet.
- **Avro schema:** all Databento subscriptions record events into the same
  Avro schema (`databento_market_event.avsc`), with separate union branches for
  `Bbo`, `Trade`, `Book`, and `Mbo`; every row keeps its `publisherId`.
- **The Engine keeps it all and corrects nothing.** `IEXG.TOPS` resolves to
  `SourceExchange::Other("IEXG")`: it is not capped by `max_book_depth_bps`,
  and does not apply trades to its book. See
  [How Much Book The Engine Keeps](../../concepts/market-data.md#how-much-book-the-engine-keeps)
  and [Adjusting Books for Trades](../../concepts/market-data.md#adjusting-books-for-trades).

### Trades

- **One trade per message,** from `Trades`.
- **Publishers:** `IEXG.TOPS` has a single publisher (publisher 38, IEX TOPS),
  so `trade_publishers` is empty in `crates/venues/src/databento.rs` and the
  instrument carries every trade.
- **Trade side.** Some equity trade rows report side `N`. The recorder
  stores that raw unknown side. Live publish and historical replay infer a
  buy or sell side from the current BBO, then from the tick rule, so trade
  signals stay signed.
- **Trades without a positive price and size** are dropped by the
  normalizer (`level_events::is_print`); see
  [Trades](../../architecture/venue-book-messages.md#trades).

### Simulation

- **No queue model.** `QueueModel::for_instrument` returns none for
  `SourceExchange::Other`, so a simulation cannot place orders on an IEX
  instrument. IEX instruments still drive signals in signal sampling and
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

- **Seeding:** `MBP-1` needs no seeding: every book message is a full top-1
  image, so a Feed is complete from the first book packet. See
  [How each venue seeds](../../architecture/market-data-feeds.md#how-each-venue-seeds).
- **Backfill:** historical windows can be backfilled from Databento's
  historical API; see [Backfill](#backfill).
- **Feed validity** (unseeded, stale, crossed, gapped) is common to every
  venue; see [Feed Validity](../../architecture/feed-validity.md).

## Recording and Development

### Recorder

- **Binary:** `databento_recorder` (`crates/market_data/src/databento.rs`).
  Because Databento discontinued live `IEXG.TOPS` streaming on 2025-02-01,
  `IEXG.TOPS` is intended for historical backfill (`databento_backfill`) rather
  than a live production recorder unit unless live access is available.
- **`DATABENTO_API_KEY`** must be set in the environment.
- **`DATABENTO_DATASET`** must be `IEXG.TOPS`.
- **`DATABENTO_SCHEMA`** (optional) selects `mbp-1` (the only supported schema
  for `IEXG.TOPS`).
- **Recorded instruments:** the file `MARKET_DATA_RECORDED_INSTRUMENTS`
  names lists raw symbols, trimmed and uppercase, and nothing else:

  ```json
  { "instruments": [{ "raw_symbol": "SPY" }, { "raw_symbol": "QQQ" }] }
  ```

### Output

```text
MARKET_DATA_ROOT/
  iexg/
    dbmbp1/
      events/
        <raw_symbol>/
          YYYY/MM/DD/<segment_start_ns>_<segment_end_ns>.avro
```

- **Each subscription's recorder locks only its own namespace directory,** so
  `iexg/dbmbp1` sits cleanly beside other Databento subscriptions.
- **The live stream source is `IEXG`,** and the symbol includes the namespace
  (`DBMBP1.SPY`).

### Backfill

`databento_backfill` in `monte-market-data-backfill` backfills a timestamp
range:

- **Range:** `WRITE_START_NS` and `WRITE_END_NS`.
- **Symbols:** the raw symbols of the recorded instruments file
  `MARKET_DATA_RECORDED_INSTRUMENTS` names.
- **Source:** the historical API at `DATABENTO_HISTORICAL_URL` (default
  `https://hist.databento.com`).
- **Output:** the same segments as live recording.

Running it through `backfill.py --exchange iexg`, its other settings, and the
stage, verify, promote flow are in
[Data Backfill](../../operations/data-backfill/README.md#databento).
