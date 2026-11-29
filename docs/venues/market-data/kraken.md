# Kraken Market Data

- **Recorded as a signal input only.** We record Kraken spot pairs over
  websocket v2 for signals and simulation; there is no Kraken order entry.
- **Level book, checksummed.** `book` at depth 1000 sends one venue snapshot,
  then level changes, one or two levels a message. Kraken numbers no book
  message; each carries a CRC32 of the top ten levels a side, which is the
  only check that none was lost.
- **The recorder verifies every book message** against that checksum and
  archives and publishes only those that match, plus an image of its
  verified book every minute.
- **Trades lead the book.** On every pair recorded, no matched trade came
  after the book change that showed it, so the Engine applies each trade to
  its book on arrival.
- **A trade's price is Kraken's average** for the trade, and one message may
  batch trades from different taker orders.
- **Live-only.** Kraken cannot be backfilled: a stopped recorder leaves a
  gap.

## Contents

- [Instruments](#instruments)
- [Book and Trades](#book-and-trades)
- [Gaps and Validity](#gaps-and-validity)
- [Recording and Development](#recording-and-development)

## Instruments

- **Native ID: the websocket v2 pair** (`pair`), such as `BTC/USD` or
  `USDC/USD`. The subscribe must carry the v2 symbol: v2 spells Bitcoin
  `BTC`, and `XBT/USD` is rejected with `Currency pair not supported`. REST
  `AssetPairs` still reports the old spelling in `altname` and `wsname`, but
  accepts the v2 pair as its `pair` query and keys its answer by it.
- **Instrument ID:** the v2 pair's base then quote, `BTC/USD` as
  `KRAKEN.BTCUSD` and `USDC/USD` as `KRAKEN.USDCUSD`, from
  `crates/venues/src/kraken.rs`.
- **Market definition:** each segment's header carries instrument, pair,
  kind, base, quote, and the two precisions under `market_definition`, so a
  pair any installation recorded replays and registers. See
  [Market Definitions](../../architecture/market-definitions.md).
- **Precisions come from the venue,** never the host: `pair_decimals` and
  `lot_decimals` from `AssetPairs`. The recorder computes the book checksum
  at them, so a wrong value would fail every book message rather than
  mis-scale one.
- **Base units only.** The recorder refuses a pair the venue does not list,
  or one whose volume is not in base units (`lot` other than `unit`), so no
  `instrument-metadata.json` entry is needed.
- **No MON market.** Kraken lists none, so measurements use USDC/USD, BTC/USD,
  and ETH/USD.

## Book and Trades

### The book

- **Venue channels:** `book` and `trade`.
- **`book`** at depth 1000 by default (`KRAKEN_BOOK_DEPTH`: 10, 25, 100, 500,
  or 1000), with a snapshot on subscribe. Each later message carries level
  changes, each the new aggregate quantity at a price, zero removing it.
- **Levels pushed out of depth.** Kraken does not send a removal for a level
  pushed outside the subscribed depth, so the recorder adds one. USDC/USD
  rests a few hundred levels, so this adds nothing there; BTC/USD and ETH/USD
  rest the full 1000 a side, and about a third of messages displace a level.
  A replayed book matches the one the recorder verified.
- **Book images:** Kraken's snapshot on subscribe, once it verifies, and the
  recorder's image of its verified book every minute.
- **Rate:** about 123 book messages a second on BTC, 112 on ETH, and 4 on
  USDC (2026-11-11).
- **What the checksum covers** is in [Checksum](#checksum).

### How far the book reaches

From the recorder's minute images on 2026-11-11, BTC and ETH at 13:06 UTC
and USDC/USD from 05:29:

| BTC | ETH | USDC/USD |
| --- | --- | --- |
| 1,000 levels a side, about 330 bps on the bid and 900 on the ask | 1,000, about 1,500 bps on the bid and 2,050 on the ask | About 115 bids and 110 asks around a 0.9997 midpoint; bids reach near zero and asks past $2,500,000 |

- BTC and ETH rest at the subscribed 1,000 levels a side, so those counts are
  the subscription rather than the book.
- The Engine keeps a Kraken book only within `max_book_depth_bps` of the
  midpoint, 200 bps by default, so it is much shallower than Kraken sends,
  and most of the USDC/USD tail is far outside any cap; see
  [How Much Book The Engine Keeps](../../concepts/market-data.md#how-much-book-the-engine-keeps).

### Trades

- **`trade`** is subscribed without its snapshot of recent trades, which a
  reconnect would otherwise archive twice.
- **Each trade** is archived as one row with the taker's side, Kraken's trade
  id as `tradeId` and `sourceSequence`, and its `ordType`.
- **Price and batching.** Kraken documents the price as the trade's average,
  and one message may batch trades from different taker orders. On BTC a
  third of the messages carry more than one trade, up to 17; on ETH and USDC
  usually one.
- **Trades without a positive price and size** are dropped by the
  normalizer (`level_events::is_print`); see
  [Trades](../../architecture/venue-book-messages.md#trades).

### Trades against the book

- **Trades first, on every pair recorded.** Of 439 matched trades across
  USDC/USD, BTC/USD, and ETH/USD, none came after the change that showed it,
  and none hit an already-empty level. Changes followed within 3.4 ms on
  USDC/USD, 22.2 ms on BTC/USD, and 6.0 ms on ETH/USD; 0.2 ms or less at the
  median. Data: USDC/USD on 2026-11-11 from 05:29 UTC, and BTC/USD and
  ETH/USD the same day from 13:06.
- **The Engine applies each trade to the book on arrival**
  (`SourceExchange::trades_lead_the_book`); see
  [Adjusting Books for Trades](../../concepts/market-data.md#adjusting-books-for-trades)
  and [Handling Leading Trades](../../analysis/leading-trades.md#kraken).
- **In simulation,** Kraken has a `Levels` queue model of changes with no
  book lead (`QueueModel::for_instrument`); see
  [Level Venue Measurements](../../concepts/simulator-fill-model/level-venue-measurements.md#kraken-spot).

### Clock

Replay runs on `receivedTimestampNs`, the recorder's clock when the message
arrived, and keeps the venue's event time as `timestampNs`. Minute images
are stamped when written. Live runs on the strategy's receive time; see
[Which Clock A Packet Runs On](../../concepts/market-data.md#which-clock-a-packet-runs-on).

## Gaps and Validity

- **A failed checksum** is neither archived nor published. The recorder
  resubscribes the pair and ignores updates until the new snapshot resets
  the book. Three mismatches with no verified update between them end the
  recorder with an error.
- **Seeding:** replay seeds from the newest archived snapshot within 15
  minutes before its start, then applies the events after it, so its book is
  complete from the first packet, from the first recording on: the subscribe
  snapshot covers the minute before the first image. A live feed waits for an
  image rather than seeding from level updates, so it is complete within 60
  seconds. See
  [How each venue seeds](../../architecture/market-data-feeds.md#how-each-venue-seeds).
- **Disconnects.** A Close frame, a request Kraken rejects, or 15 s with no
  message (Kraken sends a heartbeat every second) ends the recorder with an
  error, so the service restarts it. The restart splits the window where
  data is missing. Kraken is live-only: only an independent recording can
  fill the gap.
- **Feed validity** (unseeded, stale, crossed, gapped) is common to every
  venue; see [Feed Validity](../../architecture/feed-validity.md).

## Recording and Development

- **Binary:** `kraken_recorder` (`crates/market_data/src/kraken/`), run as
  `algo-mm-recorder-kraken`, generated from the production services config.
  It uses the public spot websocket v2 endpoint, `wss://ws.kraken.com/v2`.
  Shared settings are in
  [Live Recording Setup](../../operations/recorder-setup/README.md).
- **Subscriptions:** `book` at `KRAKEN_BOOK_DEPTH`, with a snapshot; `trade`
  without its snapshot of recent trades, so a reconnect does not archive
  trades twice.
- **Recorded instruments:** the file `MARKET_DATA_RECORDED_INSTRUMENTS`
  names lists websocket v2 pairs, and nothing else:

  ```json
  { "instruments": [{ "pair": "BTC/USD" }, { "pair": "USDC/USD" }] }
  ```

- **Lookup:** at startup and whenever the file changes, the recorder looks
  each pair up on `AssetPairs` (`KRAKEN_REST_URL`).

| Variable | Default |
| --- | --- |
| `KRAKEN_WS_URL` | `wss://ws.kraken.com/v2` |
| `KRAKEN_REST_URL` | `https://api.kraken.com` |
| `KRAKEN_BOOK_DEPTH` | `1000` (one of 10, 25, 100, 500, 1000) |

### When it exits

The recorder exits with an error, for supervision to restart it:

- on a Close frame;
- on a request Kraken rejects;
- after 15 seconds with no message (Kraken sends a heartbeat every second);
- after three book checksum mismatches with no verified update between them.

A single mismatch is recovered by resubscribing the pair for a new snapshot.

### Checksum

- **What it covers:** a CRC32 of the ten best asks from the lowest, then the
  ten best bids from the highest, each as price then quantity as sent,
  without the decimal point and leading zeros.
- **How it is checked:** the recorder keeps the book and checks it after
  each message, reading prices and quantities from the JSON text rather than
  a float, so the digits are Kraken's.
- **Precisions** are the pair's `pair_decimals` and `lot_decimals`, read from
  `AssetPairs` at startup and written into each segment's
  `market_definition`. A value with more decimals is rejected.

### Rows

- **`Snapshot`:** Kraken's snapshot on subscribe, once it verifies.
- **`L2Update`:** an update that verified. Its levels as sent, then a
  removal for each level pushed outside the subscribed depth.
- **Minute snapshots:** every minute a `Snapshot` imaging the verified book,
  stamped when written, which replay seeds from.
- **`Trade`:** one row per trade, keyed by Kraken's trade id, as in
  [Trades](#trades).
- **A failed checksum** writes no row.

### Output

```text
MARKET_DATA_ROOT/kraken/events/<pair>/YYYY/MM/DD/START_STOP.avro
```

- **`<pair>`** is the websocket symbol with `-` for `/`, so `USDC/USD` writes
  under `USDC-USD` and `BTC/USD` under `BTC-USD`.
- **One event stream** of Avro OCF segments, schema
  [kraken_market_event.avsc](../../../crates/market_data/schemas/kraken_market_event.avsc).
- **Segment naming and rotation** are shared with the other public websocket
  recorders; see
  [Shared Layout](../../reference/market-data-spec/public-feeds.md#shared-layout).

### Backfill

None: Kraken is live-only. See
[Data Backfill](../../operations/data-backfill/README.md).

### Venue documentation

- [Kraken WebSocket v2 book channel](https://docs.kraken.com/exchange/api-reference/spot-websocket-v2/book)
- [Kraken WebSocket v2 trade channel](https://docs.kraken.com/exchange/api-reference/spot-websocket-v2/trade)
