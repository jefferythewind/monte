from __future__ import annotations

import argparse
import csv
import json
import shutil
import subprocess
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from algo_trading.market_data import rename_databento as rename
from algo_trading.market_data.avro_header import read_avro_metadata
from algo_trading.market_data.legacy_market import render_sidecar, sidecar_payload

SYNC = bytes(range(16))
BLOCKS = b"\x02\x08data-block\x00" + SYNC


def write_segment(path: Path, metadata: list[tuple[str, bytes]]) -> bytes:
    path.parent.mkdir(parents=True, exist_ok=True)
    content = rename.encode_header(metadata, SYNC) + BLOCKS
    path.write_bytes(content)
    return content


def old_definition(raw_symbol: str) -> bytes:
    return json.dumps(
        {
            "schema_version": 1,
            "instrument": f"DATABENTO.{rename.symbol_part(raw_symbol)}",
            "raw_symbol": raw_symbol,
            "dataset": "EQUS.MINI",
            "kind": "equity",
            "base": raw_symbol,
            "quote": "USD",
        },
        separators=(",", ":"),
    ).encode()


def old_archive(root: Path) -> None:
    """Two markets as the recorder left them: ANT with definitions, SPY
    recorded before them with a sidecar, and an empty open segment."""
    ant = root / "databento/events/ANT/2026/11/20"
    write_segment(
        ant / "100_200.avro",
        [
            ("avro.schema", b'"null"'),
            ("dataset_kind", b"events"),
            ("exchange", b"databento"),
            ("raw_symbol", b"ANT"),
            ("market_symbol", b"ANT"),
            ("market_definition", old_definition("ANT")),
            ("avro.codec", b"zstandard"),
        ],
    )
    (ant / "200.avro").write_bytes(b"")
    spy = root / "databento/events/SPY"
    write_segment(spy / "2026/09/18/300_400.avro", [("avro.schema", b'"null"'), ("avro.codec", b"null")])
    (spy / "legacy-market.json").write_text(
        render_sidecar(
            sidecar_payload(
                venue="databento",
                instrument="DATABENTO.SPY",
                market={"raw_symbol": "SPY", "symbol": "SPY"},
                venue_config={},
            )
        ),
        encoding="utf-8",
    )


class HeaderTests(unittest.TestCase):
    def test_a_header_round_trips(self) -> None:
        metadata = [("avro.schema", b'"null"'), ("key", b"x" * 300)]
        data = rename.encode_header(metadata, SYNC) + BLOCKS
        header = rename.parse_header(data, Path("x.avro"))
        self.assertEqual(header.metadata, metadata)
        self.assertEqual(header.sync, SYNC)
        self.assertEqual(data[header.data_offset :], BLOCKS)

    def test_names_follow_the_recorder(self) -> None:
        self.assertEqual(rename.new_definition("BRK.B", "EQUS.MINI")["instrument"], "DB.EQUSM.BRKB")
        self.assertEqual(
            rename.encode_definition(rename.new_definition("ANT", "EQUS.MINI")),
            b'{"schema_version":1,"instrument":"DB.EQUSM.ANT","raw_symbol":"ANT",'
            b'"dataset":"EQUS.MINI","kind":"equity","base":"ANT","quote":"USD"}',
        )


