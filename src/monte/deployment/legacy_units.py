"""Retire the units a host installed under the project's old `algo-mm-` names.

Before the rename to monte, the helper installed every unit, wrapper script,
and needrestart exclusion under `algo-mm-`. It now installs them under
`monte-`, and starts those, so on a host set up before the rename a deploy
would leave each old unit running beside its replacement: every market
recorded twice into one data root, two compactors, two sets of upload timers.

A deploy therefore retires each old unit as it installs its replacement:

- **Before the reload,** it stops, disables, and deletes the `algo-mm-` twin
  of every unit the bundle installs. Most replacements the deploy then starts
  itself (timers, the compactor, recorders). One it installs but never starts,
  such as the LiveViewer, is started only if its old twin was enabled, so the
  rename keeps whether it runs.
- **Wrapper scripts:** the old helper's scripts in `/opt/algo-mm/bin` go, and
  the directory with them if nothing else is in it.
- **Strategies are left alone.** Their units are written by hand, so the
  helper cannot replace them; an operator moves each one to a
  `monte-strategy-` unit running `monte_bot`. Until the last old strategy unit
  is gone, the old strategy drop-in and needrestart exclusion stay, since they
  still apply to it; a deploy after that removes them.

On a host set up after the rename, none of these files exist and every
command is a no-op.
"""

from __future__ import annotations

import shlex
from collections.abc import Iterable

from .market_stats_job import MARKET_STATS_SERVICE, MARKET_STATS_TIMER
from .needrestart import NEEDRESTART_CONF_DIR

LEGACY_PREFIX = "algo-mm-"
PREFIX = "monte-"
SYSTEMD_DIR = "/etc/systemd/system"
LEGACY_SCRIPTS_DIR = "/opt/algo-mm/bin"
# What the old helper wrote there; anything else in the directory is an
# operator's and stays.
LEGACY_SCRIPTS = (
    "algo-mm-spool-ingest.sh",
    "algo-mm-catalog-upload.sh",
    "algo-mm-manifest-export.sh",
    "algo-mm-hourly-market-stats.sh",
)
LEGACY_NEEDRESTART = f"{NEEDRESTART_CONF_DIR}/algo-mm.conf"
LEGACY_STRATEGY_DROPIN_DIR = "algo-mm-strategy-.service.d"
# A strategy that owns an isolated core runs in this slice.
LEGACY_SLICE = "algo-mm-isolated.slice"
# Old units with no counterpart in a bundle that still go: a recording host's
# stats job, which the bundle leaves out once another host runs it.
ALWAYS_RETIRED = (MARKET_STATS_TIMER, MARKET_STATS_SERVICE)
# Not slices: an old strategy unit may still run in the old one.
_UNIT_SUFFIXES = (".service", ".timer")


def legacy_name(unit: str) -> str | None:
    """`monte-recorder-okx.service` -> `algo-mm-recorder-okx.service`."""
    if not unit.startswith(PREFIX) or not unit.endswith(_UNIT_SUFFIXES):
        return None
    return LEGACY_PREFIX + unit[len(PREFIX) :]


def _marker(marker_dir: str, unit: str) -> str:
    # `marker_dir` is shell-quoted already; `unit` is a checked unit name.
    return f"{marker_dir}/legacy-enabled-{unit}"


def retire_commands(
    *,
    units: Iterable[str],
    started: Iterable[str],
    become: str,
    marker_dir: str,
    systemd_dir: str = SYSTEMD_DIR,
) -> list[str]:
    """Stop, disable, and delete the old twin of each of `units`, the unit
    files a deploy installs. Run before the reload. For a unit not in
    `started`, which the deploy installs but does not start, it leaves a
    marker in `marker_dir` (root's staging directory, shell-quoted) when the
    old twin was enabled; `start_carried_over_commands` reads it."""
    started = set(started)
    commands = []
    for unit in sorted(set(units) | set(ALWAYS_RETIRED)):
        legacy = legacy_name(unit)
        if legacy is None:
            continue
        path = shlex.quote(f"{systemd_dir}/{legacy}")
        quoted = shlex.quote(legacy)
        steps = []
        if unit not in started and unit in set(units):
            steps.append(
                f"if {become}systemctl is-enabled -q {quoted} 2>/dev/null; then "
                f"touch {_marker(marker_dir, unit)}; fi"
            )
        # A static unit, such as a timer's service, cannot be disabled; stop
        # it instead.
        steps.append(
            f"{{ {become}systemctl disable --now {quoted} >/dev/null 2>&1 || "
            f"{become}systemctl stop {quoted}; }}"
        )
        steps.append(f"{become}rm -f {path}")
        commands.append(f"if [ -e {path} ]; then {' && '.join(steps)}; fi")
    return commands


def start_carried_over_commands(
    *, units: Iterable[str], started: Iterable[str], become: str, marker_dir: str
) -> list[str]:
    """After the reload, start each replacement the deploy does not start
    itself whose old twin was enabled."""
    started = set(started)
    return [
        f"if [ -e {_marker(marker_dir, unit)} ]; then "
        f"{become}systemctl enable --now {shlex.quote(unit)}; fi"
        for unit in sorted(set(units) - started)
        if legacy_name(unit) is not None
    ]


def cleanup_commands(
    *,
    become: str,
    scripts: Iterable[str] = LEGACY_SCRIPTS,
    systemd_dir: str = SYSTEMD_DIR,
    scripts_dir: str = LEGACY_SCRIPTS_DIR,
    needrestart: str = LEGACY_NEEDRESTART,
) -> list[str]:
    """Remove the old wrapper scripts, and, once no old strategy unit is
    left, the old strategy drop-in, isolated slice, and needrestart
    exclusion. `scripts` are the old wrapper scripts this deploy replaces."""
    scripts = " ".join(shlex.quote(f"{scripts_dir}/{name}") for name in scripts)
    legacy_dir = shlex.quote(scripts_dir)
    parent = shlex.quote(scripts_dir.rsplit("/", 1)[0])
    # A pattern, not a glob: root installs and checks files by exact name.
    strategy_unit = shlex.quote(rf"^{LEGACY_PREFIX}strategy-.\{{1,\}}[.]service$")
    dropin = shlex.quote(f"{systemd_dir}/{LEGACY_STRATEGY_DROPIN_DIR}")
    legacy_slice = shlex.quote(f"{systemd_dir}/{LEGACY_SLICE}")
    return [
        f"{become}rm -f {scripts}",
        f"{{ {become}rmdir {legacy_dir} {parent} 2>/dev/null || true; }}",
        f"if ! ls {shlex.quote(systemd_dir)} | grep -q {strategy_unit}; then "
        f"{become}rm -rf {dropin} && "
        f"{become}rm -f {legacy_slice} {shlex.quote(needrestart)}; fi",
    ]
