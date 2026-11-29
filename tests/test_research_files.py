from __future__ import annotations

from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from algo_trading.deployment.research_files import research_deploy_files


class ResearchDeployFilesTests(unittest.TestCase):
    def setUp(self) -> None:
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.host = self.touch("deploy/hosts/research/research-host.json")
        self.services = self.touch("deploy/hosts/prod/production-services.json")

    def touch(self, relative: str) -> Path:
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("{}", encoding="utf-8")
        return path

    def test_resolves_relative_paths_against_the_control_repo(self) -> None:
        env = {
            "ALGO_CONTROL_REPO": str(self.root),
            "ALGO_RESEARCH_TARGET_HOST_CONFIG": "deploy/hosts/research/research-host.json",
            "ALGO_RESEARCH_SERVICES_CONFIG": "deploy/hosts/prod/production-services.json",
        }
        self.assertEqual(research_deploy_files(env), (self.host, self.services))

    def test_takes_absolute_paths_without_the_control_repo(self) -> None:
        env = {
            "ALGO_RESEARCH_TARGET_HOST_CONFIG": str(self.host),
            "ALGO_RESEARCH_SERVICES_CONFIG": str(self.services),
        }
        self.assertEqual(research_deploy_files(env), (self.host, self.services))

    def test_a_relative_path_needs_the_control_repo(self) -> None:
        env = {
            "ALGO_RESEARCH_TARGET_HOST_CONFIG": "deploy/hosts/research/research-host.json",
            "ALGO_RESEARCH_SERVICES_CONFIG": str(self.services),
        }
        with self.assertRaisesRegex(ValueError, "ALGO_CONTROL_REPO is not set"):
            research_deploy_files(env)

    def test_needs_both_variables(self) -> None:
        for env in ({}, {"ALGO_RESEARCH_TARGET_HOST_CONFIG": str(self.host)}):
            with self.subTest(env=env), self.assertRaisesRegex(
                ValueError, "set ALGO_RESEARCH_TARGET_HOST_CONFIG and ALGO_RESEARCH_SERVICES_CONFIG"
            ):
                research_deploy_files(env)

    def test_refuses_a_variable_naming_a_missing_file(self) -> None:
        env = {
            "ALGO_CONTROL_REPO": str(self.root),
            "ALGO_RESEARCH_TARGET_HOST_CONFIG": "deploy/hosts/research/research-host.json",
            "ALGO_RESEARCH_SERVICES_CONFIG": "deploy/hosts/research/production-services.json",
        }
        with self.assertRaisesRegex(FileNotFoundError, "ALGO_RESEARCH_SERVICES_CONFIG names"):
            research_deploy_files(env)


if __name__ == "__main__":
    unittest.main()
