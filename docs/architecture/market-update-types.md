# Market update types

The implemented types live in
[market_data.rs](../../crates/engine/src/market_data.rs).
This page describes the current payload model.

## Packet and update

`MarketDataPacket` contains ordered updates for an instrument and timestamp.
`MarketDataUpdate` contains a common header and a typed payload.
The header carries source provenance when the parser provides it.

The payload hierarchy is:

```text
MarketDataUpdatePayload
  Snapshot
    BookSnapshot
  Level
    BookUpdate
    MultiLevelBookUpdate
  Order
    Add: Kuru, Drake, or generic OrderBookUpdate (Crystal and KURU2 use generic)
    Change: Drake or generic OrderBookUpdate (Crystal and KURU2 use generic)
    Cancel: Kuru, Drake, or generic OrderBookUpdate (Crystal and KURU2 use generic)
  TradeOrder
    Kuru
    Kuru2
    Perpl
    Drake
    Crystal
  PublicTrade
    TradeUpdate
  AccountTrade
    TradeUpdate
  OrderLifecycle
    no variants yet
```

`OrderLifecycle` is an empty enum.
It does not expose every archived venue lifecycle event to the strategy engine.

## Shared book types

| Type | Meaning |
| --- | --- |
| `BookSnapshot` | Replace the book with the supplied levels and orders. |
| `BookUpdate` | Set the aggregate quantity at one side and price. |
| `MultiLevelBookUpdate` | Apply a batch of aggregate level changes. |
| `OrderBookUpdate` | Change one order and the affected aggregate level. |

`OrderBookUpdate` adds an order ID and remaining order quantity.
It can include the previous order location and queue sequence.
A plain `BookUpdate` does not contain order-level fields.

The engine applies all levels in a batch before the batch callback.
A multi-level source update produces one callback.
It does not produce one signal callback for each changed level.

## Trades

Normalized `TradeUpdate.side` means aggressor side.
A buy consumes resting asks.
A sell consumes resting bids.

Coinbase archives preserve the source maker side.
Its replay normalizer converts that side to aggressor side.
The live publisher uses the same convention.
HelloTrade and unknown-side Databento records require direction inference.
See [Live recording setup](../../crates/market_data/RECORDER_SETUP.md).

A `TradeOrderUpdate` carries both a book mutation and a trade.
Kuru, KURU2, Perpl, Drake, and Crystal use typed variants for these combined events.
Consumers can inspect the shared book or trade view without duplicating the event.

## Source fields

The header records the source exchange and event type.
It can also contain receive time, writer sequence, source sequence, and message ID.
Typed venue payloads preserve additional fields where implemented.
These can include raw prices, raw sizes, owner IDs, and chain attributes.

Do not infer a payload field from a proposed class hierarchy.
Use the Rust type and the venue Avro schema as the field references.
See [Storage and replay specification](../../crates/market_data/SPEC.md).

## Venue mapping

| Source | Engine behavior |
| --- | --- |
| Aggregate book snapshot | Replace the supplied book. |
| Aggregate level batch | Apply all changes, then dispatch one batch callback. |
| Hyperliquid BBO | Correct the top of the current aggregate book. |
| Kuru creation or cancellation | Apply a typed order update. |
| Kuru trade | Apply a combined order and trade update. |
| Perpl placement, change, cancellation, or expiry | Apply an order-level mutation with source metadata. |
| Perpl maker fill | Apply a combined order and trade update. |
| Drake order events | Apply typed order mutations and combined fills. |
| Crystal `OrdersUpdated` entry | Apply an order place, cancel, or decrease. |
| Crystal `Fill` | Apply a combined order and trade update. |
| KURU2 live or non-live book record | Apply an order place or removal. |
| KURU2 active trade record | Apply a combined order and trade update. |
| KURU2 passive trade record | Apply a public trade only. |
| KURU2 `PassiveBandUpdated` | Apply an order place, change, or removal on a synthetic passive order. |

Crystal decodes order-by-order events from `OrdersUpdated` and `Fill` logs
(each carries the maker order id) and seeds replay from per-order snapshots built
by walking the contract's FIFO order queues; the aggregate `Trade` log is dropped
in favor of per-`Fill` trades.
KURU2 decodes the packed `BookUpdatesPacked` and `TradesPacked` records and
`PassiveBandUpdated` logs. An active trade record carries the maker order's
remaining size, so it reduces that order; a zero remainder removes the whole
order, dust included. Its `TradeOrderUpdate::Kuru2` also carries the trade id,
maker and taker account ids, and the maker fee. Passive-band depth is shown as
one synthetic order per band and side, `passive-bid-<lowPrice>` and
`passive-ask-<lowPrice>`, recomputed from each band update, so a passive fill
only prints the trade. `minSizeAfterBlock` stale-size caps are not modelled.
Perpl lifecycle records can provide reconstruction context without becoming public trades.

## Removal of stale crossing orders

Every order-by-order venue applies this rule: Kuru, KURU2, Crystal, Perpl, and
Drake. The rule lives in
[stale_orders.rs](../../crates/market_data/src/stale_orders.rs); each venue's
recorder and replay call it.

Before a trade or order creation, the parser removes conflicting resting orders:

| Incoming event at price P | Remove |
| --- | --- |
| Trade | Bids above P and asks below P |
| New ask | Bids above P |
| New bid | Asks below P |

Comparisons are strict.
Orders at P remain unless the source event changes them.
The event's own order is never removed by it.
A trade is any maker fill, at its fill price.
A creation counts only when it leaves an order resting.
Kuru's flip-order creation counts; KURU2's passive fills count.
An order change (Perpl `OrderChanged`, Drake `LimitOrderModified`) does not count.
A cancellation does not trigger this rule.

The parser emits an order removal before the source event for each removed order.
The removal uses `ChangeOrderUpdate::BookUpdate` with `order_qty_after = 0`.
Its source event type is `Generic(LevelUpdate)`.
Live publication sends an `OrderBookDelta`.
These removals do not create trades or source cancellation events.

Only resting orders are removed.
KURU2's passive bands are rebuilt from every band update and stay.

A later fill of a removed order still prints its trade and leaves the book alone.
Kuru keeps its earlier handling, which puts the remainder back.
Perpl and Drake remember removed orders for this.
Perpl also keeps the side and order type, so a later change request can be read.
Drake also uses them to attribute a later cancel, which names no market.

The recorder applies the rule to the book it snapshots and checkpoints, so new
snapshots, the live stream, and replay all see the same uncrossed book.
Existing archives and statistics do not change automatically.
Replay applies the rule while it reads them, from the seed snapshot on.
The rule limits stale depth but does not recover missing source events.

Signal sampling coverage:

- `tests/test_kuru_stale_orders_signal_sampling.py` covers the Kuru regression.
  The change removed 149 crossed rows from a 420-row sample table.
  Its timestamps and 225 trade records stayed unchanged.
- `tests/test_perpl_crossed_book_signal_sampling.py` covers a Perpl stale ask.
  The change left 3 of 435 rows crossed, from 434.
  Timestamps and trade records stayed unchanged.
- The Crystal and KURU2 fixtures hold no crossed book, and did not change.
  There is no Drake replay fixture.

## Consumer callbacks

Use [Packet lifecycle](packet-lifecycle.md) for callback order.
Synthetic book callbacks from leading-trade correction have no source update.
Consumers must check `is_synthetic` before reading the optional source payload.
