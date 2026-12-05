"""A synthetic level book that follows a fair price.

Prices are whole ticks and sizes whole size steps. The book keeps the
spread, depth, and level sizes a recording showed (see `calibrate.py`), and
moves the way a level book does: when the fair price is clearly through the
touch, the side it ran over goes and the other side follows; between moves,
levels are added, resized, and cancelled where the recording changed them;
and trades take shown size, best level first.
"""

from __future__ import annotations

import math
import random
from bisect import bisect_left, bisect_right, insort
from decimal import Decimal
from statistics import NormalDist

from calibrate import EDGES, bucket

# How far past the touch, in ticks, the fair price goes before the book
# follows it, so a price on a tick's edge does not flicker the book.
HYSTERESIS = 0.25
MAX_LEVELS_PER_SIDE = 40_000
# How long a spread lasts before the book takes another from the
# recording's, and how promptly a touch a trade took is refilled.
SPREAD_SECONDS = 3.0
REFILL = 0.9
# How much of a level's old log size a resize keeps; the rest is drawn
# toward the bucket's recorded sizes.
RESIZE_MEMORY = 0.8
# The buckets behind the touch kept at their recorded density.
REPLENISH_BUCKETS = 8


NORMAL = NormalDist()


def from_rank(quantiles: list[float], u: float) -> float:
    """The value at rank `u` (0 to 1) of a distribution kept as evenly
    spaced quantiles."""
    position = u * (len(quantiles) - 1)
    lo = min(int(position), len(quantiles) - 2)
    return quantiles[lo] + (quantiles[lo + 1] - quantiles[lo]) * (position - lo)


def rank(quantiles: list[float], value: float) -> float:
    """The rank of `value`, kept off 0 and 1 so it has a normal score."""
    n = len(quantiles) - 1
    if value <= quantiles[0]:
        u = 0.0
    elif value >= quantiles[-1]:
        u = 1.0
    else:
        i = bisect_right(quantiles, value) - 1
        width = quantiles[i + 1] - quantiles[i]
        u = (i + ((value - quantiles[i]) / width if width else 0.5)) / n
    return min(1 - 1e-3, max(1e-3, u))


def bucket_top(index: int) -> int:
    return EDGES[index + 1] if index + 1 < len(EDGES) else EDGES[index] * 2