class RewriteTests(unittest.TestCase):
    def test_rewrite_changes_only_the_header(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            old_archive(root)
            plan = rename.plan_rewrite(root)
            self.assertEqual(
                [move.new_relative(root) for move in plan.moves],
                [
                    "db/equsm/events/ANT/2026/11/20/100_200.avro",
                    "db/equsm/events/SPY/2026/09/18/300_400.avro",
                ],
            )
            self.assertEqual([path.name for path in plan.empty_open], ["200.avro"])
            self.assertEqual(rename.apply_rewrite(plan), (2, 0))
            self.assertEqual(rename.apply_rewrite(plan), (0, 2))

            ant = read_avro_metadata(root / "db/equsm/events/ANT/2026/11/20/100_200.avro")
            self.assertEqual(ant["exchange"], b"db")
            self.assertEqual(ant["market_symbol"], b"EQUSM.ANT")
            self.assertEqual(ant["raw_symbol"], b"ANT")
            self.assertEqual(json.loads(ant["market_definition"])["instrument"], "DB.EQUSM.ANT")
            # A segment recorded before definitions gains one from its sidecar.
            spy = read_avro_metadata(root / "db/equsm/events/SPY/2026/09/18/300_400.avro")
            self.assertEqual(json.loads(spy["market_definition"])["instrument"], "DB.EQUSM.SPY")
            for move in plan.moves:
                self.assertTrue(move.target.read_bytes().endswith(BLOCKS))
            # The old tree is left alone.
            self.assertTrue((root / "databento/events/SPY/legacy-market.json").exists())

    def test_a_segment_still_open_is_refused(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            old_archive(root)
            (root / "databento/events/ANT/2026/11/20/200.avro").write_bytes(b"Obj\x01")
            with self.assertRaisesRegex(rename.RenameError, "still open"):
                rename.plan_rewrite(root)

    def test_a_target_that_differs_is_refused(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            old_archive(root)
            plan = rename.plan_rewrite(root)
            plan.moves[0].target.parent.mkdir(parents=True)
            plan.moves[0].target.write_bytes(b"something else")
            with self.assertRaisesRegex(rename.RenameError, "differs"):
                rename.apply_rewrite(plan)

    def test_a_segment_of_another_market_is_refused(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_segment(
                root / "databento/events/ANT/2026/11/20/100_200.avro",
                [("market_definition", b'{"instrument":"DB.EQUSM.ANT","raw_symbol":"ANT","dataset":"EQUS.MINI"}')],
            )
            plan = rename.plan_rewrite(root)
            with self.assertRaisesRegex(rename.RenameError, "not an old Databento segment"):
                rename.apply_rewrite(plan)


class RegisterAndCleanupTests(unittest.TestCase):
    def test_register_writes_new_rows_and_the_old_keys(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            old_archive(root)
            plan = rename.plan_rewrite(root)
            rename.apply_rewrite(plan)
            rows_csv, keys_csv = root / "rows.csv", root / "keys.csv"
            count = rename.write_register_csvs(
                market_data_root=root,
                plan=plan,
                data_prefix="market-data/v1",
                rows_csv=rows_csv,
                old_keys_csv=keys_csv,
            )
            self.assertEqual(count, 2)
            with rows_csv.open(encoding="utf-8") as handle:
                rows = list(csv.DictReader(handle))
            self.assertEqual(
                [(row["exchange"], row["instrument_id"], row["status"], row["object_key"]) for row in rows],
                [
                    ("DB", "DB.EQUSM.ANT", "upload_pending", "market-data/v1/db/equsm/events/ANT/2026/11/20/100_200.avro"),
                    ("DB", "DB.EQUSM.SPY", "upload_pending", "market-data/v1/db/equsm/events/SPY/2026/09/18/300_400.avro"),
                ],
            )
            with keys_csv.open(encoding="utf-8") as handle:
                self.assertEqual(
                    [row["object_key"] for row in csv.DictReader(handle)],
                    [
                        "market-data/v1/databento/events/ANT/2026/11/20/100_200.avro",
                        "market-data/v1/databento/events/SPY/2026/09/18/300_400.avro",
                    ],
                )
            script = rename.build_register_script(
                rows_csv=rows_csv,
                old_keys_csv=keys_csv,
                table_name="market_data_segments",
                data_prefix="market-data/v1",
            )
            self.assertEqual(script.count("BEGIN;"), 1)
            self.assertEqual(script.count("COMMIT;"), 1)
            self.assertIn("RAISE EXCEPTION", script)
            self.assertLess(script.index("RAISE EXCEPTION"), script.index("INSERT INTO"))
            self.assertLess(script.index("INSERT INTO"), script.index("DELETE FROM"))
            self.assertIn("LIKE 'market-data/v1/databento/%'", script)

    def test_a_local_cleanup_checks_the_rewrite_then_deletes_the_old_tree(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            old_archive(root)
            rename.apply_rewrite(rename.plan_rewrite(root))
            args = argparse.Namespace(
                market_data_root=str(root),
                apply=False,
                database_url=None,
                remote=None,
                table="market_data_segments",
                data_prefix="market-data/v1",
                catalog_prefix="catalog/v1",
                psql_bin="psql",
                rclone_bin="rclone",
            )
            rename.run_cleanup(args)
            self.assertTrue((root / "databento").exists())
            args.apply = True
            rename.run_cleanup(args)
            self.assertFalse((root / "databento").exists())
            self.assertTrue((root / "db/equsm/events/SPY/2026/09/18/300_400.avro").exists())

    def test_cleanup_refuses_an_unchecked_rewrite(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            old_archive(root)
            plan = rename.plan_rewrite(root)
            rename.apply_rewrite(plan)
            plan.moves[0].target.write_bytes(plan.moves[0].target.read_bytes() + b"x")
            args = argparse.Namespace(
                market_data_root=str(root), apply=True, database_url=None, remote=None
            )
            with self.assertRaisesRegex(rename.RenameError, "data blocks"):
                rename.run_cleanup(args)
            self.assertTrue((root / "databento").exists())

    def test_a_remote_cleanup_waits_for_uploads(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            old_archive(root)
            rename.apply_rewrite(rename.plan_rewrite(root))
            commands: list[list[str]] = []

            def psql(argv: list[str], *, env: dict[str, str]) -> subprocess.CompletedProcess[str]:
                script = Path(argv[-1]).read_text(encoding="utf-8")
                out = Path(script.split(" TO '", 1)[1].split("'", 1)[0])
                out.write_text("new_not_uploaded,old_rows\n3,0\n", encoding="utf-8")
                return subprocess.CompletedProcess(argv, 0, "", "")

            args = argparse.Namespace(
                market_data_root=str(root),
                apply=True,
                database_url="postgresql://localhost/db",
                remote="store:bucket",
                table="market_data_segments",
                data_prefix="market-data/v1",
                catalog_prefix="catalog/v1",
                psql_bin="psql",
                rclone_bin="rclone",
            )
            with self.assertRaisesRegex(rename.RenameError, "not uploaded yet"):
                rename.run_cleanup(args, runner=psql, command_runner=commands.append)
            self.assertEqual(commands, [])
            self.assertTrue((root / "databento").exists())


if __name__ == "__main__":
    unittest.main()
