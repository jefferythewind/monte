"""Sample a real Perpl MON book that a stale ask under the bids keeps crossed.

From 04:15 on 2026-06-29 the archived book holds a 500 MON ask at 0.018796
while bids are placed above it and buyers trade above it. A bid that moves to
0.0189 by an order change crosses it for three samples; a change is not
crossing evidence. The first bid placed above it, at 0.018904 at 04:15:04,
proves it gone and replay removes it. Set
``REGENERATE_SIGNAL_SAMPLING_FIXTURES=1`` to rewrite the CSV.
"""
import csv
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from algo_trading.signal_sampling import BookSampler, SignalSampling, SignalSamplingSpec, TradeSampler
from algo_trading.signals import BookField, TradeAttrImpulse

FIXTURES = Path(__file__).parent / "fixtures"
EXPECTED = FIXTURES / "perpl_monausdp_crossed_book_2026-06-29_041500_042500.csv"
INSTRUMENT = "PERPL.MONAUSDP"


def sample_crossed_book(output_path: Path) -> None:
    fields = [
        BookField(INSTRUMENT, "bid", "price", 0),
        BookField(INSTRUMENT, "bid", "quantity", 0),
        BookField(INSTRUMENT, "ask", "quantity", 0),
        BookField(INSTRUMENT, "ask", "price", 0),
        TradeAttrImpulse(INSTRUMENT, "signed_quantity"),
        TradeAttrImpulse(INSTRUMENT, "price"),
    ]
    spec = SignalSamplingSpec(
        signals=fields,
        output_signals=fields,
        samplers=[BookSampler(INSTRUMENT), TradeSampler(INSTRUMENT)],
        start_ts="2026-06-29T04:15:00 GMT",
        end_ts="2026-06-29T04:25:00 GMT",
        output_path=str(output_path),
        output_format="csv",
    )
    SignalSampling.run(spec, env={"MARKET_DATA_ROOT": FIXTURES / "market_data"})


class PerplCrossedBookSamplingTests(unittest.TestCase):
    def test_crossed_book_sampling(self) -> None:
        with TemporaryDirectory() as tmpdir:
            output = Path(tmpdir) / "samples.csv"
            sample_crossed_book(output)
            with output.open() as handle:
                self.assertGreaterEqual(len(list(csv.DictReader(handle))), 200)
            if os.environ.get("REGENERATE_SIGNAL_SAMPLING_FIXTURES") == "1":
                EXPECTED.write_text(output.read_text())
            self.assertEqual(output.read_text(), EXPECTED.read_text())

    def test_book_uncrosses_on_the_first_placement_through_the_stale_ask(self) -> None:
        with EXPECTED.open() as handle:
            rows = list(csv.DictReader(handle))
        crossed = [
            row["timestamp"] for row in rows
            if float(row["best_bid_price_0"]) >= float(row["best_ask_price_0"])
        ]
        self.assertEqual(crossed, [
            "1782706501000000000", "1782706502000000000", "1782706503000000000",
        ])
        self.assertEqual(rows[4]["timestamp"], "1782706504000000000")
        self.assertEqual(rows[4]["best_bid_price_0"], "0.018904")
        self.assertNotEqual(rows[4]["best_ask_price_0"], "0.018796")
        self.assertNotIn("0.018796", {row["best_ask_price_0"] for row in rows[4:]})


if __name__ == "__main__":
    unittest.main()
