from __future__ import annotations

import contextlib
import hashlib
import io
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from algo_trading.market_data.avro_header import read_avro_metadata
from algo_trading.market_data.catalog import (
    header_symbol,
    MarketConfigIndex,
    UnresolvedMarketError,
    build_catalog,
    classify_partition,
    main,
)


class MarketDataCatalogTests(unittest.TestCase):
    def test_build_catalog_writes_positional_manifests(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            market_data_root = root / "market_data"
            catalog_root = root / "catalog"
            config_paths = self._write_configs(root)
            address = "0x065c9d28e428a0db40191a54d33d5b7c71a9c394"
            incremental = self._write_avro(
                market_data_root
                / "kuru"
                / "incremental"
                / address
                / "2026"
                / "05"
                / "26"
                / "100_200.avro",
                b"incremental",
            )
            snapshot = self._write_avro(
                market_data_root
                / "kuru"
                / "snapshot"
                / address
                / "2026"
                / "05"
                / "26"
                / "50_90.avro",
                b"snapshot",
            )
            self._write_avro(
                market_data_root
                / "coinbase"
                / "events"
                / "MON-USD"
                / "2026"
                / "06"
                / "03"
                / "300.avro",
                b"active coinbase",
            )
            self._write_avro(
                market_data_root
                / "okx"
                / "swap"
                / "events"
                / "MON-USDT-SWAP"
                / "2026"
                / "06"
                / "04"
                / "400_450.avro",
                b"okx",
            )
            self._write_avro(
                market_data_root
                / "lighter"
                / "perp"
                / "events"
                / "MON"
                / "2026"
                / "06"
                / "23"
                / "500_550.avro",
                b"lighter",
            )
            self._write_avro(
                market_data_root
                / "drake"
                / "order_events"
                / "4"
                / "2026"
                / "07"
                / "15"
                / "600_650.avro",
                b"drake",
            )

            summary = build_catalog(
                market_data_root=market_data_root,
                catalog_root=catalog_root,
                config_paths=config_paths,
                include_default_configs=False,
            )

            self.assertEqual(summary.scanned_files, 6)
            self.assertEqual(summary.cataloged_segments, 6)
            self.assertEqual(summary.skipped_files, 0)
            kuru_manifest_path = catalog_root / "KURU" / "MONUSDC" / "default" / "2026-05-26" / "manifest.json"
            self.assertTrue(kuru_manifest_path.exists())
            self.assertFalse(any("exchange=" in str(path) for path in catalog_root.rglob("*")))
            kuru_manifest = json.loads(kuru_manifest_path.read_text(encoding="utf-8"))
            self.assertEqual(kuru_manifest["instrument_id"], "KURU.MONUSDC")
            self.assertEqual(kuru_manifest["segment_count"], 2)
            self.assertEqual(kuru_manifest["closed_segment_count"], 2)
            self.assertEqual(kuru_manifest["active_segment_count"], 0)
            self.assertEqual(
                [segment["source_stream"] for segment in kuru_manifest["segments"]],
                ["snapshot", "incremental"],
            )
            self.assertEqual(kuru_manifest["segments"][0]["path"], snapshot.relative_to(market_data_root).as_posix())
            self.assertEqual(kuru_manifest["segments"][1]["path"], incremental.relative_to(market_data_root).as_posix())
            self.assertEqual(
                kuru_manifest["segments"][1]["sha256"],
                hashlib.sha256(b"incremental").hexdigest(),
            )

            coinbase_manifest = json.loads(
                (
                    catalog_root
                    / "COINBASE"
                    / "MONUSD"
                    / "default"
                    / "2026-06-03"
                    / "manifest.json"
                ).read_text(encoding="utf-8")
            )
            self.assertFalse(coinbase_manifest["segments"][0]["closed"])
            self.assertIsNone(coinbase_manifest["segments"][0]["end_ns"])

            self.assertTrue(
                (
                    catalog_root
                    / "OKX"
                    / "MONUSDTP"
                    / "default"
                    / "2026-06-04"
                    / "manifest.json"
                ).exists()
            )
            self.assertTrue(
                (
                    catalog_root
                    / "LIGHTER"
                    / "MONUSDCP"
                    / "default"
                    / "2026-06-23"
                    / "manifest.json"
                ).exists()
            )
            drake_manifest = json.loads(
                (
                    catalog_root
                    / "DRAKE"
                    / "MONAUSDP"
                    / "default"
                    / "2026-07-15"
                    / "manifest.json"
                ).read_text(encoding="utf-8")
            )
            self.assertEqual(drake_manifest["instrument_id"], "DRAKE.MONAUSDP")
            self.assertEqual(drake_manifest["segments"][0]["source_stream"], "order_events")

    def test_closed_only_skips_active_files(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            market_data_root = root / "market_data"
            catalog_root = root / "catalog"
            self._write_avro(
                market_data_root
                / "coinbase"
                / "events"
                / "MON-USD"
                / "2026"
                / "06"
                / "03"
                / "100.avro",
                b"active",
            )
            self._write_avro(
                market_data_root
                / "coinbase"
                / "events"
                / "MON-USD"
                / "2026"
                / "06"
                / "03"
                / "200_300.avro",
                b"closed",
            )

            summary = build_catalog(
                market_data_root=market_data_root,
                catalog_root=catalog_root,
                include_default_configs=True,
                closed_only=True,
            )

            self.assertEqual(summary.scanned_files, 2)
            self.assertEqual(summary.cataloged_segments, 1)
            manifest = json.loads(
                (
                    catalog_root
                    / "COINBASE"
                    / "MONUSD"
                    / "default"
                    / "2026-06-03"
                    / "manifest.json"
                ).read_text(encoding="utf-8")
            )
            self.assertEqual(manifest["segments"][0]["start_ns"], 200)

    def test_cli_build_outputs_summary(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            market_data_root = root / "market_data"
            catalog_root = root / "catalog"
            self._write_avro(
                market_data_root
                / "hyperliquid"
                / "events"
                / "MON"
                / "2026"
                / "06"
                / "02"
                / "100_200.avro",
                b"hl",
            )
            hyper_config = root / "hyperliquid-market-data.json"
            hyper_config.write_text(
                json.dumps({"markets": [{"coin": "MON", "symbol": "MONUSDCP"}]}),
                encoding="utf-8",
            )

            stdout = io.StringIO()
            with contextlib.redirect_stdout(stdout):
                rc = main(
                    [
                        "build",
                        "--market-data-root",
                        str(market_data_root),
                        "--catalog-root",
                        str(catalog_root),
                        "--market-data-config",
                        str(hyper_config),
                        "--no-default-configs",
                    ]
                )

            self.assertEqual(rc, 0)
            payload = json.loads(stdout.getvalue())
            self.assertEqual(payload["cataloged_segments"], 1)
            self.assertTrue(
                (
                    catalog_root
                    / "HYPERLIQUID"
                    / "MONUSDCP"
                    / "default"
                    / "2026-06-02"
                    / "manifest.json"
                ).exists()
            )

    def test_hyperliquid_markets_resolve_from_the_segment_header(self) -> None:
        # A host records a coin no checked-in config lists; the recorder wrote
        # its name into every segment's header.
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            market_data_root = root / "market_data"
            catalog_root = root / "catalog"
            self._write_avro(
                market_data_root / "hyperliquid" / "events" / "xyz:TSLA" / "2026" / "06" / "02"
                / "100_200.avro",
                _avro_header({"coin": b"xyz:TSLA", "market_symbol": b"XYZ.TSLAUSDCP"}),
            )

            stdout = io.StringIO()
            with contextlib.redirect_stdout(stdout):
                rc = main(
                    [
                        "build",
                        "--market-data-root",
                        str(market_data_root),
                        "--catalog-root",
                        str(catalog_root),
                        "--no-default-configs",
                    ]
                )

            self.assertEqual(rc, 0)
            self.assertTrue(
                (
                    catalog_root / "HYPERLIQUID" / "XYZ.TSLAUSDCP" / "default" / "2026-06-02"
                    / "manifest.json"
                ).exists()
            )

    def test_okx_markets_resolve_from_the_segment_header(self) -> None:
        # A host records an instrument the checked-in OKX config does not list;
        # the recorder wrote its definition into every segment's header.
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            market_data_root = root / "market_data"
            segment = self._write_avro(
                market_data_root / "okx" / "swap" / "events" / "DOGE-USDT-SWAP" / "2026" / "06"
                / "02" / "100_200.avro",
                _avro_header(
                    {
                        "inst_id": b"DOGE-USDT-SWAP",
                        "market_definition": json.dumps(
                            {"instrument": "OKX.DOGEUSDTP", "inst_id": "DOGE-USDT-SWAP"}
                        ).encode(),
                    }
                ),
            )
            index = MarketConfigIndex.from_paths([])
            prefix = ("okx", "swap", "events", "DOGE-USDT-SWAP")
            key, _ = classify_partition(prefix, index, segment_path=segment)
            self.assertEqual((key.exchange, key.instrument), ("OKX", "DOGEUSDTP"))
            # Without the header, it is unresolved.
            with self.assertRaises(UnresolvedMarketError):
                classify_partition(prefix, index)
    def test_resolving_venues_name_unlisted_markets_from_the_segment_header(self) -> None:
        # Coinbase, Kraken, Lighter, Databento, and HelloTrade recorders name
        # each market themselves and write its definition into every segment.
        cases = [
            (("coinbase", "events", "AAVE-USD"), "COINBASE.AAVEUSD"),
            (("kraken", "events", "DOGE-USD"), "KRAKEN.DOGEUSD"),
            (("lighter", "spot", "events", "WEETHUSDC"), "LIGHTER.WEETHUSDC"),
            (("databento", "events", "AAPL"), "DATABENTO.AAPL"),
            (("hellotrade", "events", "DOGE"), "HELLOTRADE.DOGEUSDCP"),
        ]
        with TemporaryDirectory() as tmp:
            for prefix, instrument in cases:
                with self.subTest(instrument=instrument):
                    path = self._write_avro(
                        Path(tmp).joinpath(*prefix, "2026", "06", "02", "100_200.avro"),
                        _avro_header(
                            {"market_definition": json.dumps({"instrument": instrument}).encode()}
                        ),
                    )
                    key, stream = classify_partition(prefix, MarketConfigIndex(), segment_path=path)
                    self.assertEqual(f"{key.exchange}.{key.instrument}", instrument)
                    self.assertEqual(stream, "events")
                    with self.assertRaises(UnresolvedMarketError):
                        classify_partition(prefix, MarketConfigIndex())
    def test_onchain_markets_resolve_from_the_segment_header(self) -> None:
        # Each on-chain recorder names a market by its address or ID on disk
        # and writes the definition it resolved into every segment's header.
        partitions = [
            ("kuru2", "incremental", "0x1111111111111111111111111111111111111111", "KURU2", "FOOUSDC"),
            ("crystal", "snapshot", "0x2222222222222222222222222222222222222222", "CRYSTAL", "FOOUSDC"),
            ("perpl", "order_events", "120", "PERPL", "ARBAUSDP"),
            ("drake", "orderbook_snapshots", "9", "DRAKE", "FOOAUSDP"),
        ]
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            market_data_root = root / "market_data"
            catalog_root = root / "catalog"
            for venue, stream, native_id, exchange, symbol in partitions:
                definition = json.dumps({"instrument": f"{exchange}.{symbol}"}).encode()
                self._write_avro(
                    market_data_root / venue / stream / native_id / "2026" / "06" / "02"
                    / "100_200.avro",
                    _avro_header({"market_definition": definition}),
                )

            with contextlib.redirect_stdout(io.StringIO()):
                rc = main(
                    [
                        "build",
                        "--market-data-root",
                        str(market_data_root),
                        "--catalog-root",
                        str(catalog_root),
                        "--no-default-configs",
                    ]
                )

            self.assertEqual(rc, 0)
            for _, _, _, exchange, symbol in partitions:
                self.assertTrue(
                    (catalog_root / exchange / symbol / "default" / "2026-06-02" / "manifest.json").exists(),
                    f"{exchange}.{symbol}",
                )

    def test_header_symbol_prefers_the_market_definition(self) -> None:
        with TemporaryDirectory() as tmp:
            path = self._write_avro(
                Path(tmp) / "segment.avro",
                _avro_header(
                    {
                        "market_definition": json.dumps(
                            {"instrument": "HYPERLIQUID.XYZ.TSLAUSDCP"}
                        ).encode(),
                        "market_symbol": b"STALE",
                    }
                ),
            )
            self.assertEqual(header_symbol(path), "XYZ.TSLAUSDCP")
            self.assertIsNone(header_symbol(Path(tmp) / "missing.avro"))

    def test_the_header_reader_reads_a_recorded_segment(self) -> None:
        metadata = read_avro_metadata(
            Path("tests/fixtures/market_data/hyperliquid/events/BTC/2026/10/26")
            / "1792981807686950167_1792981880000000000.avro"
        )
        self.assertEqual(metadata["coin"], b"BTC")
        self.assertEqual(metadata["market_symbol"], b"BTCUSDCP")
        self.assertEqual(metadata["window_end_ns"], b"1792982700000000000")

    def test_kuru2_partitions_resolve_through_their_own_config(self) -> None:
        # "kuru2-market-data.json" also contains "kuru"; its markets must not
        # land in the KURU index, nor KURU's in KURU2's.
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            paths = self._write_configs(root)
            kuru2 = root / "kuru2-market-data.json"
            kuru2.write_text(
                json.dumps(
                    {
                        "markets": [
                            {
                                "symbol": "MONUSDC",
                                "address": "0xc9dE998e272d59a19CEA3783C8dd44f87A86405D",
                            }
                        ]
                    }
                ),
                encoding="utf-8",
            )
            index = MarketConfigIndex.from_paths([*paths, kuru2])
            key, stream = classify_partition(
                ("kuru2", "snapshot", "0xc9de998e272d59a19cea3783c8dd44f87a86405d"), index
            )
            self.assertEqual((key.exchange, key.instrument, stream), ("KURU2", "MONUSDC", "snapshot"))
            key, _ = classify_partition(
                ("kuru", "incremental", "0x065c9d28e428a0db40191a54d33d5b7c71a9c394"), index
            )
            self.assertEqual((key.exchange, key.instrument), ("KURU", "MONUSDC"))
            with self.assertRaises(UnresolvedMarketError):
                classify_partition(
                    ("kuru2", "incremental", "0x065c9d28e428a0db40191a54d33d5b7c71a9c394"), index
                )

    def test_kraken_partitions_resolve_by_pair_directory(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            kraken = root / "kraken-market-data.json"
            kraken.write_text(
                json.dumps(
                    {
                        "markets": [
                            {
                                "pair": "USDC/USD",
                                "symbol": "USDCUSD",
                                "price_precision": 4,
                                "qty_precision": 8,
                            }
                        ]
                    }
                ),
                encoding="utf-8",
            )
            index = MarketConfigIndex.from_paths([*self._write_configs(root), kraken])
            key, stream = classify_partition(("kraken", "events", "USDC-USD"), index)
            self.assertEqual((key.exchange, key.instrument, stream), ("KRAKEN", "USDCUSD", "events"))
            with self.assertRaises(UnresolvedMarketError):
                classify_partition(("kraken", "events", "USDT-USD"), index)

    def test_checked_in_kraken_config_resolves_every_pair(self) -> None:
        config = Path("crates/market_data/config/kraken-market-data.json")
        index = MarketConfigIndex.from_paths([config])
        # Kraken's websocket v2 spells Bitcoin BTC, so the archive does too.
        for market_dir, symbol in (
            ("USDC-USD", "USDCUSD"),
            ("BTC-USD", "BTCUSD"),
            ("ETH-USD", "ETHUSD"),
        ):
            with self.subTest(market_dir=market_dir):
                key, _ = classify_partition(("kraken", "events", market_dir), index)
                self.assertEqual((key.exchange, key.instrument), ("KRAKEN", symbol))
        with self.assertRaises(UnresolvedMarketError):
            classify_partition(("kraken", "events", "XBT-USD"), index)

    @staticmethod
    def _write_avro(path: Path, body: bytes) -> Path:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(body)
        return path

    @staticmethod
    def _write_configs(root: Path) -> list[Path]:
        configs = {
            "kuru-market-data.json": {
                "markets": [
                    {
                        "symbol": "MON/USDC",
                        "address": "0x065c9d28e428a0db40191a54d33d5b7c71a9c394",
                    }
                ]
            },
            "coinbase-market-data.json": {
                "markets": [{"product_id": "MON-USD", "symbol": "MONUSD"}]
            },
            "okx-market-data.json": {
                "markets": [{"category": "swap", "inst_id": "MON-USDT-SWAP"}]
            },
            "lighter-market-data.json": {
                "markets": [
                    {"market_type": "perp", "symbol": "MON", "market_index": 91}
                ]
            },
            "drake-market-data.json": {"markets": [{"id": 4, "symbol": "MONAUSDP"}]},
        }
        paths = []
        for name, payload in configs.items():
            path = root / name
            path.write_text(json.dumps(payload), encoding="utf-8")
            paths.append(path)
        return paths

def _zigzag(value: int) -> bytes:
    value = (value << 1) ^ (value >> 63)
    out = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            return bytes(out)


def _avro_header(metadata: dict[str, bytes]) -> bytes:
    """An Avro object container header carrying `metadata`, with no blocks."""
    body = bytearray(b"Obj\x01")
    body += _zigzag(len(metadata))
    for key, value in metadata.items():
        body += _zigzag(len(key)) + key.encode("utf-8") + _zigzag(len(value)) + value
    body += _zigzag(0)
    return bytes(body) + bytes(16)


if __name__ == "__main__":
    unittest.main()
