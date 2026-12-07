from __future__ import annotations

from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from monte.deployment.research_files import research_deploy_files


class ResearchDeployFilesTests(unittest.TestCase):
    def setUp(self) -> None:
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.host = self.touch("deploy/hosts/fal1/research-host.json")
        self.services = self.touch("deploy/hosts/fal0/production-services.json")

    def touch(self, relative: str) -> Path:
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("{}", encoding="utf-8")
        return path

    def test_resolves_relative_paths_against_the_control_repo(self) -> None:
        env = {
            "MONTE_CONTROL_REPO": str(self.root),
            "MONTE_RESEARCH_TARGET_HOST_CONFIG": "deploy/hosts/fal1/research-host.json",
            "MONTE_RESEARCH_SERVICES_CONFIG": "deploy/hosts/fal0/production-services.json",
        }
        self.assertEqual(research_deploy_files(env), (self.host, self.services))

    def test_takes_absolute_paths_without_the_control_repo(self) -> None:
        env = {
            "MONTE_RESEARCH_TARGET_HOST_CONFIG": str(self.host),
            "MONTE_RESEARCH_SERVICES_CONFIG": str(self.services),
        }
        self.assertEqual(research_deploy_files(env), (self.host, self.services))

    def test_a_relative_path_needs_the_control_repo(self) -> None:
        env = {
            "MONTE_RESEARCH_TARGET_HOST_CONFIG": "deploy/hosts/fal1/research-host.json",
            "MONTE_RESEARCH_SERVICES_CONFIG": str(self.services),
        }
        with self.assertRaisesRegex(ValueError, "MONTE_CONTROL_REPO is not set"):
            research_deploy_files(env)

    def test_needs_both_variables(self) -> None:
        for env in ({}, {"MONTE_RESEARCH_TARGET_HOST_CONFIG": str(self.host)}):
            with self.subTest(env=env), self.assertRaisesRegex(
                ValueError, "set MONTE_RESEARCH_TARGET_HOST_CONFIG and MONTE_RESEARCH_SERVICES_CONFIG"
            ):
                research_deploy_files(env)

    def test_refuses_a_variable_naming_a_missing_file(self) -> None:
        env = {
            "MONTE_CONTROL_REPO": str(self.root),
            "MONTE_RESEARCH_TARGET_HOST_CONFIG": "deploy/hosts/fal1/research-host.json",
            "MONTE_RESEARCH_SERVICES_CONFIG": "deploy/hosts/fal1/production-services.json",
        }
        with self.assertRaisesRegex(FileNotFoundError, "MONTE_RESEARCH_SERVICES_CONFIG names"):
            research_deploy_files(env)


if __name__ == "__main__":
    unittest.main()
