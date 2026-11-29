"""Find the deployment configs a research script sends its jobs with.

A research script runs its jobs on a host over SSH, so it needs that host's
host config and a services config (for the data paths and bucket). Both come
from the control repo (`ALGO_CONTROL_REPO`), and a research host's folder
there has no services config of its own, so the two are named separately:

- `ALGO_RESEARCH_TARGET_HOST_CONFIG`: the host config of the host jobs run
  on, such as `deploy/hosts/research/research-host.json`.
- `ALGO_RESEARCH_SERVICES_CONFIG`: a services config, such as
  `deploy/hosts/<prod host>/production-services.json`.

A relative path is resolved against the control repo.
"""

from __future__ import annotations

import os
from pathlib import Path
from typing import Mapping

from algo_trading.deployment.control_repo import in_control_repo

TARGET_HOST_CONFIG_ENV = "ALGO_RESEARCH_TARGET_HOST_CONFIG"
SERVICES_CONFIG_ENV = "ALGO_RESEARCH_SERVICES_CONFIG"


def research_deploy_files(env: Mapping[str, str] | None = None) -> tuple[Path, Path]:
    """The host config and services config a research script uses."""
    env = os.environ if env is None else env
    values = [env.get(name, "").strip() for name in (TARGET_HOST_CONFIG_ENV, SERVICES_CONFIG_ENV)]
    if not all(values):
        raise ValueError(
            f"set {TARGET_HOST_CONFIG_ENV} and {SERVICES_CONFIG_ENV} to the host config of the "
            "host to run jobs on and a services config, such as "
            "deploy/hosts/research/research-host.json and "
            "deploy/hosts/<prod host>/production-services.json in the control repo"
        )
    paths = tuple(in_control_repo(value, env) for value in values)
    for name, path in zip((TARGET_HOST_CONFIG_ENV, SERVICES_CONFIG_ENV), paths):
        if not path.is_file():
            raise FileNotFoundError(f"{name} names {path}, which does not exist")
    return paths[0], paths[1]
