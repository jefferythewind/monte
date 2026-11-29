# Bybit Market Data

- **Recorded as a signal input only.** We record Bybit spot and linear
  perpetuals for signals and simulation; there is no Bybit order entry.
- **Level book, merged from four depths.** Bybit sends its book at depths 1,
  50, 200, and 1000, each on its own cadence. The recorder subscribes to all
  four and merges them into one book, so the top of the book changes every 10
  to 20 ms and deep levels five times a second.
- **The recorder adds a book image every minute** (since 2026-10-29), so
  replay and a live consumer have a complete book within a minute.
- **Trades lead the book.** A trade usually arrives before the book change
  that shows it, so the Engine applies each trade to its book on arrival.
- **Retail Price Improvement (RPI) orders are not in the book.** They fill
  only against retail orders from Bybit's own interface, so no API order can
  take them.
- **Live-only.** Bybit cannot be backfilled: a stopped recorder leaves a gap.

## Contents

- [Instruments](#instruments)
- [Book and Trades](#book-and-trades)
- [Gaps and Validity](#gaps-and-validity)
- [Recording and Development](#recording-and-development)

## Instruments

- **Native ID: category and symbol,** as Bybit's API names them, since spot
  and linear list the same symbols: `{"category": "spot", "symbol":
  "MONUSDT"}` or `{"category": "linear", "symbol": "MONUSDT"}`. `linear` is
  the perpetual.
- **Instrument ID:** spot is the symbol (`BYBIT.MONUSDT`), a perpetual the
  symbol and `P` (`BYBIT.MONUSDTP`), from `crates/venues/src/bybit.rs`, with
  no exceptions.
- **Market definition:** each segment's header carries instrument, category,
  symbol, base, quote, tick size, and quantity step under
  `market_definition`. Older segments name their market through their market
  directory's sidecar; see
  [Market Definitions](../../architecture/market-definitions.md).
- **Units:** quantities are base units, so no `instrument-metadata.json`
  entry is needed.
- **Which markets can be recorded:** the recorder refuses a symbol the venue
  does not list, or a linear symbol that is not a perpetual settled in its
  quote.

## Book and Trades

### The merged book

- **Venue channels:** `orderbook.<depth>.<symbol>` at depths 1, 50, 200 and
  1000, and `publicTrade.<symbol>`.
- **Each depth** sends one venue snapshot, then level changes: 1 level every
  10 ms, 50 every 20 ms, 200 every 100 ms, 1000 every 200 ms.
- **Merging:** the recorder keeps each depth's book as sent, and takes each
  price from the most recently generated book, by Bybit's `seq`, that reaches
  it (`bybit::merged_book`). It records the level changes each message makes
  to the merged book.
- **Book images:** the merged book whole when the recorder starts, when a
  depth deeper than 1 restarts, and every minute.
- **Rate:** about 65 merged changes a second on BTC perp, 50 on ETH perp, and
  12 on MON perp (merged recorder, 2026-10-29).
- **Before 2026-10-29** the recorder took `orderbook.50` alone: one venue
  snapshot on subscribe, then level changes every 20 ms, with no minute
  image.
- **No RPI.** No depth shows Bybit's Retail Price Improvement orders. The
  recorder leaves out the separate `orderbook.rpi` stream: RPI is up to half
  the size at the best price on BTC and ETH spot and most of it on MON, but
  not liquidity an API order can take.

### How far the book reaches

From the merged recorder's minute images on 2026-10-29:

| | BTC | ETH | MON |
| --- | --- | --- | --- |
| Perp | 1,000 levels a side, about 25 bps | 1,000, about 60 bps | 572 bids and 1,000 asks; bids reach about 8,800 bps |
| Spot | 1,000, about 75 to 90 bps | 1,000, about 105 to 145 bps | 321 bids and 1,000 asks; bids reach about 9,900 bps |

The Engine keeps a Bybit book only within `max_book_depth_bps` of the
midpoint, 200 bps by default; see
[How Much Book The Engine Keeps](../../concepts/market-data.md#how-much-book-the-engine-keeps).

### Trades

- **`publicTrade`** messages carry several trades each.
- **Trades without a positive price and size** are archived but dropped by
  the normalizer (`level_events::is_print`), so replay and the live stream
  agree; see
  [Trades](../../architecture/venue-book-messages.md#trades).

### Trades against the book

- **Trades first.** 502 of 523 matched spot BTCUSDT trades and 3,211 of 3,491
  perpetual ones came before the change that showed them; their changes
  followed within 31 ms. Those are 50-level recordings, from before the
  recorder merged depths. In an earlier sample of 100 MON perp trades, 96 led
  the book; exact-batch matches followed at a median of 8 ms.
- **The Engine applies each trade to the book on arrival**
  (`SourceExchange::trades_lead_the_book`); see
  [Adjusting Books for Trades](../../concepts/market-data.md#adjusting-books-for-trades)
  and the examples in
  [Handling Leading Trades](../../analysis/leading-trades.md#bybit-exact-batch-examples).
- **In simulation,** Bybit has a `Levels` queue model of changes with no book
  lead (`QueueModel::for_instrument`); see
  [Level Venue Measurements](../../concepts/simulator-fill-model/level-venue-measurements.md#bybit-spot-and-perpetual).

### Clock

Replay runs on `receivedTimestampNs`, the recorder's clock when the message
arrived, and keeps the venue's event time as `timestampNs`. Live runs on the
strategy's receive time; see
[Which Clock A Packet Runs On](../../concepts/market-data.md#which-clock-a-packet-runs-on).

## Gaps and Validity

- **Seeding in replay:** from the newest archived image within 15 minutes
  before the start, then the events after it. A recording from before
  2026-10-29 seeds only within 15 minutes of a subscribe, and otherwise
  builds its book from level updates, valid after `LEVEL_UPDATES_TO_SEED` of
  them.
- **Seeding live:** a feed is valid after `LEVEL_UPDATES_TO_SEED` level
  updates, as on Coinbase or OKX, since a recording from before 2026-10-29
  has no image to wait for. The next image replaces the book, so it is
  complete within 60 seconds. See
  [How each venue seeds](../../architecture/market-data-feeds.md#how-each-venue-seeds).
- **A disconnect or restart is a gap.** Bybit is live-only: a stopped
  recorder leaves a gap only an independent recording can fill. The recorder
  exits when the connection ends, the service manager restarts it, and the
  restart resubscribes for new venue snapshots.
- **Feed validity** (unseeded, stale, crossed, gapped) is common to every
  venue; see [Feed Validity](../../architecture/feed-validity.md).

## Recording and Development

- **Binary:** `bybit_recorder` (`crates/market_data/src/bybit/`), run as
  `algo-mm-recorder-bybit-spot` and `algo-mm-recorder-bybit-perp`, one unit
  per category, generated from the production services config. Shared
  settings are in
  [Live Recording Setup](../../operations/recorder-setup/README.md).
- **Recorded instruments:** the file `MARKET_DATA_RECORDED_INSTRUMENTS`
  names lists each market by category and symbol:

  ```json
  {
    "instruments": [
      { "category": "spot", "symbol": "MONUSDT" },
      { "category": "linear", "symbol": "MONUSDT" }
    ]
  }
  ```

  A unit with `BYBIT_CATEGORY` set refuses an entry of the other category.
- **Lookup:** at startup and whenever the file changes, the recorder looks
  each market up on `/v5/market/instruments-info` (`BYBIT_REST_URL`).

| Variable | Default |
| --- | --- |
| `BYBIT_CATEGORY` | |
| `BYBIT_REST_URL` | `https://api.bybit.com` |
| `BYBIT_WS_URL` | |
| `BYBIT_SPOT_WS_URL` | `wss://stream.bybit.com/v5/public/spot` |
| `BYBIT_LINEAR_WS_URL` | `wss://stream.bybit.com/v5/public/linear` |
| `BYBIT_PERP_WS_URL` | |
| `BYBIT_ORDERBOOK_DEPTHS` | `1,50,200,1000` |

- **`BYBIT_ORDERBOOK_DEPTHS`** is a comma-separated list of the book depths
  to merge, any of `1`, `50`, `200`, and `1000`, merged into one book; see
  `crates/market_data/src/bybit/merged_book.rs`.
- **`BYBIT_WS_URL`** is a fallback for both websocket URLs;
  `BYBIT_PERP_WS_URL` is an alias for `BYBIT_LINEAR_WS_URL`.

### Output

```text
MARKET_DATA_ROOT/bybit/<category>/events/<symbol>/YYYY/MM/DD/START_STOP.avro
```

`<category>` is `spot` or `linear`.

### Backfill

None: Bybit is live-only. See
[Data Backfill](../../operations/data-backfill/README.md).

### Venue documentation

- [Bybit public orderbook stream](https://bybit-exchange.github.io/docs/v5/websocket/public/orderbook)
- [Bybit public trade stream](https://bybit-exchange.github.io/docs/v5/websocket/public/trade)
