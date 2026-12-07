from __future__ import annotations

import os
from pathlib import Path
import shlex
import subprocess
import tempfile
import unittest

from monte.deployment import legacy_units
from monte.deployment.hosts import HostDeployConfig, build_host_deploy_plan
from monte.deployment.services import DeploymentConfig

REPO_ROOT = Path(__file__).resolve().parents[1]

# Answers `is-enabled -q` from $ENABLED and logs every other call.
FAKE_SYSTEMCTL = """#!/bin/sh
if [ "$1" = is-enabled ]; then
  case " $ENABLED " in *" $3 "*) exit 0 ;; esac
  exit 1
fi
echo "$*" >> "$LOG"
"""


class LegacyUnitsShellTests(unittest.TestCase):
    """Runs the generated commands against a scratch systemd directory and a
    fake `systemctl`."""

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.systemd = self.root / "systemd"
        self.systemd.mkdir()
        self.markers = self.root / "bundle"
        self.markers.mkdir()
        self.scripts = self.root / "opt/algo-mm/bin"
        self.scripts.mkdir(parents=True)
        self.needrestart = self.root / "algo-mm.conf"
        self.needrestart.write_text("old\n")
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        systemctl = bin_dir / "systemctl"
        systemctl.write_text(FAKE_SYSTEMCTL)
        systemctl.chmod(0o755)
        self.log = self.root / "log"
        self.env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "LOG": str(self.log)}

    def touch(self, *names: str) -> None:
        for name in names:
            path = self.systemd / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("")

    def run_commands(self, commands: list[str], enabled: str = "") -> list[str]:
        script = " && ".join(commands) if commands else "true"
        subprocess.run(["sh", "-c", script], env={**self.env, "ENABLED": enabled}, check=True)
        return self.log.read_text().splitlines() if self.log.exists() else []

    def deploy(self, units: list[str], started: list[str], enabled: str = "") -> list[str]:
        common = {"units": units, "started": started, "become": "", "marker_dir": shlex.quote(str(self.markers))}
        return self.run_commands(
            [
                *legacy_units.retire_commands(**common, systemd_dir=str(self.systemd)),
                *legacy_units.start_carried_over_commands(**common),
                *legacy_units.cleanup_commands(
                    become="",
                    systemd_dir=str(self.systemd),
                    scripts_dir=str(self.scripts),
                    needrestart=str(self.needrestart),
                ),
            ],
            enabled,
        )

    def test_old_units_stop_and_go_and_unstarted_replacements_keep_their_state(self) -> None:
        self.touch(
            "algo-mm-recorder-okx.service",
            "algo-mm-live-viewer.service",
            "algo-mm-spool-ingest.timer",
            "algo-mm-spool-ingest.service",
            "algo-mm-hourly-market-stats.timer",
            "other.service",
        )
        (self.scripts / "algo-mm-spool-ingest.sh").write_text("")
        calls = self.deploy(
            units=[
                "monte-recorder-okx.service",
                "monte-live-viewer.service",
                "monte-spool-ingest.timer",
                "monte-spool-ingest.service",
            ],
            started=["monte-recorder-okx.service", "monte-spool-ingest.timer"],
            enabled="algo-mm-live-viewer.service algo-mm-recorder-okx.service",
        )
        for old in (
            "algo-mm-recorder-okx.service",
            "algo-mm-live-viewer.service",
            "algo-mm-spool-ingest.timer",
            "algo-mm-spool-ingest.service",
            # A recording host's old stats job goes even with no replacement.
            "algo-mm-hourly-market-stats.timer",
        ):
            self.assertIn(f"disable --now {old}", calls)
            self.assertFalse((self.systemd / old).exists(), old)
        self.assertTrue((self.systemd / "other.service").exists())
        # The deploy starts the recorder itself; the LiveViewer it does not,
        # so it starts here because its old twin was enabled.
        self.assertIn("enable --now monte-live-viewer.service", calls)
        self.assertNotIn("enable --now monte-recorder-okx.service", calls)
        self.assertNotIn("enable --now monte-spool-ingest.service", calls)
        # The old scripts and their directory go; nothing else was in it.
        self.assertFalse(self.scripts.exists())
        # No old strategy unit is left, so its drop-in and exclusion go too.
        self.assertFalse(self.needrestart.exists())

    def test_a_disabled_old_unit_leaves_its_replacement_stopped(self) -> None:
        self.touch("algo-mm-live-viewer.service")
        calls = self.deploy(units=["monte-live-viewer.service"], started=[])
        self.assertIn("disable --now algo-mm-live-viewer.service", calls)
        self.assertNotIn("enable --now monte-live-viewer.service", calls)

    def test_old_strategy_units_keep_their_drop_in_slice_and_exclusion(self) -> None:
        self.touch(
            "algo-mm-strategy-okx-btcusdtp-00001.service",
            "algo-mm-strategy-.service.d/cpu-weight.conf",
            "algo-mm-isolated.slice",
        )
        (self.scripts / "operator-tool.sh").write_text("")
        calls = self.deploy(units=["monte-isolated.slice"], started=[])
        # The helper does not write strategy units, so it leaves them running.
        self.assertTrue((self.systemd / "algo-mm-strategy-okx-btcusdtp-00001.service").exists())
        self.assertTrue((self.systemd / "algo-mm-strategy-.service.d/cpu-weight.conf").exists())
        self.assertTrue((self.systemd / "algo-mm-isolated.slice").exists())
        self.assertTrue(self.needrestart.exists())
        self.assertFalse(any("strategy" in call for call in calls), calls)
        # An operator's file keeps the old scripts directory.
        self.assertTrue((self.scripts / "operator-tool.sh").exists())

        # Once the last old strategy unit is moved, the next deploy cleans up.
        (self.systemd / "algo-mm-strategy-okx-btcusdtp-00001.service").unlink()
        self.deploy(units=[], started=[])
        self.assertFalse((self.systemd / "algo-mm-strategy-.service.d").exists())
        self.assertFalse((self.systemd / "algo-mm-isolated.slice").exists())
        self.assertFalse(self.needrestart.exists())

    def test_a_host_set_up_after_the_rename_is_untouched(self) -> None:
        self.needrestart.unlink()
        self.scripts.rmdir()
        calls = self.deploy(
            units=["monte-recorder-okx.service", "monte-live-viewer.service"],
            started=["monte-recorder-okx.service"],
            enabled="",
        )
        self.assertEqual(calls, [])


