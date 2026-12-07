"""The control repo: an installation's private configuration.

A control host (a laptop or a sandbox) deploys hosts and sends them research
jobs. It reads their configs from a clone of the installation's control repo,
which `MONTE_CONTROL_REPO` names:

```text
deploy/colos.csv
deploy/hosts/<host>/production-host.json, production-services.json
deploy/hosts/<host>/research-host.json
prod/strategies/...
```

`control-repo-example/` in this repo is a starting point. Deploying reads only
configs inside the control repo, and executes a plan only when the configs it
reads are committed there, so every deploy matches a commit.
"""

from __future__ import annotations

from dataclasses import dataclass
import os
from pathlib import Path
import subprocess
from typing import Callable, Mapping, Sequence

CONTROL_REPO_ENV = "MONTE_CONTROL_REPO"

GitRunner = Callable[[list[str]], subprocess.CompletedProcess[str]]


def control_repo(env: Mapping[str, str] | None = None) -> Path:
    """The control repo `MONTE_CONTROL_REPO` names; raise ``ValueError`` if
    it is unset or not a directory."""
    env = os.environ if env is None else env
    value = env.get(CONTROL_REPO_ENV, "").strip()
    if not value:
        raise ValueError(
            f"{CONTROL_REPO_ENV} is not set: set it to your clone of the control repo, "
            "such as ~/git/monte-control (see docs/operations/host-roles.md#control-hosts)"
        )
    path = Path(value).expanduser().resolve()
    if not path.is_dir():
        raise ValueError(f"{CONTROL_REPO_ENV} names {path}, which is not a directory")
    return path


def colos_file(env: Mapping[str, str] | None = None) -> Path:
    """The installation's colos file, `deploy/colos.csv` in the control repo."""
    return control_repo(env) / "deploy" / "colos.csv"


def in_control_repo(value: str | Path, env: Mapping[str, str] | None = None) -> Path:
    """``value``, resolved against the control repo when it is relative."""
    path = Path(value).expanduser()
    return path if path.is_absolute() else control_repo(env) / path


def outside(repo: Path, paths: Sequence[str | Path]) -> list[str]:
    """The ``paths`` that are not inside ``repo``."""
    root = repo.resolve()
    return [str(path) for path in paths if not Path(path).resolve().is_relative_to(root)]


@dataclass(frozen=True)
class ControlRepoState:
    path: Path
    # None when the control repo is not a git repository with a commit.
    commit: str | None
    # The configs read that differ from that commit, as `git status` lines.
    uncommitted: tuple[str, ...]

    def refusal(self) -> str | None:
        """Why a plan reading these configs must not run, if it must not."""
        if self.commit is None:
            return f"{CONTROL_REPO_ENV} ({self.path}) is not a git repository with a commit"
        if self.uncommitted:
            return (
                "commit the control repo's changes before deploying: "
                + "; ".join(self.uncommitted)
            )
        return None

    def to_dict(self) -> dict[str, object]:
        return {
            "path": str(self.path),
            "commit": self.commit,
            "uncommitted": list(self.uncommitted),
        }


def control_repo_state(
    repo: Path, paths: Sequence[str | Path], *, runner: GitRunner | None = None
) -> ControlRepoState:
    """The control repo's commit, and which of ``paths`` differ from it."""
    runner = runner or _run_git
    head = runner(["git", "-C", str(repo), "rev-parse", "--verify", "-q", "HEAD"])
    if head.returncode != 0:
        return ControlRepoState(repo, None, ())
    status = runner(
        [
            # --ignored: a config the repo ignores is not committed either.
            "git", "-C", str(repo), "status", "--porcelain", "--untracked-files=all",
            "--ignored", "--", *(str(Path(path).resolve()) for path in paths),
        ]
    )
    if status.returncode != 0:
        raise RuntimeError(f"git status failed in {repo}: {status.stderr.strip()}")
    lines = tuple(line for line in status.stdout.splitlines() if line.strip())
    return ControlRepoState(repo, head.stdout.strip(), lines)


def check_deploy_configs(
    paths: Sequence[str | Path],
    *,
    execute: bool,
    also_read: Sequence[str | Path] = (),
    env: Mapping[str, str] | None = None,
    runner: GitRunner | None = None,
) -> ControlRepoState:
    """Check the configs a deploy plan reads: ``paths`` must be inside the
    control repo, and, when the plan is executed, committed there. Configs in
    ``also_read`` (an explicit ``--colos``) count only if they are inside it.
    Raise ``ValueError`` naming what is wrong."""
    repo = control_repo(env)
    misplaced = outside(repo, paths)
    if misplaced:
        raise ValueError(
            f"{', '.join(misplaced)} is not in the control repo {repo} ({CONTROL_REPO_ENV}); "
            "deploy only from its configs"
        )
    read = [*paths, *(path for path in also_read if not outside(repo, [path]))]
    state = control_repo_state(repo, read, runner=runner)
    refusal = state.refusal() if execute else None
    if refusal:
        raise ValueError(refusal)
    return state


def _run_git(argv: list[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(argv, text=True, capture_output=True, check=False)
