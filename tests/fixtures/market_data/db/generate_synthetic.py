"""Write the synthetic Databento segments under this directory.

These segments stand in for recorded Databento data, which may not be
redistributed. Every price, size, and time in them comes from a seeded random
walk; only the archive layout, the record schema
(`crates/market_data/schemas/databento_market_event.avsc`), and the shape of
each dataset's feed follow the recorder:

- EQUS.MINI (`equsm`): one publisher (95), quote updates (`A`, a few `C`), and
  each trade archived as a `T` quote row followed by its trade row.
- XNAS.BASIC (`xnasb`): Nasdaq's own quotes (publisher 93) and trades
  (publisher 81), plus off-exchange prints from Nasdaq PSX, Nasdaq Texas, and
  the FINRA/Nasdaq TRFs (82, 83, 88, 89), some far from the book. Replay keeps
  only Nasdaq's own trades.
- Every trade's side is `Unknown`, as Databento sends them, so replay infers
  it from the book and the tick rule.

Run it from the repository root to rewrite the segments, then rerun the
Databento signal sampling tests and review their fixture diffs:

    python3 tests/fixtures/market_data/db/generate_synthetic.py
"""

from __future__ import annotations

import json
import random
from dataclasses import dataclass, field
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


@dataclass
class Book:
    bid: float
    ask: float
    bid_size: float
    ask_size: float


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
    quotes: int
    trades: dict[int, int]
    seed: int
    quote_publisher: int
    codec: str = "zstandard"
    windowed: bool = True
    far_prints: int = 0
    records: list[dict] = field(default_factory=list)


def ticks(value: float) -> float:
    return round(round(value / TICK) * TICK, 2)


def step(book: Book, rng: random.Random) -> tuple[str, str, float, float]:
    """Move the book one update: a size change or a price change on one
    side, never crossing. Returns the action, side, and event price and size."""
    side = rng.choice(["Buy", "Sell"])
    action = "C" if rng.random() < 0.05 else "A"
    if rng.random() < 0.6:
        size = float(rng.choice([1, 2, 5, 10, 25, 50, 100, 200, 300, 500]))
        if side == "Buy":
            book.bid_size = size
        else:
            book.ask_size = size
    else:
        move = rng.choice([-2, -1, 1, 2]) * TICK
        if side == "Buy":
            book.bid = ticks(min(book.bid + move, book.ask - TICK))
            book.bid_size = float(rng.choice([1, 10, 100, 200, 400]))
        else:
            book.ask = ticks(max(book.ask + move, book.bid + TICK))
            book.ask_size = float(rng.choice([1, 10, 100, 200, 400]))
        if book.ask - book.bid > 5 * TICK:
            if side == "Buy":
                book.ask = ticks(book.bid + 2 * TICK)
            else:
                book.bid = ticks(book.ask - 2 * TICK)
    if side == "Buy":
        return action, side, book.bid, book.bid_size
    return action, side, book.ask, book.ask_size


def quote_payload(book: Book, action: str, side: str, price: float, size: float) -> dict:
    return {
        "action": action,
        "side": side,
        "eventPrice": price,
        "eventSize": size,
        "bidPrice": book.bid,
        "bidSize": book.bid_size,
        "bidCount": 0,
        "askPrice": book.ask,
        "askSize": book.ask_size,
        "askCount": 0,
    }


def trade_price(segment: Segment, publisher: int, book: Book, rng: random.Random, far: bool) -> float:
    if far:
        return round(book.ask + rng.choice([0.4, 0.55, 0.7]) + rng.random() / 100, 4)
    if publisher in (95, segment.quote_publisher, 81):
        return rng.choice([book.bid, book.ask])
    # Off-exchange prints land at sub-penny prices inside the spread.
    return round(book.bid + (book.ask - book.bid) * rng.random(), 4)


