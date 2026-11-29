# OKX Market Data

- **Recorded as a signal input only.** We record OKX spot and perpetual swaps
  for signals and simulation; there is no OKX order entry.
- **Level book, incremental.** The `books` channel sends one venue snapshot
  of 400 levels a side on subscribe, then level changes about every 100 ms.
  There is no later image: a consumer that joins between recorder restarts
  builds its book from level changes alone.
- **Swap sizes are contracts,** scaled to the base by the instrument's
  `instrument-metadata.json` multiplier.
- **Trades lead the book.** A trade usually arrives before the book change
  that shows it, so the Engine applies each trade to its book on arrival.
- **Live-only.** OKX cannot be backfilled: a stopped recorder leaves a gap.

## Contents

- [Instruments](#instruments)
- [Book and Trades](#book-and-trades)
- [Gaps and Validity](#gaps-and-validity)
- [Recording and Development](#recording-and-development)

## Instruments

- **Native ID: the OKX instrument ID** (`inst_id`), such as `MON-USDT` or
  `MON-USDT-SWAP`. The kind comes from the ID: `-SWAP` is a perpetual swap.
- **Instrument ID:** base and quote, plus `P` for a swap, where a swap's base
  is the currency its contract is valued in (`XAU-USDT-SWAP` is
  `OKX.XAUUSDTP`), from `crates/venues/src/okx.rs`, with no exceptions.
- **Market definition:** each segment's header carries instrument,
  instrument ID, kind, base, quote, tick and lot size, and a swap's contract
  value under `market_definition`. Older segments name their market through
  their market directory's sidecar; see
  [Market Definitions](../../architecture/market-definitions.md).
- **Swap sizes are contracts.** Replay and live consumers scale them by the
  instrument's `instrument-metadata.json` multiplier, and by nothing else. So
  the recorder refuses a swap whose contract value has no entry there or
  differs from it: add or fix the entry first.
- **Spot sizes** are in the base and need no entry.
- **Which markets can be recorded:** the recorder refuses an instrument the
  venue does not list, an inverse swap, or an ID that does not spell its base
  and quote.

## Book and Trades

### The book

- **Venue channels:** `books` and `trades`.
- **`books`** sends one venue snapshot of 400 levels a side on subscribe,
  then level changes. A recorder restart resubscribes, which brings a new
  venue snapshot; that is the only time one arrives.
- **Rate:** about 10 book messages a second on ETH swap and 3 on MON swap
  (2026-10-24).
- **Before 2026-07-04** the recorder used `books5`: a venue snapshot of 5
  levels a side in every message. The exchange simulator reads those
  recordings as images.

### How far the book reaches

From the venue snapshot of the recorder's last subscribe, 2026-10-24:

| | BTC | ETH | MON |
| --- | --- | --- | --- |
| Swap | 400 levels a side, about 7 bps | 400, about 17 bps | 400, about 2,100 to 2,800 bps |
| Spot | 400, about 16 to 21 bps | 400, about 32 to 37 bps | 340 to 400, about 4,500 to 9,500 bps |

The Engine keeps an OKX book only within `max_book_depth_bps` of the
midpoint, 200 bps by default, so MON books are much shallower than OKX sends;
see
[How Much Book The Engine Keeps](../../concepts/market-data.md#how-much-book-the-engine-keeps).

### Trades

- **`trades`** messages carry several trades each.
- **Trades without a positive price and size** are archived but dropped by
  the normalizer (`level_events::is_print`), so replay and the live stream
  agree; see [Trades](../../architecture/venue-book-messages.md#trades).

### Trades against the book

- **Trades first.** All 399 matched spot BTC-USDT trades came before the
  change that showed them, and 3,264 of 3,545 swap ones; their changes
  followed within about 100 ms. The other 281 swap matches came 250 ms apart
  at the median: too slow to be the book leading rather than a cancel and a
  later trade at the same price.
- **The Engine applies each trade to the book on arrival**
  (`SourceExchange::trades_lead_the_book`); see
  [Adjusting Books for Trades](../../concepts/market-data.md#adjusting-books-for-trades)
  and the examples in
  [Handling Leading Trades](../../analysis/leading-trades.md#okx-exact-batch-examples).
- **In simulation,** OKX has a `Levels` queue model of changes with no book
  lead (`QueueModel::for_instrument`); see
  [Level Venue Measurements](../../concepts/simulator-fill-model/level-venue-measurements.md#okx-spot-and-swap).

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
- **A disconnect or restart is a gap.** OKX is live-only: a stopped recorder
  leaves a gap only an independent recording can fill. The recorder exits
  when the connection ends, the service manager restarts it, and the restart
  resubscribes for a new venue snapshot.
- **Feed validity** (unseeded, stale, crossed, gapped) is common to every
  venue; see [Feed Validity](../../architecture/feed-validity.md).

## Recording and Development

- **Binary:** `okx_recorder` (`crates/market_data/src/okx.rs`), run as
  `algo-mm-recorder-okx-spot` and `algo-mm-recorder-okx-perp`, one unit per
  category, generated from the production services config. Shared settings
  are in [Live Recording Setup](../../operations/recorder-setup/README.md).
- **Recorded instruments:** the file `MARKET_DATA_RECORDED_INSTRUMENTS`
  names lists OKX instrument IDs:

  ```json
  {
    "instruments": [
      { "inst_id": "MON-USDT" },
      { "inst_id": "MON-USDT-SWAP" }
    ]
  }
  ```

  `OKX_CATEGORY` (`spot` or `perp`) on a unit refuses an instrument of the
  other kind.
- **Lookup:** at startup and whenever the file changes, the recorder looks
  each instrument up on `/api/v5/public/instruments` (`OKX_REST_URL`).

| Variable | Default |
| --- | --- |
| `OKX_CATEGORY` | |
| `OKX_REST_URL` | `https://www.okx.com` |
| `OKX_WS_URL` | `wss://ws.okx.com:8443/ws/v5/public` |
| `OKX_BOOK_CHANNEL` | `books` (also `books5`, `bbo-tbt`, `books50-l2-tbt`, `books-l2-tbt`) |

### Output

```text
MARKET_DATA_ROOT/okx/<category>/events/<inst_id>/YYYY/MM/DD/START_STOP.avro
```

`<category>` is `spot` or `swap`: an `OKX_CATEGORY` of `perp` records under
`swap`.

### Backfill

None: OKX is live-only. See
[Data Backfill](../../operations/data-backfill/README.md).

### Venue documentation

- [OKX market data WebSocket channels](https://www.okx.com/docs-v5/en/#order-book-trading-market-data-ws-order-book-channel)
