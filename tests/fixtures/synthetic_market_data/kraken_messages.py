"""Kraken's raw websocket captures under `tests/fixtures/kraken/`, read as
the rows the generator rewrites and written back as Kraken sends them.

Each capture line is one server message of the v2 `book` or `trade`
channel. A book message becomes a `Snapshot` or `L2Update` row, a trade
message one `Trade` row a trade, so the generator's book model rewrites
them like any archived segment. Writing them back:

- prints prices and quantities at the pair's decimals, trailing zeros kept,
  as Kraken does;
- leaves out the removal of a level that only fell below the subscribed
  depth, which Kraken never sends (the recorder drops such levels itself);
- recomputes every message's CRC32 checksum of the top ten levels a side,
  so the recorder verifies the synthetic session as it did the real one.
"""

from __future__ import annotations

import json
import re
import zlib
from datetime import UTC, datetime
from decimal import Decimal
from pathlib import Path

KRAKEN = Path(__file__).resolve().parent.parent / "kraken"
# The capture files, and the decimals of each pair's prices and quantities
# (Kraken's `pair_decimals` and `lot_decimals`).
CAPTURES = ("messages.jsonl", "messages_btc_eth.jsonl")
PRECISION = {"USDC/USD": (4, 8), "BTC/USD": (1, 8), "ETH/USD": (2, 8)}
# The depth every capture subscribed to.
DEPTH = 1000
CHECKSUM_LEVELS = 10


def instrument_of(symbol: str) -> str:
    return "KRAKEN." + symbol.replace("/", "")


def parse_time(text: str) -> int:
    whole, _, fraction = text.rstrip("Z").partition(".")
    seconds = datetime.strptime(whole, "%Y-%m-%dT%H:%M:%S").replace(tzinfo=UTC).timestamp()
    return int(seconds) * 1_000_000_000 + int((fraction + "000000000")[:9])


def read(name: str) -> list[dict]:
    return [json.loads(line) for line in (KRAKEN / name).read_text().splitlines() if line]


def symbols(messages: list[dict]) -> list[str]:
    return sorted({data["symbol"] for message in messages for data in message["data"]})


def rows(messages: list[dict], symbol: str) -> list[dict]:
    """The rows of one pair, in capture order. A book message's time is its
    own; a trade message's is its first trade's."""
    out = []
    for line, message in enumerate(messages):
        for data in message["data"]:
            if data["symbol"] != symbol:
                continue
            ts = parse_time(data["timestamp"])
            base = {"line": line, "timestampNs": ts, "receivedTimestampNs": None}
            if message["channel"] == "trade":
                body = {"side": data["side"].capitalize(), "price": data["price"], "size": data["qty"]}
                out.append({**base, "eventType": "Trade", "payload": body})
            elif message["type"] == "snapshot":
                body = {
                    "bids": [{"price": l["price"], "size": l["qty"]} for l in data["bids"]],
                    "asks": [{"price": l["price"], "size": l["qty"]} for l in data["asks"]],
                }
                out.append({**base, "eventType": "Snapshot", "payload": body})
            else:
                changes = [{"side": "Buy", "price": l["price"], "size": l["qty"]} for l in data["bids"]]
                changes += [{"side": "Sell", "price": l["price"], "size": l["qty"]} for l in data["asks"]]
                out.append({**base, "eventType": "L2Update", "payload": {"changes": changes}})
    return out


