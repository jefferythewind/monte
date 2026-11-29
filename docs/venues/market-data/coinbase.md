# Coinbase Market Data

- **Recorded as a signal input only.** We record Coinbase spot products for
  signals and simulation; there is no Coinbase order entry.
- **Level book, incremental, whole book.** `level2` sends one venue snapshot
  of the whole book on subscribe, then level changes. The venue guarantees
  delivery of book updates, but sends no later image: a consumer that joins
  between recorder restarts builds its book from level changes alone.
- **The book usually leads the trades,** unlike most level venues, so the
  Engine does not apply trades to the Coinbase book.
- **Trade side is the maker's** on the wire; replay and the live stream
  convert it to the aggressor side.
- **Live-only.** Coinbase cannot be backfilled: a stopped recorder leaves a
  gap.

## Contents

- [Instruments](#instruments)
- [Book and Trades](#book-and-trades)
- [Gaps and Validity](#gaps-and-validity)
- [Recording and Development](#recording-and-development)

## Instruments

- **Native ID: the product ID** (`product_id`), such as `MON-USD`.
- **Instrument ID:** base then quote currency, `MON-USD` as
  `COINBASE.MONUSD`, from `crates/venues/src/coinbase.rs`.
- **Market definition:** each segment's header carries instrument, product
  ID, kind, base, quote, and price and size increments under
  `market_definition`, so a product any installation recorded replays and
  registers. See [Market Definitions](../../architecture/market-definitions.md).
- **Spot only, in base units.** The products API lists only spot products,
  whose sizes are base units, so no `instrument-metadata.json` entry is
  needed.
- **Which markets can be recorded:** the recorder refuses a product the
  venue does not list.

## Book and Trades

### The book

- **Venue channels:** `level2`, `market_trades`, and `heartbeats`, on the
  Advanced Trade Market Data endpoint.
- **`snapshot` rows** replace the full aggregate L2 book. One arrives on
  subscribe, and only then; a recorder restart resubscribes, which brings a
  new one.
- **`l2update` rows** apply `side`/`price_level`/`new_quantity` updates:
  `new_quantity` is the new aggregate quantity at that price, and zero
  removes the level.
- **One unnamed order per level.** `level2` has no order ids or per-order
  quantities, so replay gives each price level one aggregate order, as the
  live stream does.
- **Rate:** about 15 book messages a second on ETH and 4 on MON
  (2026-10-24). Over the 45 minutes the simulation fixtures cover,
  `COINBASE.MONUSD` had 5,676 book updates and no snapshot.

### How far the book reaches

From the venue snapshot of the recorder's last subscribe, 2026-10-24:

| BTC | ETH | MON |
| --- | --- | --- |
| About 20,500 levels a side; bids reach near zero | 6,500 bids and 13,100 asks; bids reach near zero | 450 bids and 800 asks; bids reach about 7,700 bps |

The Engine keeps a Coinbase book only within `max_book_depth_bps` of the
midpoint, 200 bps by default, so MON books are much shallower than Coinbase
sends; see
[How Much Book The Engine Keeps](../../concepts/market-data.md#how-much-book-the-engine-keeps).

### Trades

- **`Trade` rows** are prints from `market_trades`, several to a message,
  batched on a short interval.
- **Side.** Coinbase documents a trade's `side` as the maker side, and the
  archive keeps it. Replay and the live publisher convert it to the aggressor
  side (`coinbase::TRADE_SIDE`).
- **Trades without a positive price and size** are archived but dropped by
  the normalizer (`level_events::is_print`); see
  [Trades](../../architecture/venue-book-messages.md#trades).

### Trades against the book

- **Book usually first.** 436 of 598 matched BTC-USD trades came after the
  change that showed them: by 14 ms at the median, and under 90 ms for 99 in
  100. In the older fixtures, 29% and 40% did in 70 seconds of BTC-USD and
  ETH-USD. The other 162 trades came first, their changes up to 600 ms
  after.
- **So the Engine applies no trade to the book.** The leading-trade pattern
  is less consistent than on other level venues
  (`SourceExchange::trades_lead_the_book` is off); see
  [Adjusting Books for Trades](../../concepts/market-data.md#adjusting-books-for-trades)
  and [Handling Leading Trades](../../analysis/leading-trades.md).
- **In simulation,** Coinbase has a `Levels` queue model of changes with a
  100 ms book lead (`COINBASE_BOOK_LEAD_NS` in
  `QueueModel::for_instrument`); see
  [Level Venue Measurements](../../concepts/simulator-fill-model/level-venue-measurements.md#coinbase).

### Clock

Replay runs on `receivedTimestampNs`, the recorder's clock when the message
arrived, and keeps the venue's event time as `timestampNs`. Live runs on the
strategy's receive time; see
[Which Clock A Packet Runs On](../../concepts/market-data.md#which-clock-a-packet-runs-on).

## Gaps and Validity

- **Seeding:** with no image after the subscribe snapshot, replay and live
  both build the book from level updates and call it valid after
  `LEVEL_UPDATES_TO_SEED` of them. On the fixture feeds that is under a
  second; a quiet market takes longer, and arrives with less depth. See
  [How each venue seeds](../../architecture/market-data-feeds.md#how-each-venue-seeds).
- **A disconnect or restart is a gap.** Coinbase is live-only: a stopped
  recorder leaves a gap only an independent recording can fill. The recorder
  exits when the connection ends, the service manager restarts it, and the
  restart resubscribes for a new venue snapshot.
- **Feed validity** (unseeded, stale, crossed, gapped) is common to every
  venue; see [Feed Validity](../../architecture/feed-validity.md).

## Recording and Development

- **Binary:** `coinbase_recorder` (`crates/market_data/src/coinbase.rs`), run
  as `algo-mm-recorder-coinbase`, generated from the production services
  config. Shared settings are in
  [Live Recording Setup](../../operations/recorder-setup/README.md).
- **Subscriptions:** `level2`, `market_trades`, and `heartbeats`.
- **Recorded instruments:** the file `MARKET_DATA_RECORDED_INSTRUMENTS`
  names lists product IDs, and nothing else:

  ```json
  { "instruments": [{ "product_id": "MON-USD" }, { "product_id": "BTC-USD" }] }
  ```

- **Lookup:** at startup and whenever the file changes, the recorder looks
  each product up on the products API (`COINBASE_REST_URL`, path
  `/products`).

| Variable | Default |
| --- | --- |
| `COINBASE_WS_URL` | `wss://advanced-trade-ws.coinbase.com` |
| `COINBASE_REST_URL` | `https://api.exchange.coinbase.com` |

### Output

```text
MARKET_DATA_ROOT/coinbase/events/<product_id>/YYYY/MM/DD/START_STOP.avro
```

- **One event stream** of Avro OCF segments, schema
  [coinbase_market_event.avsc](../../../crates/market_data/schemas/coinbase_market_event.avsc).
- **Segment naming and rotation** are shared with the other public websocket
  recorders; see
  [Shared Layout](../../reference/market-data-spec/public-feeds.md#shared-layout).

### Backfill

None: Coinbase is live-only. See
[Data Backfill](../../operations/data-backfill/README.md).

### Venue documentation

- [Coinbase WebSocket channels](https://docs.cdp.coinbase.com/coinbase-app/advanced-trade-apis/websocket/websocket-channels)