class LegacyUnitsPlanTests(unittest.TestCase):
    def install(self, host: dict) -> str:
        services = DeploymentConfig.from_file(
            REPO_ROOT / "control-repo-example/deploy/hosts/fal0/production-services.json"
        )
        plan = build_host_deploy_plan(
            host_config=HostDeployConfig.from_dict({"host": "prod.example.com", **host}),
            services_config=services,
            services_config_path="services.json",
            check_commit=False,
        )
        actions = {action.description: action.argv for action in plan.actions}
        return actions["install systemd services"][-1]

    def test_old_units_stop_before_the_reload_that_starts_their_replacements(self) -> None:
        install = self.install({})
        retire = install.index("disable --now algo-mm-recorder-binance-perp.service")
        reload_ = install.index("systemctl daemon-reload")
        start = install.index("systemctl restart monte-recorder-binance-perp.service")
        self.assertLess(retire, reload_)
        self.assertLess(reload_, start)
        # Started by the deploy, so not carried over.
        self.assertNotIn("legacy-enabled-monte-recorder-binance-perp.service", install)
        # Installed but not started, so it follows its old twin.
        self.assertIn("legacy-enabled-monte-live-viewer.service", install)
        self.assertGreater(
            install.index("enable --now monte-live-viewer.service"), start
        )

    def test_recorders_left_off_carry_over_their_old_state(self) -> None:
        install = self.install({"enable_recorders": False})
        self.assertIn("legacy-enabled-monte-recorder-binance-perp.service", install)

    def test_stats_only_host_retires_its_old_job(self) -> None:
        services = DeploymentConfig.from_file(
            REPO_ROOT / "control-repo-example/deploy/hosts/fal0/production-services.json"
        )
        host = HostDeployConfig.from_dict(
            {"host": "research.example.com", "install_services": False, "market_stats_job": True}
        )
        plan = build_host_deploy_plan(
            host_config=host,
            services_config=services,
            services_config_path="services.json",
            check_commit=False,
        )
        actions = {action.description: action.argv for action in plan.actions}
        install = actions["install hourly market stats job"][-1]
        self.assertLess(
            install.index("disable --now algo-mm-hourly-market-stats.timer"),
            install.index("enable --now monte-hourly-market-stats.timer"),
        )
        self.assertIn("rm -f /opt/algo-mm/bin/algo-mm-hourly-market-stats.sh)", install)
        # A stats-only host replaces only the stats script.
        self.assertNotIn("algo-mm-spool-ingest.sh", install)


if __name__ == "__main__":
    unittest.main()
