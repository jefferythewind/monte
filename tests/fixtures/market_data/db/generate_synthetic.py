"""Write the synthetic Databento segments under tests/fixtures/market_data/.

These segments stand in for recorded Databento data, which may not be
redistributed. Every price, size, and time in them is synthetic; only the
archive layout, the record schema
(`crates/market_data/schemas/databento_market_event.avsc`), and the shape of
each dataset's feed follow the recorder.

The market follows a liquid US equity:

- A latent fair price follows a random walk in time, at a stock's typical
  volatility. Segments of one symbol over the same window share it, so two
  venues quoting one stock stay within a tick or two of each other.
- Each venue's book holds a one-tick spread around the fair price. When the
  fair price is clearly through a tick, the book moves one side at a time: the side
  being run over is taken out by a trade or cancelled (the spread widens to
  two ticks), then the other side follows. Now and then a side backs off for
  a moment and refills.
- Between moves, updates add or cancel round lots (and some odd lots) at the
  best levels. The side the fair price leans toward thins out, so the book's
  imbalance leads its moves.
- On-venue trades take the side the fair price leans toward, never for more
  than is shown, and the book shows each fill right after its trade. Records
  arrive in bursts.

And each dataset's feed follows the recorder:

- EQUS.MINI (`equsm`): one publisher (95), quote updates, and each trade
  archived as a `T` quote row followed by its trade row.
- XNAS.BASIC (`xnas/dbcmbp1`): Nasdaq's own quotes (publisher 93) and trades
  (publisher 81), plus off-exchange prints from Nasdaq PSX, Nasdaq Texas, and
  the FINRA/Nasdaq TRFs (82, 83, 88, 89): inside the spread at sub-penny
  prices, often the midpoint, and a few late reports far from the book.
  Replay keeps only Nasdaq's own trades.
- Every trade's side is `Unknown`, as Databento sends them, so replay infers
  it from the book and the tick rule.

Run it from the repository root to rewrite the segments, then rerun the
Databento signal sampling tests and review their fixture diffs:

    python3 tests/fixtures/market_data/db/generate_synthetic.py
"""

from __future__ import annotations

import json
import math
import random
from dataclasses import dataclass
from pathlib import Path

import fastavro

ROOT = Path(__file__).resolve().parent
SCHEMA = fastavro.parse_schema(
    json.loads(
        (
            ROOT.parents[3] / "crates/market_data/schemas/databento_market_event.avsc"
        ).read_text()
    )
)
TICK = 0.01
WINDOW_NS = 900 * 1_000_000_000
# The fair price path is drawn on this grid, so segments of one symbol read
# the same path whatever their own event times.
FAIR_STEP_NS = 5_000_000
NASDAQ = 81
# How far past a tick, in ticks, the fair price goes before the book follows.
HYSTERESIS = 0.25
OFF_EXCHANGE_FAR_OFFSETS = (0.4, 0.55, 0.7)


@dataclass
class Segment:
    path: str
    instrument: str
    dataset: str
    namespace: str
    symbol: str
    instrument_id: int
    start_ns: int
    end_ns: int
    price: float
    # The fair price's volatility, in ticks per square-root second.
    volatility: float
    # Round lots in a fresh level, and in an add or cancel.
    lots: tuple[int, int]
    max_size: int
    quotes: int
    trades: dict[int, int]
    seed: int
    quote_publisher: int
    codec: str = "zstandard"
    windowed: bool = True
    far_prints: int = 0


