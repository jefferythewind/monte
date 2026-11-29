from __future__ import annotations

import argparse
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest import mock

from algo_trading.market_data import colo_migration
from algo_trading.market_data.colo_migration import (
    MigrationError,
    build_add_column_script,
    build_rewrite_index_script,
    check_commands,
    copy_commands,
    plan_local_move,
    run_delete_old_objects,
    run_move_local,
)


def _completed(stdout: str = "") -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess([], 0, stdout, "")


class ColoMigrationSqlTests(unittest.TestCase):
    def test_add_column_defaults_old_rows_to_fal_and_leads_the_time_index(self) -> None:
        sql = build_add_column_script(table_name="market_data_segments")
        self.assertIn(
            "ADD COLUMN IF NOT EXISTS colo TEXT NOT NULL DEFAULT 'fal'", sql
        )
        self.assertIn(
            '"market_data_segments" (colo, exchange, instrument_id, stream, '
            "segment_start_ns, segment_end_ns)",
            sql,
        )

    def test_rewrite_moves_keys_and_local_paths_under_the_colo(self) -> None:
        sql = build_rewrite_index_script(
            table_name="market_data_segments", colo="fal", old_market_data_root="/data/market_data"
        )
        # The old prefix `market-data/v1/` is 15 characters, `/data/market_data/` 18.
        self.assertIn("SET object_key = 'fal/market-data/v1/' || substr(object_key, 16)", sql)
        self.assertIn("WHEN local_path LIKE '/data/market_data/%'", sql)
        self.assertIn("THEN '/data/market_data/fal/' || substr(local_path, 19)", sql)
        self.assertIn("colo = 'fal'", sql)
        self.assertIn("WHERE object_key LIKE 'market-data/v1/%'", sql)
        # Rows already under the colo's prefix would collide with the moved ones.
        self.assertIn("object_key LIKE 'fal/market-data/v1/%'", sql)
        self.assertIn("RAISE EXCEPTION", sql)
        self.assertTrue(sql.startswith("BEGIN;") and sql.rstrip().endswith("COMMIT;"))

    def test_rewrite_refuses_an_invalid_colo_name(self) -> None:
        with self.assertRaises(ValueError):
            build_rewrite_index_script(
                table_name="market_data_segments", colo="NYC", old_market_data_root="/data/market_data"
            )


class ColoMigrationObjectTests(unittest.TestCase):
    def test_copies_each_old_prefix_to_the_colos_and_checks_sizes(self) -> None:
        copies = copy_commands("hetzner:bucket", "fal", rclone_bin="rclone")
        self.assertEqual(
            [command[:4] for command in copies],
            [
                ["rclone", "copy", "hetzner:bucket/market-data/v1", "hetzner:bucket/fal/market-data/v1"],
                ["rclone", "copy", "hetzner:bucket/catalog/v1", "hetzner:bucket/fal/catalog/v1"],
            ],
        )
        checks = check_commands("hetzner:bucket", "fal", rclone_bin="rclone")
        self.assertTrue(all("--one-way" in command and "--size-only" in command for command in checks))

    def test_delete_refuses_while_the_index_names_old_keys(self) -> None:
        args = argparse.Namespace(
            database_url_env="DB", table="market_data_segments", psql_bin="psql",
            remote="hetzner:bucket", rclone_bin="rclone", colo="fal", apply=True,
        )
        commands: list[list[str]] = []
        with mock.patch.dict("os.environ", {"DB": "postgresql://u@h/db"}):
            with self.assertRaisesRegex(MigrationError, "3 index rows still name"):
                run_delete_old_objects(
                    args, runner=lambda argv, env: _completed("3,10\n"), command_runner=commands.append
                )
        self.assertEqual(commands, [])

    def test_delete_checks_every_copy_before_purging(self) -> None:
        args = argparse.Namespace(
            database_url_env="DB", table="market_data_segments", psql_bin="psql",
            remote="hetzner:bucket", rclone_bin="rclone", colo="fal", apply=True,
        )
        commands: list[list[str]] = []
        with mock.patch.dict("os.environ", {"DB": "postgresql://u@h/db"}):
            run_delete_old_objects(
                args, runner=lambda argv, env: _completed("0,10\n"), command_runner=commands.append
            )
        self.assertEqual([command[1] for command in commands], ["check", "check", "purge", "purge"])
        self.assertEqual(
            [command[2] for command in commands[2:]],
            ["hetzner:bucket/market-data/v1", "hetzner:bucket/catalog/v1"],
        )