def build(segment: Segment) -> list[dict]:
    rng = random.Random(segment.seed)
    book = Book(
        bid=ticks(segment.price - TICK),
        ask=ticks(segment.price + TICK),
        bid_size=100.0,
        ask_size=100.0,
    )
    kinds = ["quote"] * segment.quotes
    for publisher, count in segment.trades.items():
        kinds += [publisher] * count
    rng.shuffle(kinds)
    first = segment.start_ns + 5_000_000
    last = segment.end_ns - 1_000_000
    times = sorted(rng.sample(range(first, last, 997), len(kinds)))
    far_left = segment.far_prints
    records = []
    trade_sequence = 8_400_000
    for recv_ns, kind in zip(times, kinds):
        event_ns = recv_ns - rng.randint(20_000, 2_000_000)
        header = {
            "tsEventNs": event_ns,
            "tsRecvNs": recv_ns,
            "instrumentId": segment.instrument_id,
            "rawSymbol": segment.symbol,
        }
        quote_sequence = 0 if segment.namespace == "equsm" else None
        if kind == "quote":
            action, side, price, size = step(book, rng)
            if action == "C":
                size = max(1.0, size - 1)
            records.append(
                {
                    **header,
                    "eventType": "Bbo",
                    "sourceSequence": quote_sequence,
                    "publisherId": segment.quote_publisher,
                    "payload": quote_payload(book, action, side, price, size),
                }
            )
            continue
        publisher = kind
        far = publisher not in (81, 95) and far_left > 0 and rng.random() < 0.05
        far_left -= far
        price = trade_price(segment, publisher, book, rng, far)
        size = float(rng.choice([1, 2, 5, 10, 25, 40, 59, 100, 200, 400]))
        trade_sequence += rng.randint(1, 500)
        records.append(
            {
                **header,
                "eventType": "Bbo",
                "sourceSequence": quote_sequence,
                "publisherId": publisher,
                "payload": quote_payload(book, "T", "Unknown", price, size),
            }
        )
        records.append(
            {
                **header,
                "eventType": "Trade",
                "sourceSequence": 0 if segment.namespace == "equsm" else trade_sequence,
                "publisherId": publisher,
                "payload": {"side": "Unknown", "price": price, "size": size},
            }
        )
    for sequence, record in enumerate(records):
        record["sequenceNumber"] = sequence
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
        "exchange": "db",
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


SEGMENTS = [
    Segment(
        path="xnasb/events/ANT/2026/11/23/1795445100000000000_1795445105000000000.avro",
        instrument="DB.XNASB.ANT",
        dataset="XNAS.BASIC",
        namespace="xnasb",
        symbol="ANT",
        instrument_id=24592,
        start_ns=1795445100000000000,
        end_ns=1795445105000000000,
        price=42.17,
        quotes=436,
        trades={81: 50, 82: 380, 83: 4, 88: 8, 89: 6},
        seed=1,
        quote_publisher=93,
        far_prints=4,
    ),
    Segment(
        path="equsm/events/ANT/2026/11/23/1795445100000000000_1795445105000000000.avro",
        instrument="DB.EQUSM.ANT",
        dataset="EQUS.MINI",
        namespace="equsm",
        symbol="ANT",
        instrument_id=24592,
        start_ns=1795445100000000000,
        end_ns=1795445105000000000,
        price=42.17,
        quotes=800,
        trades={95: 31},
        seed=2,
        quote_publisher=95,
    ),
    Segment(
        path="equsm/events/SPY/2026/09/18/1789741800000000000_1789741859962540540.avro",
        instrument="DB.EQUSM.SPY",
        dataset="EQUS.MINI",
        namespace="equsm",
        symbol="SPY",
        instrument_id=15144,
        start_ns=1789741800000000000,
        end_ns=1789741859962540540,
        price=512.40,
        quotes=3300,
        trades={95: 46},
        seed=3,
        quote_publisher=95,
        codec="null",
        windowed=False,
    ),
]


def main() -> None:
    for segment in SEGMENTS:
        records = build(segment)
        path = ROOT / segment.path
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
