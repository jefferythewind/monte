# Lighter Market Data

- **Lighter publishes aggregate price levels and trades.** We record its
  perpetual and spot markets from two public websocket channels per market:
  `order_book/{market_index}` and `trade/{market_index}`.
- **The book arrives as one full venue snapshot on subscribe, then changed
  levels only.** The snapshot is not capped by the subscription, so the book
  reaches far (over 1,200 bps on BTC), but a consumer that joins later never
  gets an image.
- **We record one event stream per market** and write no minute book
  snapshots.
- **Trades lead the book,** within about 143 ms, so the Engine applies each
  trade to its book on arrival. Liquidations arrive in the same trade
  message; deleveraging records at a zero price are dropped.
- **It is live-only.** A stopped recorder leaves a gap nothing can backfill.

Order entry: [Lighter Order Entry](../order-entry/lighter.md).
Shared recorder settings: [Live Recording Setup](../../operations/recorder-setup/README.md).
Venue docs: [Lighter WebSocket reference](https://apidocs.lighter.xyz/docs/websocket-reference.md).

## Contents

- [Instruments](#instruments)
- [Book and Trades](#book-and-trades)
- [Gaps and Validity](#gaps-and-validity)
- [Recording and Development](#recording-and-development)

## Instruments

- **Native ID:** the market index (`91` is the MON perp). Find one at
  `https://explorer.elliot.ai/api/markets`, or the documented endpoint at
  `https://apidocs.lighter.xyz/reference/get_markets`.
- **Instrument ID:** a perp is `<SYMBOL>USDCP` (`91`, MON, is
  `LIGHTER.MONUSDCP`), a spot market `<BASE><QUOTE>` (`weETH/USDC` is
  `LIGHTER.WEETHUSDC`), from `crates/venues/src/lighter.rs`.
- **Units:** a market whose size `multiplier` is not 1 is refused, so
  quantities are always base units and no `instrument-metadata.json` entry
  is needed.
- **Market definition:** each segment's header carries instrument, market
  index, kind, the venue's symbol (`MON`, `ETH/USDC`), base, quote, and size
  and price decimals under `market_definition`, so a market any installation
  recorded replays and registers. Definitions from schema 2 also carry
  `min_base_amount` and `min_quote_amount`, which simulation sizes orders
  by. See [Market Definitions](../../architecture/market-definitions.md).
- **Only perps can be traded;** spot markets are recorded for research.

## Book and Trades

Book:

- **One venue snapshot, then level deltas.** The order book channel sends an
  initial full venue snapshot (`subscribed/order_book`), then changed
  aggregate levels (`update/order_book`): each a level's new absolute
  quantity, `0` removing it. The recorder treats `subscribed/order_book` (and
  untyped book frames) as a venue snapshot, ignores `unsubscribed/order_book`
  acks, and drops `update/order_book` updates while unsynced.
- **Whole book.** The snapshot is not capped by the subscription. Levels
  seen on 2026-10-24 (lower bounds, counting only levels that changed): 385
  or more a side reaching 1,200 bps or more on BTC, 290 or more and 500 bps
  on ETH, 22 or more and 460 bps on MON; see
  [How far a book reaches](../../architecture/venue-book-messages.md#how-far-a-book-reaches).
- **Depth cap:** the Engine keeps only levels within `max_book_depth_bps`
  (200 bps by default) of the midpoint, so a MON book is much shallower than
  the venue sends.
- **Rates:** about 15 book messages a second on ETH and 1 on MON
  (2026-10-24).
- **Seeding:** with no image after subscribe, a consumer's feed is valid
  after 30 level updates (under a second on the fixture feeds, longer in a
  quiet market, and with less depth); see
  [How each venue seeds](../../architecture/market-data-feeds.md#how-each-venue-seeds).

Trades:

- **Several trades a message,** with liquidations in the same message; the
  recorder archives both. The aggressor side comes from the maker side (a
  maker ask means a buy).
- **Deleveraging records arrive at a zero price.** They are archived, but
  the normalizer drops any trade without a positive price and size, so replay
  and the live stream agree; see
  [Trades](../../architecture/venue-book-messages.md#trades).

How trades relate to the book:

- **Trades first.** 2,589 of 2,592 matched BTC trades came before the change
  that showed them, the change within 143 ms. On MON the change often comes
  in the same packet or within a few milliseconds; see
  [Handling Leading Trades](../../analysis/leading-trades.md).
- **So the Engine applies each trade to the book** as it arrives; see
  [Adjusting Books for Trades](../../concepts/market-data.md#adjusting-books-for-trades).
- **Simulation queue model:** level changes, trades first, no book lead; see
  [Level Venue Measurements](../../concepts/simulator-fill-model/level-venue-measurements.md#lighter).

Clock:

- **Replay runs on the recorder's receive time.** Each row also keeps the
  venue's timestamp (for the book, `last_updated_at` in microseconds or the
  message's `timestamp` in milliseconds; for a trade, its
  `transaction_time`) and a source sequence (the book `nonce`, or the trade
  ID). See [Timestamps](../../concepts/timestamps.md).

## Gaps and Validity

- **Live-only.** A stopped recorder leaves a gap; only an independent
  recording can fill it.
- **Nonce continuity check.** On each `update/order_book`, the recorder
  verifies that `begin_nonce` equals the previous book message's `nonce`
  (ignoring stale or duplicate updates with `nonce <= previous nonce`). On a
  mismatch it logs a warning, emits an empty-snapshot unseed marker, drops
  further updates until a fresh venue snapshot arrives, and unsubscribes and
  resubscribes `order_book/{market_index}`. Three consecutive gaps on one
  market without a contiguous update exit the recorder with an error so the
  service restarts.
- **The recorder exits with an error** when the websocket closes, errors, or
  the venue sends a Close frame, so the service restarts it. The restart
  resubscribes, which brings a new venue snapshot.
- **No re-seed for a late joiner.** Lighter sends a snapshot only on
  subscribe and the recorder publishes no minute image, so a consumer that
  joins later seeds from level updates and never holds a book it can prove
  complete; see
  [Feed Validity](../../architecture/feed-validity.md) and
  [Market Data Feeds](../../architecture/market-data-feeds.md).
- **Feed validity:** a feed goes stale after 30 s without data.

## Recording and Development

- **Binary:** `lighter_recorder`, run as `monte-recorder-lighter.service`.
  Code: `crates/market_data/src/lighter.rs` (tests in `lighter_tests.rs`);
  naming and the market definition in `crates/venues/src/lighter.rs`.
- **Recorded instruments:** the file lists market indexes, and nothing else:

  ```json
  { "instruments": [{ "market_index": 91 }, { "market_index": 1 }] }
  ```

- **Lookup:** at startup and whenever the file changes, the recorder looks
  each index up on `orderBooks` (`LIGHTER_REST_URL`, default
  `https://mainnet.zklighter.elliot.ai`, path `/api/v1/orderBooks`). Editing
  the file adds its new markets without a restart.
- **Refused:** an index the venue does not list, or a market whose size
  `multiplier` is not 1.

| Variable | Default |
| --- | --- |
| `LIGHTER_WS_URL` | `wss://mainnet.zklighter.elliot.ai/stream?readonly=true` |
| `LIGHTER_REST_URL` | `https://mainnet.zklighter.elliot.ai` |

- **Keepalive:** the recorder pings every 30 s.
- **Output:** one event stream per market,

  ```text
  MARKET_DATA_ROOT/lighter/<market_type>/events/<symbol>/YYYY/MM/DD/START_STOP.avro
  ```

  `<market_type>` is `perp` or `spot`. `<symbol>` is a perp's base (`MON`)
  or a spot market's instrument symbol (`WEETHUSDC`). Schema:
  [lighter_market_event.avsc](../../../crates/market_data/schemas/lighter_market_event.avsc).
- **Rows** are `Snapshot` (the subscribe image, or an empty unseed marker on
  a sequence gap), `L2Update` (changed levels), and `Trade` (trades and
  liquidation trades). Book rows keep the book `nonce`, `offset`, and
  `begin_nonce` where the venue sent them; trade rows keep the trade ID.
- **Backfill:** none; Lighter is live-only.
