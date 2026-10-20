# Feed Validity

A strategy prices only against feeds it can trust. Every feed in its config is
either valid or invalid, and while any feed is invalid the strategy evaluates no
Actor and submits no order. This page lists every way a feed can be invalid,
what happens while it is, and what makes it valid again. For how each venue's
book is built in the first place, see
[Market Data Feeds](market-data-feeds.md).

## Contents

- [What invalid means](#what-invalid-means)
- [The cases](#the-cases)
  - [Not yet seeded](#not-yet-seeded)
  - [Stale](#stale)
  - [Crossed](#crossed)
  - [Sequence gap](#sequence-gap)
- [Recorder snapshots after seeding](#recorder-snapshots-after-seeding)
- [Where validity shows](#where-validity-shows)
- [What does not make a feed invalid](#what-does-not-make-a-feed-invalid)

## What invalid means

While any feed in a strategy's config is invalid:

- No Actor is evaluated, so no new order is submitted, modified, or cancelled by
  an Actor.
- PnL is still marked, so an operator sees a position carried in.
- The strategy keeps its mode. When every feed is valid again, the first cycle
  evaluates every Actor rather than waiting for a Signal to move, so the
  strategy quotes straight away.

Orders already resting are left alone for an unseeded feed, since a strategy
has none before its feeds first seed. A stale, crossed, or gapped feed cancels
them; see [Stale](#stale), [Crossed](#crossed), and
[Sequence gap](#sequence-gap).

Once every feed has been valid, a feed going invalid also changes what order
events do. An event no longer wakes the order's Actor, so a cancel or fill
cannot prompt a requote; instead the strategy cancels every order it can. That
covers a submit acknowledged after the feed went invalid, which a venue that
cancels by venue order ID could not cancel before.

`MarketDataEngine::feed_is_valid` is the one place that decides: a feed is valid
when it is seeded, not stale, not crossed, and not waiting out a sequence gap.

## The cases

| Case | Applies to | Becomes invalid when | Becomes valid when | Open orders |
| --- | --- | --- | --- | --- |
| [Not yet seeded](#not-yet-seeded) | Live and replay | At startup, always | A snapshot arrives, or 30 level updates do | None yet |
| [Stale](#stale) | Live only | Data arrives more than 30 s old | Data arrives 30 s old or less | Cancelled |
| [Sequence gap](#sequence-gap) | Live only, order-by-order venues | A message from the recorder is missed | The next recorder snapshot | Cancelled |
| [Crossed](#crossed) | Live and replay | Its best bid is above its best ask | Order-by-order: a recorder snapshot leaves it uncrossed. Level: an update uncrosses it | Cancelled |

### Not yet seeded

Every feed starts invalid. A book built from a few deltas lacks whatever was
already resting when the consumer connected, which is the depth nearest the
touch, so it is too thin and usually too wide.

A feed becomes valid, once, in one of two ways:

- **A snapshot.** It carries the whole book. This is a venue snapshot
  (Binance, Hyperliquid, and Databento send every book update as one), or a
  recorder's book
  snapshot for an order-by-order venue (Kuru, KURU2, Perpl, Drake, Crystal).
  Those recorders publish one at startup, when a market joins, and every
  minute, so a live strategy waits up to about a minute. After seeding, each
  later recorder snapshot resyncs the book; see
  [Recorder snapshots after seeding](#recorder-snapshots-after-seeding). Venue
  snapshots are always applied.
- **`LEVEL_UPDATES_TO_SEED` (30) level updates**, for venues that send a
  snapshot only on subscribe (Coinbase, Bybit, OKX, Lighter). A level update
  names an absolute quantity at a price, so enough of them fill in the book
  around the touch. This measures activity, not completeness: a quiet market
  takes longer and arrives with less depth. Order updates from an
  order-by-order venue never count; those feeds wait for a book snapshot.

Replay holds a strategy the same way, seeding from the newest archived book
snapshot at or before the start. A run whose feed never seeds fails rather
than reporting a flat result.

### Stale

Live only. A feed goes stale when an update arrives more than 30 seconds old,
measured as wall clock minus the update's timestamp. That timestamp is the
block time for an on-chain venue and the time the recorder received the
message for the others, so the age covers both a recorder that has fallen
behind the chain and a backlog between the recorder and the strategy.

When a feed goes stale, the live runtime:

1. marks the feed invalid, so no Actor runs;
2. cancels every open order of the strategy, recorded with action trigger
   `stale_feed`, because quotes left resting were priced from data the strategy
   can no longer see;
3. logs `live feed <instrument> stale: data arrived <age>s old ...` and writes
   the same as an error to the strategy log.

The stale update is still applied to the book, so the book keeps catching up.
The feed is valid again as soon as an update arrives 30 seconds old or less.
That logs `live feed <instrument> fresh again: data arrived <age>s old` and
writes the same as info to the strategy log, and the strategy requotes in the
mode it was in.

Only arriving data is measured. A market with no activity sends nothing, so it
never goes stale; see
[What does not make a feed invalid](#what-does-not-make-a-feed-invalid).

The limit is `STALE_FEED_AGE_NS` in `algo_mm_bot`. Shadow live applies the same
rule.

### Crossed

Live and replay. A feed is crossed while its best bid is above its best ask, as
the strategy's own book sees it after a packet. No venue's book can cross, so a
crossed book is missing an update or holds one it should not, and its prices
cannot be quoted against. A locked book, with the best bid equal to the best
ask, is not crossed.

When one of a strategy's feeds becomes crossed, the strategy:

1. treats the feed as invalid, so no Actor runs;
2. cancels every open order, recorded with action trigger `crossed_book`;
3. in live and shadow, logs `live feed <instrument> crossed: best bid <bid>
   above best ask <ask>; ...`, ending with what releases it (`holding until it
   uncrosses`, or for an order-by-order feed `holding until a recorder snapshot
   shows it uncrossed`), and writes the same as an error to the strategy log.

Updates keep being applied. When the feed is valid again depends on the venue:

- **Order-by-order venues** (fed by recorder snapshots): only once a recorder
  snapshot leaves the book uncrossed. A delta that uncrosses the book is not
  proof it is right again, since whatever crossed it may still be missing. The
  recorder publishes a snapshot every minute, and one that differs from the
  book replaces it (see
  [Recorder snapshots after seeding](#recorder-snapshots-after-seeding)), so a
  book crossed by a lost update recovers within about a minute. A snapshot that
  is itself crossed keeps the feed invalid. Meanwhile the feed's status shows
  `held_until_snapshot`, and `crossed` only while the book itself is.
- **Level venues**, which get no periodic snapshot: as soon as an update leaves
  the book uncrossed.

Either way this logs `live feed <instrument> uncrossed` and writes the same as
info to the strategy log, and the strategy requotes in the mode it was in.

Replay streams an order-by-order feed's archived deltas after one seeding
snapshot, so a feed that crossed in replay would stay invalid for the rest of
the run, or in strategy simulation until the next day's chunk re-seeds it.
Archived deltas are the recorder's own, so this needs the recorder's
book itself to cross.

### Sequence gap

Live only, for feeds built from recorder snapshots (Kuru, KURU2, Crystal,
Perpl, Drake). Their recorders number each market's messages from 0 within a
session (`publisher_sequence`, `publisher_session_id`). A message whose number
skips one, or that starts a new session because the recorder restarted, means
updates were lost between the recorder and the strategy. That includes messages
the recorder dropped itself when its NATS send queue was full.

When that happens, before the packet is applied, the live runtime:

1. marks the feed invalid, so no Actor runs;
2. cancels every open order, recorded with action trigger `sequence_gap`;
3. logs `live feed <instrument> missed <n> message(s) from its recorder ...`
   (or `recorder restarted`) and writes the same as an error to the strategy
   log.

Deltas keep being applied. The feed is valid again at the recorder's next
snapshot, within about a minute, which resyncs the book (see
[Recorder snapshots after seeding](#recorder-snapshots-after-seeding)) and
logs `live feed <instrument> recovered at a recorder snapshot after missing
messages`. If that snapshot leaves the feed invalid for another reason, such as
a crossed book, the line says `... but is still crossed; orders stay
cancelled` instead. A recorder snapshot that itself follows a gap needs no
hold, since it restores the book.

Level and venue-snapshot feeds are not checked: their recorders number
messages by archive record, which can skip numbers that were never published
live, and they have no periodic snapshot to recover from.

## Recorder snapshots after seeding

An order-by-order recorder publishes its book every minute, in order with its
deltas, so the snapshot is the book as the recorder holds it. Each one a seeded
feed receives is compared with the feed's book, order by order: ID and size at
each price. The order of a level's orders and their queue sequences are not
compared, since the feed re-sorts each level on every update and Drake's
updates carry no queue sequence while its snapshots do.

- **The same:** nothing happens. No Signal is called, and if the packet held
  nothing else the market data engine skips its end-of-packet phase for every
  caller (strategy, simulation, signal sampling), so a quiet minute costs
  nothing and changes nothing; an `Accumulator` does not count it as a packet.
- **Different:** an update was missed or misread between the recorder and the
  strategy. The book is replaced and book Signals get one
  `on_multi_level_book_update` marked `is_recorder_resync`, so they reprice
  from the corrected book. It is not market activity, so a Signal that takes
  it as a book update sees it as synthetic, and `MarketDataCounter` and the
  signal samplers ignore it. The feed keeps its blockchain attributes, which
  a snapshot does not carry. Live logs `live feed <instrument> resynced from
  a recorder snapshot: ...` (shadow logs it as `shadow-live feed ...`) and
  writes the same as an error to the strategy log.

Replay delivers the recorder's minute snapshots too, each after the records
through the block it is valid as of, where live publishes it, and leaves
replay's own book alone. The records are the recorder's own, so a resync in
replay means a parser or the recorder disagrees with itself rather than a lost
message; strategy simulation and signal sampling print, per feed, how many
snapshots they checked and how many resynced. Only snapshots that name their
block (`blockNumber`, or `snapshotBlockNumber`, written by the shared on-chain
recorder) are delivered: older recorders wrote the position of a resting order
or a wall-clock minute, which can trail or lead the contents, so their archives
seed once as before.

## Where validity shows

- **Strategy status** (`strategy.<id>.status`): `feeds_valid`, and a `feeds`
  list with `valid`, `stale`, `crossed` (its book is crossed now),
  `held_until_snapshot` (an order-by-order feed that crossed and has not had an
  uncrossed recorder snapshot since), and `sequence_gap` per instrument.
- **Viewer**: a held strategy is badged `crossed`, `awaiting snapshot` (held
  until a recorder snapshot though its book has uncrossed), `gap`, `stale`, or
  `unseeded`, naming the feeds holding it; an unseeded ladder is marked rather
  than shown as a thin book.
- **Strategy log** (the viewer's log pane and the strategy log file): going
  stale or crossed is an `ERROR` line, becoming fresh or uncrossed an `INFO`
  line. "Errors only" hides the `INFO` lines.
- **Live loop** (stdout, so journald): the status line names every invalid feed
  in `waiting_for_feeds`; the first full seeding, going stale or crossed, and
  recovering are logged.

## What does not make a feed invalid

These leave a feed valid even though its book may be wrong or old. Each is a
known gap.

- **A recorder that stops publishing.** Recorders send no heartbeat, so silence
  from a dead recorder looks the same as a quiet market. Only data that does
  arrive is checked for age.
- **A missed message on a level feed.** Live market data travels over Core
  NATS, which can drop messages. Only feeds built from recorder snapshots are
  checked for a sequence gap, so a dropped update on a level feed leaves its
  book wrong without notice.
- **A wrong book that is not crossed.** A recorder that misparses an event, a
  KURU2 recorder whose book differs from the chain's (it logs the difference
  once per window but cannot repair it), or a missed message produces data that
  is fresh and wrong. Only a wrong book that crosses is caught.