class ColoMigrationLocalTests(unittest.TestCase):
    def test_moves_every_entry_into_the_colo_tree_and_reruns_cleanly(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "binance" / "spot").mkdir(parents=True)
            (root / "binance" / "spot" / "a.avro").write_text("x", encoding="utf-8")
            (root / ".writer.lock").write_text("", encoding="utf-8")
            args = argparse.Namespace(root=str(root), colo="fal", spool=[], apply=True)
            run_move_local(args)
            self.assertEqual(sorted(path.name for path in root.iterdir()), ["fal"])
            self.assertTrue((root / "fal" / "binance" / "spot" / "a.avro").exists())
            self.assertTrue((root / "fal" / ".writer.lock").exists())
            # Nothing left to move; colo trees are never moved into each other.
            self.assertEqual(plan_local_move(root, "fal"), [])

    def test_refuses_to_overwrite_an_entry_already_in_the_colo_tree(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "okx").mkdir()
            (root / "fal" / "okx").mkdir(parents=True)
            with self.assertRaisesRegex(MigrationError, "already exists"):
                plan_local_move(root, "fal")

    def test_refuses_while_a_spool_holds_events_naming_old_paths(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "market_data"
            (root / "okx").mkdir(parents=True)
            spool = Path(tmp) / "spool"
            spool.mkdir()
            (spool / "segment-1.json").write_text("{}", encoding="utf-8")
            args = argparse.Namespace(root=str(root), colo="fal", spool=[str(spool)], apply=True)
            with self.assertRaisesRegex(MigrationError, "1 spool events are pending"):
                run_move_local(args)
            self.assertTrue((root / "okx").exists())

    def test_cli_dry_run_moves_nothing(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "okx").mkdir()
            self.assertEqual(colo_migration.main(["move-local", "--root", tmp, "--colo", "tok"]), 0)
            self.assertTrue((root / "okx").exists())
            self.assertFalse((root / "tok").exists())


class EnvFileRootsCheckTests(unittest.TestCase):
    """The env file overrides a unit's own MARKET_DATA_ROOT, so an install
    refuses one left pointing outside the colo's tree."""

    def _check(self, content: str) -> subprocess.CompletedProcess[str]:
        from algo_trading.deployment.services import DeploymentConfig
        # Joined as the install joins it: `((` there once read as arithmetic.
        from algo_trading.deployment.hosts import _join_remote_commands
        from algo_trading.deployment.staging import env_file_roots_check

        with tempfile.TemporaryDirectory() as tmp:
            env_file = Path(tmp) / "algo-mm.env"
            env_file.write_text(content, encoding="utf-8")
            config = DeploymentConfig.from_dict(
                {"repo_path": "/srv/algo-mm", "colo": "fal", "env_file": str(env_file)}
            )
            return subprocess.run(
                ["bash", "-c", _join_remote_commands([env_file_roots_check(config, ""), "echo next"])], capture_output=True, text=True
            )

    def test_refuses_a_root_from_before_colos(self) -> None:
        result = self._check("MARKET_DATA_ROOT=/data/market_data\n")
        self.assertEqual(result.returncode, 1)
        # The install stops there: nothing after the check runs.
        self.assertNotIn("next", result.stdout)
        self.assertIn("another root than /data/market_data/fal", result.stderr)

    def test_accepts_the_colo_roots_or_none(self) -> None:
        self.assertEqual(
            self._check(
                "MARKET_DATA_ROOT=/data/market_data/fal\n"
                "ALGO_MM_CATALOG_ROOT=/data/algo-mm-catalog/fal\n"
            ).returncode,
            0,
        )
        unset = self._check("AVRO_CODEC=zstandard\n")
        self.assertEqual(unset.returncode, 0)
        self.assertEqual(unset.stdout, "next\n")


if __name__ == "__main__":
    unittest.main()
