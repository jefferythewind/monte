from __future__ import annotations

import subprocess
from pathlib import Path
import unittest
from unittest import mock

from monte._cargo import (
    CARGO_PROFILE_ENV,
    STRATEGY_SIMULATION_BINARY_ENV,
    cargo_profile,
    cargo_profile_args,
    cargo_profile_dir,
)
from monte.signal_sampling import sampling
from monte.strategy.simulation import run_strategy_simulation_binary


class CargoProfileTests(unittest.TestCase):
    def test_unset_or_blank_selects_dev(self) -> None:
        for env in ({}, {CARGO_PROFILE_ENV: ""}, {CARGO_PROFILE_ENV: "  "}):
            self.assertEqual(cargo_profile(env), "dev")
            self.assertEqual(cargo_profile_args(env), [])
            self.assertEqual(cargo_profile_dir(env), "debug")

    def test_release_selects_release(self) -> None:
        env = {CARGO_PROFILE_ENV: "release"}
        self.assertEqual(cargo_profile_args(env), ["--profile", "release"])
        self.assertEqual(cargo_profile_dir(env), "release")

    def test_reads_the_process_environment_by_default(self) -> None:
        with mock.patch.dict("os.environ", {CARGO_PROFILE_ENV: "release"}):
            self.assertEqual(cargo_profile(), "release")


class SignalSamplingProfileTests(unittest.TestCase):
    def test_build_uses_the_selected_profile(self) -> None:
        env = {CARGO_PROFILE_ENV: "release", "CARGO_TARGET_DIR": "/tmp/target"}
        completed = subprocess.CompletedProcess([], 0, stdout="", stderr="")
        with (
            mock.patch.object(sampling.subprocess, "run", return_value=completed) as run,
            mock.patch.object(Path, "is_file", return_value=True),
        ):
            binary = sampling._build_default_sampling_binary(env)
        command = run.call_args.args[0]
        self.assertEqual(command[command.index("--profile") + 1], "release")
        self.assertEqual(binary["path"], Path("/tmp/target/release/signal_sampling"))

    def test_default_command_uses_the_selected_profile(self) -> None:
        command = sampling._default_sampling_command({CARGO_PROFILE_ENV: "release"})
        self.assertEqual(command[:5], ["cargo", "run", "-q", "--profile", "release"])
        self.assertNotIn("--profile", sampling._default_sampling_command({}))


class StrategySimulationProfileTests(unittest.TestCase):
    def test_run_uses_the_selected_profile(self) -> None:
        completed = subprocess.CompletedProcess([], 0, stdout="", stderr="")
        with (
            mock.patch("subprocess.run", return_value=completed) as run,
            mock.patch.dict("os.environ", {STRATEGY_SIMULATION_BINARY_ENV: ""}),
        ):
            run_strategy_simulation_binary(
                Path("simulation.json"), Path("."), env={CARGO_PROFILE_ENV: "release"}
            )
            release = run.call_args.args[0]
            with mock.patch.dict("os.environ", {CARGO_PROFILE_ENV: ""}):
                run_strategy_simulation_binary(Path("simulation.json"), Path("."))
            dev = run.call_args.args[0]
        self.assertEqual(release[:5], ["cargo", "run", "-q", "--profile", "release"])
        self.assertNotIn("--profile", dev)


if __name__ == "__main__":
    unittest.main()
