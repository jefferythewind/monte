# Feed Validity

- **While any feed in a strategy's config is invalid, the strategy evaluates
  no Actor and submits no order.** PnL is still marked, the strategy keeps its
  mode, and it requotes on the first cycle once every feed is valid again.
- **There are four cases:** not yet seeded (live and replay), stale (live:
  data more than 30 s old, or nothing at all for 30 s, 90 s on chain; valid
  again once data arrives under 2 s old), crossed (live and replay: best bid
  above best ask), and gapped (live: the publisher sequence skips, then a 10 s
  hold; or the publisher session changes, until the new session's book
  snapshot re-seeds the feed, at most 130 s on a feed that gets a whole book
  every minute and 10 s on one that gets it only on subscribe).
- **Stale, crossed, and gapped feeds cancel every open order;** an unseeded
  feed leaves resting orders alone.
- **A feed seeds from a snapshot, or from 30 level updates** on venues that
  send a snapshot only on subscribe (Coinbase, OKX, Lighter) and Bybit. After
  seeding, the live runtime ignores recorder book snapshots, except the first
  after a feed's publisher session changes, which re-seeds it and ends the
  hold the session change put on the feed.
- **A recorder that stops publishing goes stale on the wall clock;** a wrong
  book that does not cross stays valid.

How each venue's book is built: [Market Data Feeds](market-data-feeds.md).
Which clock age reads: [Timestamps](../concepts/timestamps.md).

## Contents