class Book:
    def __init__(self, params: dict, rng: random.Random) -> None:
        self.rng = rng
        self.tick = Decimal(params["tick"])
        self.step = Decimal(params["size_step"])
        self.levels = {level["bucket"]: level for level in params["levels"]}
        spread = params["spread"] or [[1, 1]]
        self.spread_values = [s for s, _ in spread]
        self.spread_weights = [w for _, w in spread]
        buckets = params["change_buckets"] or [[0, 1.0, 1.0]]
        self.change_buckets = [b[0] for b in buckets]
        self.change_weights = [b[1] for b in buckets]
        # Levels leave the touch by trades and price moves (`take`, `track`);
        # churn there only resizes.
        self.resize_fraction = {b[0]: 1.0 if b[0] == 0 else b[2] for b in buckets}
        self.bids: dict[int, int] = {}
        self.asks: dict[int, int] = {}
        self.bid_prices: list[int] = []
        self.ask_prices: list[int] = []
        self.dirty: set[tuple[str, int]] = set()
        self.target_spread = 1
        # How far past the touch, in ticks, the fair price goes before the
        # book follows (see `Run`).
        self.hysteresis = HYSTERESIS

    # Level bookkeeping.

    def side(self, side: str) -> tuple[dict[int, int], list[int]]:
        return (self.bids, self.bid_prices) if side == "Buy" else (self.asks, self.ask_prices)

    def put(self, side: str, price: int, steps: int) -> None:
        levels, prices = self.side(side)
        if price not in levels:
            insort(prices, price)
        levels[price] = max(1, steps)
        self.dirty.add((side, price))

    def remove(self, side: str, price: int) -> None:
        levels, prices = self.side(side)
        if price in levels:
            del levels[price]
            del prices[bisect_left(prices, price)]
            self.dirty.add((side, price))

    @property
    def best_bid(self) -> int:
        return self.bid_prices[-1]

    @property
    def best_ask(self) -> int:
        return self.ask_prices[0]

    def in_bucket(self, side: str, index: int) -> list[int]:
        lo, hi = EDGES[index], bucket_top(index)
        if side == "Buy":
            best, prices = self.best_bid, self.bid_prices
            return prices[bisect_right(prices, best - hi): bisect_right(prices, best - lo)]
        best, prices = self.best_ask, self.ask_prices
        return prices[bisect_left(prices, best + lo): bisect_left(prices, best + hi)]

    def level_params(self, index: int) -> dict:
        if index in self.levels:
            return self.levels[index]
        nearest = min(self.levels, key=lambda b: abs(b - index))
        return self.levels[nearest]

    def steps_of(self, log_size: float) -> int:
        return max(1, round(Decimal(math.exp(log_size)) / self.step))

    def fresh_size(self, index: int) -> int:
        quantiles = self.level_params(index)["log_size_quantiles"]
        return self.steps_of(from_rank(quantiles, self.rng.random()))

    def resized(self, index: int, steps: int, toward: float) -> int:
        """A new size for a level: near its old one, but drawn back toward
        the bucket's recorded sizes, so repeated resizes do not wander off.
        A level the fair price leans toward shrinks."""
        quantiles = self.level_params(index)["log_size_quantiles"]
        score = NORMAL.inv_cdf(rank(quantiles, math.log(max(1, steps) * float(self.step))))
        # The lean is a pull, not a step: it holds a leaned-toward level about
        # half a standard deviation small however often it is resized.
        score = RESIZE_MEMORY * score - (1 - RESIZE_MEMORY) * 0.5 * toward
        score += self.rng.gauss(0.0, math.sqrt(1 - RESIZE_MEMORY**2))
        return self.steps_of(from_rank(quantiles, NORMAL.cdf(score)))

    def sample_spread(self) -> int:
        return self.rng.choices(self.spread_values, self.spread_weights)[0]

    # Building and moving.

    def seed(self, fair: float) -> None:
        self.target_spread = self.sample_spread()
        bid = round(fair - self.target_spread / 2)
        ask = bid + self.target_spread
        self.put("Buy", bid, self.fresh_size(0))
        self.put("Sell", ask, self.fresh_size(0))
        for index, level in sorted(self.levels.items()):
            if index == 0:
                continue
            lo, hi = EDGES[index], bucket_top(index)
            for side, best in (("Buy", bid), ("Sell", ask)):
                top = hi if side == "Sell" else min(hi, best)
                if top <= lo:
                    continue
                count = len(self.side(side)[0])
                want = level["occupancy"] * (top - lo)
                n = int(want) + (self.rng.random() < want - int(want))
                n = min(n, top - lo, MAX_LEVELS_PER_SIDE - count)
                for offset in self.rng.sample(range(lo, top), n) if n > 0 else []:
                    price = best - offset if side == "Buy" else best + offset
                    if price > 0:
                        self.put(side, price, self.fresh_size(index))
        self.dirty.clear()

    def track(self, fair: float, elapsed: float, move: bool = True) -> None:
        """Follow the fair price: once it is clearly through the touch, the
        side it ran over goes and the other side joins it; a spread wider
        than usual refills. `elapsed` is the seconds since the last call;
        without `move`, a trade due soon is left to move the price."""
        rng = self.rng
        if rng.random() < 1 - math.exp(-elapsed / SPREAD_SECONDS):
            self.target_spread = self.sample_spread()
        spread = self.target_spread
        bid, ask = self.best_bid, self.best_ask
        mid = (bid + ask) / 2
        bid_target = round(fair - spread / 2)
        ask_target = bid_target + spread
        if move and abs(fair - mid) > max(0.5, spread / 4) + self.hysteresis:
            if fair > mid:
                had_target = ask_target in self.asks
                if not had_target:
                    self.put("Sell", ask_target, self.fresh_size(0))
                for price in self.ask_prices[: bisect_left(self.ask_prices, ask_target)]:
                    self.remove("Sell", price)
                if had_target:
                    self.join_touch("Sell")
                if self.best_bid < bid_target < self.best_ask:
                    self.fill_between("Buy", self.best_bid, bid_target)
                self.replenish("Sell")
            else:
                had_target = bid_target in self.bids
                if not had_target and bid_target > 0:
                    self.put("Buy", bid_target, self.fresh_size(0))
                for price in self.bid_prices[bisect_right(self.bid_prices, bid_target):]:
                    if len(self.bid_prices) > 1:
                        self.remove("Buy", price)
                if had_target or bid_target <= 0:
                    self.join_touch("Buy")
                if self.best_bid < ask_target < self.best_ask:
                    self.fill_between("Sell", self.best_ask, ask_target)
                self.replenish("Buy")
            return
        if ask - bid > spread and rng.random() < REFILL:
            # Refill the side further from where the fair price wants it.
            if ask - ask_target >= bid_target - bid:
                price = max(ask_target, bid + 1)
                if price < ask:
                    self.put("Sell", price, self.fresh_size(0))
            else:
                price = min(bid_target, ask - 1)
                if price > bid:
                    self.put("Buy", price, self.fresh_size(0))

    def replenish(self, side: str) -> None:
        """Keep the levels just behind the touch as dense as the recording
        showed, so a trade that takes the touch leaves the next level close."""
        for index in range(1, REPLENISH_BUCKETS):
            if index not in self.levels:
                continue
            lo, hi = EDGES[index], bucket_top(index)
            target = round(self.levels[index]["occupancy"] * (hi - lo))
            present = len(self.in_bucket(side, index))
            levels, _ = self.side(side)
            for _ in range(max(0, target - present) * 3):
                if present >= target:
                    break
                offset = self.rng.randrange(lo, hi)
                price = self.best_bid - offset if side == "Buy" else self.best_ask + offset
                if price > 0 and price not in levels:
                    self.put(side, price, self.fresh_size(index))
                    present += 1

    def fill_between(self, side: str, old: int, new: int) -> None:
        """Improve `side` from `old` to `new`, with the levels between as
        sparse as the book usually is that close to the touch."""
        self.put(side, new, self.fresh_size(0))
        lo, hi = sorted((old, new))
        for price in range(lo + 1, min(hi, lo + 200)):
            index = bucket(abs(new - price))
            occupancy = self.level_params(index)["occupancy"]
            if self.rng.random() < occupancy:
                self.put(side, price, self.fresh_size(index))

    def churn(self, count: int, fair: float) -> None:
        """Add, resize, and cancel levels where the recording changed them."""
        rng = self.rng
        for _ in range(count):
            index = rng.choices(self.change_buckets, self.change_weights)[0]
            mid = (self.best_bid + self.best_ask) / 2
            # The side the fair price leans toward thins out near the touch.
            lean = max(-1.0, min(1.0, (fair - mid) / max(1.0, self.best_ask - self.best_bid)))
            side = "Buy" if rng.random() < 0.5 else "Sell"
            levels, _ = self.side(side)
            present = self.in_bucket(side, index)
            if present and rng.random() < self.resize_fraction.get(index, 0.5):
                price = rng.choice(present)
                toward = (lean if side == "Sell" else -lean) if index <= 1 else 0.0
                self.put(side, price, self.resized(index, levels[price], toward))
                continue
            lo, hi = EDGES[index], bucket_top(index)
            target = self.level_params(index)["occupancy"] * (hi - lo)
            if present and (len(present) >= target or index == 0):
                price = rng.choice(present)
                if len(levels) > 1:
                    self.remove(side, price)
                continue
            for _ in range(5):
                offset = rng.randrange(max(1, lo), hi) if hi > max(1, lo) else max(1, lo)
                if side == "Buy":
                    price = self.best_bid - offset
                    if price > 0 and price not in levels:
                        self.put(side, price, self.fresh_size(index))
                        break
                else:
                    price = self.best_ask + offset
                    if price not in levels:
                        self.put(side, price, self.fresh_size(index))
                        break

    def take(self, aggressor: str, steps: int, sweep: bool) -> tuple[int, int]:
        """A fill of up to `steps` against the best level of the side
        `aggressor` trades against; returns its price and size."""
        side = "Sell" if aggressor == "Buy" else "Buy"
        levels, prices = self.side(side)
        price = prices[0] if side == "Sell" else prices[-1]
        shown = levels[price]
        size = min(shown, steps)
        if size >= shown or sweep:
            # A sweep leaves the level: what the trade did not take is
            # cancelled, as makers pull a price the market is running over.
            if len(prices) == 1:
                # Never empty a side: the next level shows a tick away.
                self.put(side, price + (1 if side == "Sell" else -1), self.fresh_size(0))
            self.remove(side, price)
            self.join_touch(side)
            self.replenish(side)
        else:
            self.put(side, price, shown - size)
        return price, size

    def join_touch(self, side: str) -> None:
        """A level that has just become the touch draws size toward what the
        touch usually shows."""
        levels, prices = self.side(side)
        best = prices[0] if side == "Sell" else prices[-1]
        self.put(side, best, self.resized(0, levels[best], 0.0))

    # Showing the book.

    def keep_depth(self, wanted: int) -> None:
        """Hold at least `wanted` levels a side, adding any short past the
        deepest at the spacing of the deepest hundred. A book that rests at
        a subscribed depth has more levels below it, which enter the view as
        those inside it leave. The additions are below the view, so they
        are not changes."""
        for side in ("Buy", "Sell"):
            levels, prices = self.side(side)
            while len(levels) < wanted:
                deep = prices[:100] if side == "Buy" else prices[-100:]
                spacing = max(1.0, (deep[-1] - deep[0]) / max(1, len(deep) - 1))
                gap = max(1, round(self.rng.expovariate(1 / spacing)))
                price = prices[0] - gap if side == "Buy" else prices[-1] + gap
                if price <= 0:
                    break
                self.put(side, price, self.fresh_size(max(self.levels)))
                self.dirty.discard((side, price))

    def view(self, depth: int | None) -> tuple[list[tuple[int, int]], list[tuple[int, int]]]:
        bids = self.bid_prices[::-1] if depth is None else self.bid_prices[: -depth - 1: -1]
        asks = self.ask_prices if depth is None else self.ask_prices[:depth]
        return [(p, self.bids[p]) for p in bids], [(p, self.asks[p]) for p in asks]

    def price(self, ticks: int) -> float:
        return float(self.tick * ticks)

    def size(self, steps: int) -> float:
        return float(self.step * steps)