def midpoints(pair_rows: list[dict]) -> list[tuple[int, float]]:
    """The pair's midpoint at the end of each second its book was known."""
    bids: dict[float, float] = {}
    asks: dict[float, float] = {}
    series: dict[int, float] = {}
    for row in pair_rows:
        body = row["payload"]
        if row["eventType"] == "Snapshot":
            bids = {l["price"]: l["size"] for l in body["bids"]}
            asks = {l["price"]: l["size"] for l in body["asks"]}
        elif row["eventType"] == "L2Update":
            for change in body["changes"]:
                side = bids if change["side"] == "Buy" else asks
                if change["size"]:
                    side[change["price"]] = change["size"]
                else:
                    side.pop(change["price"], None)
        if bids and asks:
            second = (row["timestampNs"] // 1_000_000_000 + 1) * 1_000_000_000
            series[second] = (max(bids) + min(asks)) / 2
    return sorted(series.items())


class Writer:
    """Writes one pair's rewritten rows back into its capture's messages,
    keeping the book the recorder would, to checksum each message."""

    def __init__(self, symbol: str, tick: str, step: str) -> None:
        self.symbol = symbol
        self.price_decimals, self.qty_decimals = PRECISION[symbol]
        self.tick = Decimal(tick)
        self.step = Decimal(step)
        self.bids: dict[int, str] = {}
        self.asks: dict[int, str] = {}

    def text(self, value: float, decimals: int, quantum: Decimal) -> str:
        exact = (Decimal(repr(value)) / quantum).to_integral_value() * quantum
        return f"{exact:.{decimals}f}"

    def level(self, price: float, size: float) -> tuple[str, str]:
        return (
            self.text(price, self.price_decimals, self.tick),
            self.text(size, self.qty_decimals, self.step),
        )

    @staticmethod
    def digits(text: str) -> str:
        return text.replace(".", "").lstrip("0")

    def apply(self, side: str, price: str, qty: str) -> None:
        levels = self.bids if side == "Buy" else self.asks
        key = int(price.replace(".", ""))
        if Decimal(qty) == 0:
            levels.pop(key, None)
        else:
            levels[key] = self.digits(price) + self.digits(qty)

    def truncate(self) -> None:
        for levels, worst in ((self.bids, min), (self.asks, max)):
            while len(levels) > DEPTH:
                levels.pop(worst(levels))

    def checksum(self) -> int:
        asks = [self.asks[p] for p in sorted(self.asks)[:CHECKSUM_LEVELS]]
        bids = [self.bids[p] for p in sorted(self.bids, reverse=True)[:CHECKSUM_LEVELS]]
        return zlib.crc32("".join(asks + bids).encode())

    def write(self, messages: list[dict], rewritten: list[dict]) -> None:
        for index, row in enumerate(rewritten):
            message = messages[row["line"]]
            body = row["payload"]
            if row["eventType"] == "Trade":
                data = [d for d in message["data"] if d.get("symbol") == self.symbol and "side" in d]
                trade = data[sum(1 for r in rewritten[:index] if r["line"] == row["line"])]
                price, qty = self.level(body["price"], body["size"])
                trade.update(side=body["side"].lower(), price=Raw(price), qty=Raw(qty))
                continue
            data = message["data"][0]
            if row["eventType"] == "Snapshot":
                self.bids.clear()
                self.asks.clear()
                sides = {"Buy": body["bids"], "Sell": body["asks"]}
                out = {"Buy": [], "Sell": []}
                for side, levels in sides.items():
                    for level in levels:
                        price, qty = self.level(level["price"], level["size"])
                        out[side].append({"price": Raw(price), "qty": Raw(qty)})
                        self.apply(side, price, qty)
            else:
                out = {"Buy": [], "Sell": []}
                changes = body["changes"]
                displaced = {tuple(d) for d in body.get("displaced", [])}
                kept = [c for c in changes if (c["side"], c["price"]) not in displaced]
                for change in kept or changes:
                    price, qty = self.level(change["price"], change["size"])
                    out[change["side"]].append({"price": Raw(price), "qty": Raw(qty)})
                    self.apply(change["side"], price, qty)
            self.truncate()
            data["bids"], data["asks"] = out["Buy"], out["Sell"]
            data["checksum"] = self.checksum()


class Raw(str):
    """A number to print as its text, trailing zeros kept."""


def dump(messages: list[dict]) -> str:
    lines = []
    for message in messages:
        marked = json.dumps(message, separators=(",", ":"), default=str, cls=_Marker)
        lines.append(re.sub(r'"@@([0-9.]+)@@"', r"\1", marked))
    return "\n".join(lines) + "\n"


class _Marker(json.JSONEncoder):
    def encode(self, o):  # type: ignore[override]
        return super().encode(_mark(o))


def _mark(value):
    if isinstance(value, Raw):
        return f"@@{value}@@"
    if isinstance(value, dict):
        return {k: _mark(v) for k, v in value.items()}
    if isinstance(value, list):
        return [_mark(v) for v in value]
    return value
