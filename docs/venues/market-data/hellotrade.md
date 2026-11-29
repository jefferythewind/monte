# HelloTrade Market Data

- **HelloTrade is a perpetuals venue on Monad (chain 143),** recorded from
  its unauthenticated public websocket. It lists only perpetuals.
- **Its book is a level book sent as a full image every message:** the top
  levels a side (subscribed at 20, about 10 seen on BTC), with order counts,
  on a 100 ms interval. There is no order-by-order data.
- **We record one event stream per instrument:** book images, live trades,
  snapshot boundaries, trade corrections, and instrument metadata.
- **Trades carry no aggressor side and no trade ID.** The recorder infers the
  side from the best bid and offer and the tick rule; a trade it cannot sign
  is archived but never reaches signals.
- **Negative trade quantities are cancellations,** not sell prints. They are
  archived as corrections and never retract the earlier trade in replay.
- **Trades lead the book,** by about 50 ms, so the Engine applies each trade
  to its book on arrival, and the book is never capped by distance from the
  midpoint.
- **It is live-only.** A stopped recorder leaves a gap nothing can backfill.

Order entry: [HelloTrade Order Entry](../order-entry/hellotrade.md).
Shared recorder settings: [Live Recording Setup](../../operations/recorder-setup/README.md).
Venue docs: [books](https://docs.hello.trade/developer-tools/websocket-api/market-data/partial-order-book),
[trades](https://docs.hello.trade/developer-tools/websocket-api/market-data/live-trades).

## Contents

- [Instruments](#instruments)
- [Book and Trades](#book-and-trades)
- [Gaps and Validity](#gaps-and-validity)
- [Recording and Development](#recording-and-development)

## Instruments

- **Instrument ID:** symbol, quote currency, `P`, so `BTC` is
  `HELLOTRADE.BTCUSDCP`, from the naming rule in
  `crates/venues/src/hellotrade/market.rs`.
- **Native ID:** HelloTrade's symbol (`BTC`, `NVDA`), the same `native_id`
  order entry trades.
- **Units:** the recorder refuses a symbol carrying a contract size, so
  quantities are always in the underlying and no `instrument-metadata.json`
  entry is needed.
- **Market definition:** each segment's header carries, under
  `market_definition`, the instrument, symbol, numeric ID (the one orders
  sign as `market`), kind (always `perp`), base, quote (`USDC`), and price
  and quantity precisions. Newer segments also carry the order limits the
  listing gives, as the venue sent them: `min_quantity`, `max_quantity`,
  `quantity_increment`, and `max_order_value`, which simulation uses to size
  orders. Older segments name their market through their market directory's
  sidecar (`legacy-market.json`). See
  [Market Definitions](../../architecture/market-definitions.md).

## Book and Trades

Book:

- **Every book message is a venue snapshot** of the top levels a side, at
  the subscribed depth and interval (default 20 levels, 100 ms). In practice
  about 10 levels a side, and about 0.2 book messages a second on BTC
  (2026-10-24), since HelloTrade trades rarely; see
  [Venue Book Messages](../../architecture/venue-book-messages.md).
- **Levels carry order counts.** A level is almost always one order at a
  price with eight decimals, so an order of ours on a coarser tick is usually
  at the front of its own level.
- **Every book message replays as a `BookSnapshot`,** so a feed is complete
  from the first book packet with no seeding step; see
  [How each venue seeds](../../architecture/market-data-feeds.md#how-each-venue-seeds).
- **No depth cap.** Unlike most level venues, the Engine does not cut
  HelloTrade's book to `max_book_depth_bps` from the midpoint, but it does
  wait for a book image and does apply leading trades; see
  [How Much Book The Engine Keeps](../../concepts/market-data.md#how-much-book-the-engine-keeps).
- **A book checkpoint seeds each new segment;** checkpoint rows are marked.
- **This feed suits snapshot-based research,** not exact order-level queue
  reconstruction.

Trades:

- **One trade per message.**
- **No aggressor side or trade ID.** Direction is inferred from the BBO and
  tick rule (`infer_side`; a trade at the touch takes its side from the
  touch) and stored in the archive. A trade with no inferable direction is
  archived but omitted from signals.
- **Identical prints are kept**, not deduplicated by price and time.
- **Tiny prints.** 1e-8 BTC prints arrive about twice a minute; the
  simulator's trade-through cap exists for them.
- **Negative quantities are trade cancellations**, never sell prints. They
  are kept as typed correction records and reported as live status events.
- **Replay skips corrections** and reports their count per instrument and
  requested interval. It does not retract canceled trades or subtract their
  volume, because the Engine cannot undo earlier trades.
- **Corrections never** generate trade signals or modify the snapshot book.
- **Any trade without a positive price and size** is dropped by the
  normalizer, as on every level venue; see
  [Trades](../../architecture/venue-book-messages.md#trades).

How trades relate to the book:

- **Trades lead the book.** Over 2026-10-20 to 10-22, 8,233 BTC trades came
  50 ms (median) before the image that showed them, and 89 after. Smaller
  samples at the touch (about a minute each) put the lead at 43 to 48 ms
  median, every trade taken off its level by the next image; see
  [Handling Leading Trades](../../analysis/leading-trades.md#hellotrade).
- **So the Engine applies each trade to the book** as it arrives
  (`trades_lead_the_book`); see
  [Adjusting Books for Trades](../../concepts/market-data.md#adjusting-books-for-trades).
- **Simulation queue model:** book images, trades first, no book lead; see
  [Level Venue Measurements](../../concepts/simulator-fill-model/level-venue-measurements.md#hellotrade).
  HelloTrade order entry has no modify, so a reprice keeps no queue priority.

Clock:

- **Replay runs on receive time,** preserving cross-channel causality.
  HelloTrade stores receive time under `timestampNs`; see
  [Timestamps](../../concepts/timestamps.md).

## Gaps and Validity

- **Live-only.** A stopped recorder leaves a gap; only an independent
  recording can fill it. There is no historical order-book backfill adapter.
- **A restart resubscribes,** which brings a new image on the next book
  message, so the book recovers at once.
- **Reconnects skip the initial recent-trade snapshot** until each symbol's
  zero-quantity boundary arrives, avoiding duplicate prints.
- **The recorder exits with an error** on a websocket close, 45 s with no
  message, or 60 s with no archived data (a socket can pong while the
  market-data subscription is stuck), so the service restarts it.
- **Feed validity:** a feed goes stale after 30 s without data. Instrument
  and snapshot-boundary messages are published as envelopes with no updates,
  so the publisher sequence has no holes; see
  [Feed Validity](../../architecture/feed-validity.md).

## Recording and Development

- **Binary:** `hellotrade_recorder` in `market_data_recorder`, run as
  `algo-mm-recorder-hellotrade.service`. Code:
  `crates/market_data/src/hellotrade/` (`mod.rs` for the connection,
  `event.rs`, `avro.rs`, `metadata.rs`); naming and the market definition in
  `crates/venues/src/hellotrade/market.rs`.
- **Required:** `MARKET_DATA_RECORDED_INSTRUMENTS`, `MARKET_DATA_ROOT`,
  `MARKET_DATA_SEGMENT_SPOOL`, and `SEGMENT_SECONDS=900`. No API key.
- **Optional:** `RUN_SECONDS` bounds a diagnostic run (without it a run ends
  after 24 hours); `AVRO_CODEC` and `AVRO_ZSTD_LEVEL` work as for the other
  recorders.

| Variable | Default | Values |
| --- | --- | --- |
| `HELLOTRADE_WS_URL` | `wss://marketdata.app.hello.trade/ws` | |
| `HELLOTRADE_LEVELS` | `20` | 1, 5, 10, 20, 100 |
| `HELLOTRADE_ORDERBOOK_INTERVAL_MS` | `100` | 100, 1000, 2000 |

- **Recorded instruments:** the file lists HelloTrade symbols, the
  `native_id` order entry trades, and nothing else:

  ```json
  { "instruments": [{ "native_id": "BTC" }, { "native_id": "NVDA" }] }
  ```

- **Lookup:** at startup the recorder reads the `instruments` channel's
  listing on a connection of its own. It refuses a symbol the venue does not
  list, or one carrying a contract size.
- **Subscriptions:** `instruments`, `orderbook` (with the configured levels
  and interval), and `trades`.
- **Restarts:** the production service restarts on disconnect or a stale
  feed. SIGINT flushes and finalizes files.
- **Its own archive writer.** HelloTrade differs from the
  [recording contract](../../operations/recorder-setup/README.md#recording-contract):
  it does not yet finalize a crashed run's open file on start (run the
  [finalizer](../../operations/recorder-setup/repair.md)), and starts its
  first file at its first event.
- **Location:** `hellotrade/events/<raw_symbol>/YYYY/MM/DD/`, using
  [schemas/hellotrade_market_event.avsc](../../../crates/market_data/schemas/hellotrade_market_event.avsc).
- **Each record** has typed receive and source timestamps, session ID,
  sequence, symbol, and checkpoint flag.
- **A typed Avro union** holds book levels (with order counts), trades with
  inferred side and snapshot flag, snapshot-end markers, trade corrections,
  or instrument metadata. No JSON event body is stored or parsed in replay.
- **The finalized-file spool** registers canonical symbols in Postgres for
  upload and dashboard coverage.
- **Backfill:** none; HelloTrade is live-only.

Fixture generation:

- **For deterministic fixtures,** set `HELLOTRADE_INPUT_JSONL` to a recording
  with `received_ns` and `message` per line.
- **Offline mode** disables the live stream and resolves the recorded
  symbols from the instrument listing the recording opens with.
- **Use an isolated data root** and no segment spool when generating test
  archives.