- [What invalid means](#what-invalid-means)
- [The cases](#the-cases)
  - [Not yet seeded](#not-yet-seeded)
  - [Stale](#stale)
    - [Silent feeds](#silent-feeds)
  - [Crossed](#crossed)
  - [Gapped](#gapped)
  - [A new publisher session](#a-new-publisher-session)
- [Where validity shows](#where-validity-shows)
- [What does not make a feed invalid](#what-does-not-make-a-feed-invalid)

## What invalid means

`MarketDataEngine::feed_is_valid` is the one place that decides: a feed is
valid when it is seeded, not stale, not gapped, and not crossed. While any
feed in a strategy's config is invalid:

- No Actor is evaluated, so no Actor submits, modifies, or cancels an order.
- PnL is still marked, so an operator sees a position carried in.
- The strategy keeps its mode. When every feed is valid again, the first cycle
  evaluates every Actor rather than waiting for a Signal to move, so the
  strategy quotes straight away.
- Resting orders: left alone for an unseeded feed (a strategy has none before
  its feeds first seed); cancelled for a stale, crossed, or gapped feed.
- Once every feed has been valid, a feed going invalid also changes what order
  events do: an event no longer wakes the order's Actor, so a cancel or fill
  cannot prompt a requote; instead the strategy cancels every order it can.
  That covers a submit acknowledged after the feed went invalid, which a venue
  that cancels by venue order ID could not cancel before.

## The cases

| Case | Applies to | Becomes invalid when | Becomes valid when | Open orders |
| --- | --- | --- | --- | --- |
| [Not yet seeded](#not-yet-seeded) | Live and replay | At startup, always | A snapshot arrives, or 30 level updates do | None yet |
| [Stale](#stale) | Live only | Data arrives more than 30 s old, or [nothing arrives](#silent-feeds) for 30 s (90 s on chain) | Data arrives less than 2 s old | Cancelled |
| [Crossed](#crossed) | Live and replay | Its best bid is above its best ask | An update uncrosses it | Cancelled |
| [Gapped](#gapped) | Live only | Its publisher sequence skips | 10 s later | Cancelled |
| [Gapped](#a-new-publisher-session), new session | Live only | Its publisher session changes | The new session's first book snapshot is applied (and, if its first envelope here was past sequence 0, 10 s have passed), or, without one, 130 s pass (a feed that gets a whole book every minute) or 10 s (one that gets it only on subscribe) | Cancelled |

Stale, crossed, and gapped apply the same way in shadow live. In each, updates
keep being applied to the book while the feed is invalid, and on recovery the
strategy requotes in the mode it was in.

### Not yet seeded

Every feed starts invalid. A book built from a few deltas lacks what was
already resting when the consumer connected, which is the depth nearest the
touch, so it is too thin and usually too wide. Per-venue timing:
[How each venue seeds](market-data-feeds.md#how-each-venue-seeds).

A feed seeds in one of two ways:

- **A snapshot.** It replaces the book outright, however deep the
  subscription reaches (Databento's is the best bid and ask alone). Either a
  venue snapshot, or a recorder's book snapshot for an order-by-order venue
  (Kuru, KURU2, Perpl, Drake, Crystal), which a live strategy waits up to
  about a minute for. After seeding, the live runtime ignores a recorder's
  later book snapshots; venue snapshots are applied, except on a seeded
  order-by-order feed, which never legitimately gets one (see
  [A new publisher session](#a-new-publisher-session)).
- **`LEVEL_UPDATES_TO_SEED` (30) level updates**, only for venues that send a
  snapshot only on subscribe (Coinbase, OKX, Lighter), plus Bybit: its
  recorder has sent an image every minute since 2026-10-29, but a replay of an
  older recording would wait for one that never comes.
  - Every other venue has a whole book coming within the minute, so its feed
    waits rather than pricing against whatever levels happen to have moved.
    Binance's diff-depth stream and Kraken's `book` channel send level updates
    and book images both, and seed only from the images
    (`SourceExchange::feed_waits_for_a_snapshot`).
  - Enough absolute level quantities fill in the book around the touch, but
    this measures activity, not completeness: a quiet market takes longer and
    arrives with less depth.
  - Order updates from an order-by-order venue never count; those feeds wait
    for a book snapshot.

Seeding is not a latch:

- A snapshot with no levels on either side means the recorder has lost the
  book, not that the book is empty. It leaves the feed unseeded until the next
  snapshot with levels.
- The Binance diff-depth recorder sends one when a diff goes missing, and
  nothing further for that market until a REST snapshot bridges the diffs it
  is buffering, so the feed is invalid exactly as long as the book is unknown.
- The Kraken recorder sends no such marker. When a book message fails its
  checksum it publishes that pair's trades alone until the snapshot its
  resubscribe brings replaces the book, so a seeded feed stays seeded and
  holds a stale book for that gap. Three mismatches with no verified update
  between them end the recorder, which goes stale rather than invalid.
- A one-sided book is still a book, and seeds.

Replay holds a strategy the same way, seeding from the newest archived book
snapshot at or before the start. A run whose feed never seeds fails rather
than reporting a flat result.

### Stale

Live only. A feed goes stale when an update arrives more than 30 seconds old.

- **Age** is wall clock minus the time the data describes: the recorder's
  receive time (the update's timestamp) or, for an on-chain venue, the block
  time the envelope carries.
- Why block time on chain: on-chain updates run on receive time too, but a
  block's data is as old as the block. A recorder fed old blocks by a lagging
  RPC node receives them late, so only block time shows them old. The age
  covers both a recorder behind the chain and a backlog between recorder and
  strategy. See [Timestamps](../concepts/timestamps.md) for why ordering and
  age read different clocks.

When a feed goes stale, the live runtime:

1. marks the feed invalid, so no Actor runs;
2. cancels every open order, with action trigger `stale_feed`, because quotes
   left resting were priced from data the strategy can no longer see;
3. logs `live feed <instrument> stale: data arrived <age>s old ...` and writes
   it as an error to the strategy log.

Recovery:

- The stale update is still applied, so the book keeps catching up.
- Valid again only once an update arrives **under 2 seconds** old, not as
  soon as one is under 30: a recorder working through a backlog crosses 30
  seconds on its way down, and quoting then would price against data still
  most of 30 seconds behind.
- Why 2 seconds: an on-chain venue's block time is in whole seconds and the
  `default` channel carries finalized blocks (about 0.57 s after proposal),
  so its data arrives up to about 2 seconds old even when caught up. The
  proposed channel arrives about 0.55 s sooner; the limit is the same.
- Logs `live feed <instrument> fresh again: data arrived <age>s old (under
  2s)`, written as info to the strategy log.

Limits: `STALE_FEED_AGE_NS` and `FRESH_FEED_AGE_NS` in `algo_mm_bot`.

#### Silent feeds

Age measures only data that arrives, and a recorder that has died sends
nothing to measure: the book stops moving and the strategy would keep quoting
around it. So the live loop also checks on its own clock, and a feed goes
stale when **no envelope has arrived for it** for longer than its limit:

| Feed | Default limit | Why |
| --- | --- | --- |
| Off-chain venue (Binance, Bybit, Coinbase, OKX, Kraken, Hyperliquid, Lighter, Databento, HelloTrade) | 30 s | Each recorder publishes every venue stream message it receives, and a venue stream keeps sending while its market trades. The same 30 s that makes arriving data stale. |
| On chain (Kuru, KURU2, Perpl, Drake, Crystal) | 90 s | The recorder publishes only blocks that touch the market, so a quiet market can send no update for minutes. It also publishes the whole book every minute of block time, which is the signal a healthy quiet feed always sends: one minute, plus the same 30 s. |

In the committed fixture recordings, no off-chain venue feed goes longer than about
11 s without an envelope (Binance and Coinbase MON), and a quiet Crystal MON
market goes over 5 minutes without an update while its minute snapshots keep
coming; the silent-feed tests replay both.

- **Any envelope counts,** with or without a packet: a recorder publishes
  every envelope it numbers, even one that normalizes to no update (see
  [Gapped](#gapped)). So does an on-chain recorder's minute book snapshot,
  though the runtime does not apply it to a seeded book.
- Recorders send no heartbeat. A `heartbeat` envelope names no instrument, so
  it could not keep a feed alive even if one were sent.
- Watching a feed starts with its first envelope; before that it is unseeded,
  which holds the strategy anyway.
- A run can set its own limit per feed in the runtime JSON,
  `max_feed_silence_seconds` (see
  [Config Schema](../reference/config-schema.md#runtime-config)). An on-chain
  limit at or under a minute holds a quiet but healthy feed between its
  snapshots. An off-chain market that can go quiet for more than 30 s, such as
  a thinly traded one or Databento outside trading hours, needs a longer
  limit, or it holds the strategy while quiet.
- The check runs only when no message is waiting, so a packet already
  received counts before its feed is judged silent.
- Limits: `EXCHANGE_FEED_SILENCE_LIMIT_NS` and `ONCHAIN_FEED_SILENCE_LIMIT_NS`
  in `algo_mm_bot/feed_silence.rs`.

When a feed goes silent, the live runtime does what late data does: marks
the feed stale, cancels every open order with action trigger `stale_feed`,
and logs `live feed <instrument> stale: nothing arrived for <seconds>s (limit
<limit>s); ...` as an error to the strategy log. It recovers the same way
too, once data arrives under 2 seconds old, logging `fresh again`. When that
data is an on-chain recorder's minute snapshot, which the runtime does not
apply, the strategy requotes in a cycle of its own (action trigger
`feed_hold_released`) rather than waiting for the next update.

### Crossed

Live and replay. A feed is crossed while its best bid is above its best ask,
as the strategy's own book sees it after a packet. No venue's book can cross,
so a crossed book is missing an update or holds one it should not, and cannot
be quoted against. A locked book (bid equals ask) is not crossed.

When a feed becomes crossed, the strategy:

1. treats the feed as invalid, so no Actor runs;
2. cancels every open order, with action trigger `crossed_book`;
3. in live and shadow, logs `live feed <instrument> crossed at
   publisher_sequence <sequence>, publisher_session_id <session>: best bid
   <bid> above best ask <ask>; ...` and writes it as an error to the strategy
   log.

The feed is valid again as soon as an update leaves it uncrossed, which logs
`live feed <instrument> uncrossed at publisher_sequence <sequence>,
publisher_session_id <session>` (info in the strategy log).

Reading the log lines:

- They name the live envelope whose updates crossed (or uncrossed) the book,
  as the envelope names itself, so the message can be found on the live
  stream or in the archive, where the recorder writes the same counter as
  `sequenceNumber`.
- The pair brackets the envelopes to read back: the one that broke the book
  and the one that happened to correct it.
- The sequence counts from zero per publisher session, so it names an
  envelope only together with the session; crossings with different sessions
  came from different recorder processes.
- Either field is left out when the envelope did not carry it; both are left
  out in replay, which has no envelopes.

A feed rarely gets here, because both venue kinds uncross themselves in the
same update that would have crossed them, logging a `WARN` line: an
order-by-order feed removes the orders a trade or resting order crosses, a
level feed removes the levels a delta crosses (see [Removal of stale orders
and levels](market-update-types.md#removal-of-stale-orders-and-levels)). What
still reaches the hold:

- a trade on a level venue, which names no level and proves nothing;
- a level batch whose own levels cross, which says both sides at once and is
  deliberately applied and left crossed for this hold;
- a book a snapshot seeds crossed.

Such a book stays crossed until an update happens to correct it, since the
live runtime does not resync from recorder snapshots after seeding.

### Gapped

Live only. Every recorder numbers the envelopes it publishes for an instrument
from zero, one up per envelope, in `publisher_sequence`. The live stream is
Core NATS, best effort with no redelivery, so a skipped sequence means
messages were dropped between recorder and strategy. The book is then missing
an update, and nothing resyncs it: the live runtime does not re-seed from
recorder snapshots once a feed is seeded.

When a feed skips a sequence, the strategy:

1. treats the feed as invalid, so no Actor runs;
2. cancels every open order, with action trigger `feed_gap`;
3. logs `live feed <instrument> lost <n> messages: publisher_sequence went from
   <last> to <seen> on publisher_session_id <session>; ...` and writes it as
   an error to the strategy log.

Recovery:

- Valid again 10 seconds later, logging `live feed <instrument> valid again
  after its 10s hold for lost messages` (info). The strategy requotes in a
  cycle of its own (action trigger `feed_hold_released`) once no packet is
  waiting, rather than at the next packet.
- The hold runs on the live loop's own clock, not on arriving data, so a feed
  that goes quiet right after its gap still comes back on time: the loop
  wakes when the hold runs out. Limit: `FEED_GAP_HOLD_NS` in `algo_mm_bot`.
- A gap that lands while a feed is already held is logged in its own right and
  pushes the hold out from when it arrived.
- The hold is a wait, not a repair. Most gaps are one message in a busy book,
  which later updates to the same levels supersede. What a gap leaves behind
  is a level whose removal was lost, and the next update that crosses it drops
  it (see [Removal of stale orders and
  levels](market-update-types.md#removal-of-stale-orders-and-levels)); the
  hold buys time for that before the strategy prices. A book still wrong after
  the hold shows up as [crossed](#crossed) or [stale](#stale).

What counts:

- The sequence is counted per envelope, not per packet. An envelope whose
  updates normalize to nothing a strategy applies carries no packet (a
  Hyperliquid `bbo` becomes a status update with no book change) but still
  consumed a sequence, so the runtime takes every envelope and the packet is
  only what it may apply afterwards.
- So every recorder must publish each number it takes. A recorder that
  numbers a message and does not publish it leaves a hole that reads here as
  a loss; a message with nothing to normalize (a HelloTrade instrument or
  snapshot boundary, a Databento trade whose side cannot be inferred) is
  published as an envelope with no updates rather than skipped.
- Venue-agnostic: every recorder numbers envelopes the same way, so one check
  covers every feed.
- Not gaps: a sequence at or below the furthest seen (a repeat or reordering,
  which loses nothing). A changed `publisher_session_id` is not a gap either,
  but it holds the feed: see [A new publisher session](#a-new-publisher-session).

### A new publisher session

Live only. A changed `publisher_session_id` means the feed's book followed a
stream that has ended:

- a recorder that restarted and began numbering again, having lost whatever
  arrived while it was down; or
- the on-chain proposed channel's
  [resync](../reference/market-data-spec/onchain-engine.md#proposed-channel),
  replacing a book an abandoned proposal changed.

It is also what a forged envelope would claim in order to swap a whole book
into a valid feed. So a session change on a seeded feed is a feed-validity
event, never a silent replacement. (On a feed not yet seeded, which already
holds the strategy and has no book to distrust, it only waits for the new
session's snapshot, with no hold or cancel of its own.) The strategy:

1. restarts the sequence tracking from the new session;
2. marks the feed gapped, so no Actor runs, and cancels every open order,
   with action trigger `feed_gap`;
3. logs `live feed <instrument> began publisher_session_id <new> (was
   <old>); cancelling open orders and holding until a book snapshot from the
   new session re-seeds it (at most <10 or 130>s)`, written as an error to
   the strategy log.

Recovery:

- The next book snapshot for the feed re-seeds it: a recorder book snapshot,
  applied even though the feed is seeded, or a venue snapshot on a level
  venue. The hold is released before the packet carrying it is
  applied, so that packet's own cycle prices against the new book and
  requotes. Logged as `live feed <instrument> re-seeded from
  publisher_session_id <session>'s book snapshot; valid again` (info).
- If no snapshot comes in time, the loop releases the feed on its own
  clock, as it does a gap's hold, logging `live feed <instrument> got no
  book snapshot from publisher_session_id <session> within <n>s of its
  session change; ...` as an error and `... valid again after <n>s without
  a book snapshot from its new publisher session` as info. The feed then
  prices on its old book plus the new session's updates (if a gap's hold
  still holds it, the error says so instead and the gap's release follows).
  How long it waits depends on the feed:
  - **A feed that gets a whole book every minute: 130 s**
    (`MINUTE_BOOK_RESEED_TIMEOUT_NS`): order-by-order venues, whose recorder
    publishes a snapshot as it starts and then at each minute boundary;
    Binance, Kraken, and Bybit, whose recorders publish a minute image; and
    Hyperliquid and HelloTrade, which send a whole book as every book
    message (`SourceExchange::instrument_gets_minute_books`). An order-keyed book is
    repaired by nothing else, so releasing sooner would quote a book known
    to be wrong for up to a minute. It waits through two minute boundaries,
    covering one lost snapshot, plus 10 s for a recorder's lag behind its
    source. Past that the recorder is not publishing snapshots at all.
  - **A feed that gets a whole book only on subscribe: 10 s**
    (`SESSION_RESEED_TIMEOUT_NS`, the same as a gap's hold): Coinbase, OKX,
    Lighter, and a venue without its own variant such as Databento. Its
    snapshot comes well inside that, so the timeout only runs out when it
    was lost, and without it a lost one would hold the feed for good, as
    would a Databento recorder restarting while its market is closed. What
    a lost snapshot leaves a level book is what a gap leaves it, and later
    level updates repair it the same way.
- When the timeout runs out the feed stops re-seeding: a snapshot that comes
  later is treated as any other on a seeded feed (its recorder's is
  dropped), never as a re-seed that would replace the book with no hold.
- A new session numbers from zero, so one whose first envelope here is past
  zero lost the ones before it, and is also a gap (logged as
  `publisher_sequence began a new session at <seen>`, with `and until a book
  snapshot from the new session re-seeds it` added). It is released only
  once both the gap's 10 s and the snapshot (or its timeout) have come.

How long a real session change holds a feed:

- **An on-chain recorder** (Kuru, KURU2, Perpl, Drake, Crystal) publishes a
  book snapshot of every market as it starts, so the hold lasts from its
  first envelope to that snapshot, usually the same moment. If that one is
  lost, the hold lasts to the next minute boundary's snapshot.
- **The proposed channel's resync** publishes its snapshots as the new
  session's first envelopes, so the hold is released at once. What it costs
  is the cancel and requote, about once every 2.4 days on mainnet, and the
  book being replaced was wrong anyway.
- **An off-chain recorder** re-seeds from the snapshot its venue sends when
  it resubscribes (Coinbase, OKX, Lighter, Kraken, Bybit), from the next
  whole book (Hyperliquid, HelloTrade, Databento send one as every book
  message), or from its first REST image (Binance): typically within a
  second or two of the restart. If that one is lost, Binance, Kraken, and
  Bybit re-seed from their next minute image; Coinbase, OKX, and Lighter
  send no other, so the 10 s timeout releases the feed.

A venue snapshot on a seeded order-by-order feed is dropped, with an error
logged once per feed: those venues' recorders publish their own snapshots,
typed by venue, so one that is not came from somewhere else. It does not
re-seed the feed either. Before a feed is seeded one is applied, since a
forger could as well mark its snapshot a recorder's.

What it does not do: stop a publisher with access to the stream from forging
a session and then a snapshot, or from forging updates within the real
session (a level venue's venue snapshot included). A forged session is
caught only as a hold with cancelled orders and an error line, and the
forged book stands until the real recorder's next envelope, itself a
session change. On an order-by-order feed that holds the feed until the real
recorder's own snapshot replaces the forged book, up to a minute later; on a
feed that gets a book only on subscribe, until its snapshot or 10 s, after
which the real updates overwrite the forged levels as they change.
Keeping forgers off the stream is the job of NATS authentication (see
[NATS Server](../operations/nats-server.md#authentication)).

## Where validity shows

- **Strategy status** (`strategy.<id>.status`): `feeds_valid`, and a `feeds`
  list with `valid`, `stale`, `crossed`, and `gapped` per instrument.
- **Viewer**: a held strategy is badged `crossed`, `stale`, `gapped`, or
  `unseeded`, naming the feeds holding it; an unseeded ladder is marked rather
  than shown as a thin book.
- **Strategy log** (the viewer's log pane and the strategy log file): going
  stale or crossed is an `ERROR` line, becoming fresh or uncrossed an `INFO`
  line, and a feed removing stale orders a `WARN` line. "Errors only" hides the
  `INFO` lines.
- **Live loop** (stdout, so journald): the status line names every invalid feed
  in `waiting_for_feeds`; the first full seeding, going stale or crossed, and
  recovering are logged.

## What does not make a feed invalid

Each of these leaves a feed valid though its book may be wrong or old. Each is
a known gap.

- **A recorder that stops publishing, until its limit runs out.** A
  [silent feed](#silent-feeds) is caught only after 30 s (90 s on chain),
  and quotes rest at their last prices until then.
- **A missed message the sequence does not show.**
  - A recorder that restarts drops whatever arrived while it was down without
    skipping a sequence (the new session numbers from zero). Venues that
    snapshot on subscribe repair themselves there, since the restart
    resubscribes; an order-by-order venue repairs at its new session's first
    recorder book snapshot, which an on-chain recorder publishes for every
    market as it starts. From the recorder stopping to the new session's
    first envelope the feed stays valid on the old book; from that envelope
    it is held until the repair (see
    [A new publisher session](#a-new-publisher-session)).
  - A drop between the venue and the recorder: no recorder checks the venue's
    own sequence.
- **A wrong book that is not crossed.** A recorder that misparses an event, a
  KURU2 recorder whose book differs from the chain's (logged once per window,
  not repaired), or a missed message gives data that is fresh and wrong. Past
  the 10 s hold a gap buys, only a wrong book that crosses is caught, and a
  level or order it crosses is then dropped rather than held against.
