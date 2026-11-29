from __future__ import annotations

from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest

from algo_trading.deployment.control_repo import (
    check_deploy_configs,
    colos_file,
    control_repo,
    control_repo_state,
    in_control_repo,
)


def _git(repo: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@example.com", *args],
        check=True, capture_output=True, text=True,
    ).stdout


class ControlRepoTests(unittest.TestCase):
    def setUp(self) -> None:
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.env = {"ALGO_CONTROL_REPO": str(self.root)}
        self.host = self.root / "deploy/hosts/prod/production-host.json"
        self.services = self.root / "deploy/hosts/prod/production-services.json"
        self.host.parent.mkdir(parents=True)
        self.host.write_text("{}", encoding="utf-8")
        self.services.write_text("{}", encoding="utf-8")

    def commit(self) -> str:
        _git(self.root, "init", "-q")
        _git(self.root, "add", ".")
        _git(self.root, "commit", "-qm", "configs")
        return _git(self.root, "rev-parse", "HEAD").strip()

    def test_names_the_repo_and_its_colos_file(self) -> None:
        self.assertEqual(control_repo(self.env), self.root)
        self.assertEqual(colos_file(self.env), self.root / "deploy" / "colos.csv")
        self.assertEqual(in_control_repo("deploy/x.json", self.env), self.root / "deploy/x.json")
        self.assertEqual(in_control_repo("/abs/x.json", {}), Path("/abs/x.json"))

    def test_needs_the_variable_set_to_a_directory(self) -> None:
        with self.assertRaisesRegex(ValueError, "ALGO_CONTROL_REPO is not set"):
            control_repo({"ALGO_CONTROL_REPO": " "})
        with self.assertRaisesRegex(ValueError, "not a directory"):
            control_repo({"ALGO_CONTROL_REPO": str(self.root / "missing")})

    def test_state_names_the_commit_and_the_configs_that_differ(self) -> None:
        self.assertIsNone(control_repo_state(self.root, [self.host]).commit)
        head = self.commit()
        clean = control_repo_state(self.root, [self.host, self.services])
        self.assertEqual((clean.commit, clean.uncommitted, clean.refusal()), (head, (), None))

        self.services.write_text('{"colo": "fal"}', encoding="utf-8")
        (self.root / "deploy/hosts/prod/notes.md").write_text("x", encoding="utf-8")
        dirty = control_repo_state(self.root, [self.host, self.services])
        self.assertEqual(len(dirty.uncommitted), 1)
        self.assertIn("production-services.json", dirty.uncommitted[0])
        # Only the configs read count: an unrelated untracked file does not.
        self.assertNotIn("notes.md", dirty.refusal())

        new_host = self.root / "deploy/hosts/new/production-host.json"
        new_host.parent.mkdir()
        new_host.write_text("{}", encoding="utf-8")
        self.assertEqual(len(control_repo_state(self.root, [new_host]).uncommitted), 1)

        # A config the repo ignores is not committed either.
        (self.root / ".gitignore").write_text("deploy/hosts/ignored/\n", encoding="utf-8")
        ignored = self.root / "deploy/hosts/ignored/production-host.json"
        ignored.parent.mkdir()
        ignored.write_text("{}", encoding="utf-8")
        self.assertEqual(control_repo_state(self.root, [ignored]).uncommitted, ("!! " + str(ignored.relative_to(self.root)),))

    def test_deploy_configs_must_be_in_the_repo_and_committed_to_execute(self) -> None:
        with TemporaryDirectory() as other:
            outside = Path(other) / "host.json"
            outside.write_text("{}", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "is not in the control repo"):
                check_deploy_configs([outside], execute=False, env=self.env)
            # An explicit file outside it is read but not checked.
            self.commit()
            state = check_deploy_configs(
                [self.host], also_read=[outside], execute=True, env=self.env
            )
            self.assertEqual(state.uncommitted, ())

        self.host.write_text('{"host": "x"}', encoding="utf-8")
        self.assertEqual(
            len(check_deploy_configs([self.host], execute=False, env=self.env).uncommitted), 1
        )
        with self.assertRaisesRegex(ValueError, "commit the control repo's changes"):
            check_deploy_configs([self.host], execute=True, env=self.env)


if __name__ == "__main__":
    unittest.main()