class FairPrice:
    """A random walk, in ticks, on a fixed time grid from the window start."""

    def __init__(self, segment: Segment) -> None:
        rng = random.Random(f"{segment.symbol}:{segment.start_ns}")
        sigma = segment.volatility * math.sqrt(FAIR_STEP_NS / 1e9)
        steps = (segment.end_ns - segment.start_ns) // FAIR_STEP_NS + 2
        # Start inside a tick, not on its edge.
        path = [segment.price / TICK - 0.5 + rng.uniform(0.3, 0.7)]
        for _ in range(steps):
            path.append(path[-1] + rng.gauss(0.0, sigma))
        self.start_ns = segment.start_ns
        self.path = path

    def at(self, ts_ns: int) -> float:
        return self.path[max(0, (ts_ns - self.start_ns) // FAIR_STEP_NS)]


class Book:
    """One venue's best bid and ask, prices in whole ticks."""

    def __init__(self, segment: Segment, fair: float, rng: random.Random) -> None:
        self.segment = segment
        self.rng = rng
        self.bid = math.floor(fair)
        self.ask = self.bid + 1
        self.bid_size = self.fresh_size()
        self.ask_size = self.fresh_size()

    def fresh_size(self) -> int:
        low, high = self.segment.lots
        return 100 * self.rng.randint(low, high + 1)

    def change(self) -> int:
        low, high = self.segment.lots
        if self.rng.random() < 0.2:
            return self.rng.randint(1, 99)
        return 100 * self.rng.randint(1, max(1, (low + high) // 2))

    def lean(self, fair: float) -> float:
        """Where the fair price sits between bid and ask, from 0 to 1."""
        return min(1.0, max(0.0, (fair - self.bid) / (self.ask - self.bid)))

    def update(self, fair: float) -> tuple[str, str, float, int]:
        """Apply one quote update; returns its action, side, price, and size."""
        rng = self.rng
        # Quotes hold until the fair price is clearly through a tick, so a
        # price on a tick's edge does not flicker the book.
        if fair >= self.ask + HYSTERESIS or fair < self.bid - HYSTERESIS:
            bid_target = math.floor(fair)
        else:
            bid_target = min(max(math.floor(fair), self.bid), self.ask - 1)
        ask_target = bid_target + 1
        # Follow the fair price one side at a time: the side it ran over
        # goes first, then the other side joins it.
        if self.ask < ask_target:
            return self.move("Sell", self.ask + 1, "C")
        if self.bid > bid_target:
            return self.move("Buy", self.bid - 1, "C")
        if self.bid < bid_target and self.bid + 1 < self.ask:
            return self.move("Buy", self.bid + 1, "A")
        if self.ask > ask_target and self.ask - 1 > self.bid:
            return self.move("Sell", self.ask - 1, "A")
        lean = self.lean(fair)
        if self.ask - self.bid == 1 and rng.random() < 0.03:
            # A side backs off for a moment; the moves above refill it.
            if rng.random() < lean:
                return self.move("Sell", self.ask + 1, "C")
            return self.move("Buy", self.bid - 1, "C")
        side = "Buy" if rng.random() < 0.5 else "Sell"
        size = self.bid_size if side == "Buy" else self.ask_size
        # The side the fair price leans toward thins out.
        toward = lean if side == "Sell" else 1.0 - lean
        cancel = rng.random() < 0.3 + 0.4 * toward
        delta = self.change()
        if cancel and size - delta >= 1:
            size -= delta
            action = "C"
        elif size + delta <= self.segment.max_size:
            size += delta
            action = "A"
        else:
            size -= min(delta, size - 1)
            action = "C"
        if side == "Buy":
            self.bid_size = size
            return action, side, self.bid * TICK, delta
        self.ask_size = size
        return action, side, self.ask * TICK, delta

    def move(self, side: str, price: int, action: str) -> tuple[str, str, float, int]:
        size = self.fresh_size()
        if side == "Buy":
            self.bid, self.bid_size = price, size
        else:
            self.ask, self.ask_size = price, size
        return action, side, price * TICK, size

    def fill(self, side: str, size: int, fair: float) -> tuple[str, str, float, int]:
        """Show a trade of `size` against `side`'s best level."""
        shown = self.bid_size if side == "Buy" else self.ask_size
        if size < shown:
            if side == "Buy":
                self.bid_size -= size
                return "C", side, self.bid * TICK, size
            self.ask_size -= size
            return "C", side, self.ask * TICK, size
        # The level is gone: the next one shows a tick away.
        if side == "Buy":
            return self.move("Buy", self.bid - 1, "C")
        return self.move("Sell", self.ask + 1, "C")

    def payload(self, action: str, side: str, price: float, size: int) -> dict:
        return {
            "action": action,
            "side": side,
            "eventPrice": round(price, 2),
            "eventSize": float(size),
            "bidPrice": round(self.bid * TICK, 2),
            "bidSize": float(self.bid_size),
            "bidCount": 0,
            "askPrice": round(self.ask * TICK, 2),
            "askSize": float(self.ask_size),
            "askCount": 0,
        }


def bursty_times(segment: Segment, count: int, rng: random.Random) -> list[int]:
    """`count` increasing receive times: most in short bursts, the rest
    spread over the window."""
    first = segment.start_ns + 5_000_000
    last = segment.end_ns - 5_000_000
    centers = [rng.randint(first, last) for _ in range(max(1, count // 12))]
    times = []
    for _ in range(count):
        if rng.random() < 0.65:
            ts = rng.choice(centers) + int(rng.expovariate(1 / 2_000_000))
        else:
            ts = rng.randint(first, last)
        times.append(min(ts, last))
    times.sort()
    for index in range(1, count):
        # Leave room for a trade's fill row between two records.
        times[index] = max(times[index], times[index - 1] + 2_000)
    return times


def off_exchange_price(book: Book, rng: random.Random) -> float:
    bid, ask = book.bid * TICK, book.ask * TICK
    if rng.random() < 0.35:
        return round((bid + ask) / 2, 4)
    return round(bid + 0.0001 + (ask - bid - 0.0002) * rng.random(), 4)


def build(segment: Segment) -> list[dict]:
    rng = random.Random(segment.seed)
    fair = FairPrice(segment)
    book = Book(segment, fair.at(segment.start_ns), rng)
    kinds: list[str | int] = ["quote"] * segment.quotes
    for publisher, count in segment.trades.items():
        kinds += [publisher] * count
    rng.shuffle(kinds)
    times = bursty_times(segment, len(kinds), rng)
    far_left = segment.far_prints
    on_venue = {NASDAQ, segment.quote_publisher}
    sequence_rows = segment.namespace == "equsm"
    records = []
    trade_sequence = 8_400_000

    def record(recv_ns: int, publisher: int, event_type: str, payload: dict, sequence: int | None) -> None:
        records.append(
            {
                "tsEventNs": recv_ns - rng.randint(20_000, 400_000),
                "tsRecvNs": recv_ns,
                "instrumentId": segment.instrument_id,
                "rawSymbol": segment.symbol,
                "eventType": event_type,
                "sourceSequence": sequence,
                "publisherId": publisher,
                "payload": payload,
            }
        )

    quote_sequence = 0 if sequence_rows else None
    for recv_ns, kind in zip(times, kinds):
        value = fair.at(recv_ns)
        if kind == "quote":
            record(recv_ns, segment.quote_publisher, "Bbo", book.payload(*book.update(value)), quote_sequence)
            continue
        publisher = kind
        if publisher in on_venue:
            # Buyers lift the ask as the fair price nears it.
            buy = rng.random() < book.lean(value)
            taken = "Sell" if buy else "Buy"
            shown = book.ask_size if buy else book.bid_size
            ran_over = value >= book.ask if buy else value < book.bid
            if ran_over and rng.random() < 0.6:
                size = shown
            else:
                size = min(shown, book.change())
            price = (book.ask if buy else book.bid) * TICK
        else:
            far = far_left > 0 and rng.random() < 0.05
            far_left -= far
            if far:
                price = round(book.ask * TICK + rng.choice(OFF_EXCHANGE_FAR_OFFSETS) + rng.random() / 100, 4)
            else:
                price = off_exchange_price(book, rng)
            size = rng.choice([1, 2, 5, 10, 25, 40, 59, 100, 200, 400])
        trade_sequence += rng.randint(1, 500)
        record(recv_ns, publisher, "Bbo", book.payload("T", "Unknown", price, size), quote_sequence)
        record(
            recv_ns,
            publisher,
            "Trade",
            {"side": "Unknown", "price": round(price, 4), "size": float(size)},
            0 if sequence_rows else trade_sequence,
        )
        if publisher in on_venue:
            record(recv_ns + 1_000, segment.quote_publisher, "Bbo", book.payload(*book.fill(taken, size, value)), quote_sequence)
    for sequence, row in enumerate(records):
        row["sequenceNumber"] = sequence
    return records


def metadata(segment: Segment) -> dict[str, str]:
    definition = {
        "schema_version": 1,
        "instrument": segment.instrument,
        "raw_symbol": segment.symbol,
        "dataset": segment.dataset,
        "kind": "equity",
        "base": segment.symbol,
        "quote": "USD",
    }
    meta = {
        "exchange": segment.instrument.split(".", 1)[0].lower(),
        "market_symbol": f"{segment.namespace.upper()}.{segment.symbol}",
        "market_definition": json.dumps(definition, separators=(",", ":")),
    }
    if segment.windowed:
        window_start = segment.start_ns - segment.start_ns % WINDOW_NS
        meta |= {
            "raw_symbol": segment.symbol,
            "dataset_kind": "events",
            "schema_version": "v1",
            "window_start_ns": str(window_start),
            "window_end_ns": str(window_start + WINDOW_NS),
        }
    return meta


ANT = dict(
    symbol="ANT",
    instrument_id=24592,
    start_ns=1795445100000000000,
    end_ns=1795445105000000000,
    price=42.17,
    volatility=0.6,
    lots=(1, 4),
    max_size=2_500,
)

SEGMENTS = [
    Segment(
        path="xnas/dbcmbp1/events/ANT/2026/11/23/1795445100000000000_1795445105000000000.avro",
        instrument="XNAS.DBCMBP1.ANT",
        dataset="XNAS.BASIC",
        namespace="dbcmbp1",
        quotes=436,
        trades={NASDAQ: 50, 82: 380, 83: 4, 88: 8, 89: 6},
        seed=1,
        quote_publisher=93,
        far_prints=4,
        **ANT,
    ),
    Segment(
        path="db/equsm/events/ANT/2026/11/23/1795445100000000000_1795445105000000000.avro",
        instrument="DB.EQUSM.ANT",
        dataset="EQUS.MINI",
        namespace="equsm",
        quotes=800,
        trades={95: 31},
        seed=2,
        quote_publisher=95,
        **ANT,
    ),
    Segment(
        path="db/equsm/events/SPY/2026/09/18/1789741800000000000_1789741859962540540.avro",
        instrument="DB.EQUSM.SPY",
        dataset="EQUS.MINI",
        namespace="equsm",
        symbol="SPY",
        instrument_id=15144,
        start_ns=1789741800000000000,
        end_ns=1789741859962540540,
        price=512.40,
        volatility=1.5,
        lots=(2, 10),
        max_size=6_000,
        quotes=3300,
        trades={95: 46},
        seed=3,
        quote_publisher=95,
        codec="null",
        windowed=False,
    ),
]


def main() -> None:
    market_data_root = ROOT.parent
    for segment in SEGMENTS:
        records = build(segment)
        path = market_data_root / segment.path
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("wb") as output:
            fastavro.writer(
                output,
                SCHEMA,
                records,
                codec=segment.codec,
                metadata=metadata(segment),
                # Fixed, so rerunning rewrites the same bytes.
                sync_marker=b"synthetic-dbento",
            )
        print(f"{segment.path}: {len(records)} records")


if __name__ == "__main__":
    main()
