"""Where a host deploy stages the files root installs.

The service user owns the checkout and parses untrusted network data, so root
must never run code from the checkout or install from a path that user can
write. A deploy instead:

- generates the services bundle on the machine running the plan, from that
  machine's checkout and the same services config it uploads;
- uploads the bundle and the configs into a staging directory on the host
  that it creates fresh, owner-only (0700), under a random name, so no other
  account can read the credentials or swap a file before root installs it;
- installs from that directory by exact file names, checked here, never by
  glob; and
- removes each config once installed, and the directory at the end.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path, PurePosixPath
import re
import secrets
import shlex
import subprocess
import sys
import tempfile
from tempfile import TemporaryDirectory

from . import recorded_instruments, segment_compaction
from .cpu_weights import DROPIN_FILE_NAME, DROPINS
from .market_stats_job import (
    MARKET_STATS_TIMER,
    retire_market_stats_job_command,
    with_market_stats_job_mode,
)
from .services import DeploymentConfig, generate_deployment

REMOTE_STAGING_PARENT = "/tmp"
STAGING_PREFIX = "algo-mm-deploy-"
# A different name locally, so the two never collide when the host deployed
# to is the machine running the plan.
LOCAL_STAGING_PREFIX = "algo-mm-bundle-"
SERVICES_CONFIG_NAME = "production-services.json"
RCLONE_CONFIG_NAME = "rclone.conf"
BUNDLE_NAME = "bundle"
SERVICES_SCRIPT = Path(__file__).resolve().parents[3] / "scripts" / "deployment" / "services.py"

_TOKEN = re.compile(r"[A-Za-z0-9_-]+")
_UNIT_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9@._-]*\.(service|timer)")
_INSTRUMENTS_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*\.json")


@dataclass(frozen=True)
class Staging:
    """A deploy's staging directories: one on the machine running the plan,
    for the generated bundle, and one on the host."""

    local_dir: str
    remote_dir: str

    @classmethod
    def create(cls, token: str | None = None) -> "Staging":
        """Name both directories after `token`, random unless given (tests).

        Each is created with `mkdir -m 0700`, which fails if the name exists,
        so the random name works as `mktemp -d` does while staying known to
        the later upload actions of a plan built before any of them runs.
        Nothing is created while the plan is only built or printed.
        """
        token = secrets.token_hex(16) if token is None else token
        if not _TOKEN.fullmatch(token):
            raise ValueError(f"staging token must match {_TOKEN.pattern}: {token!r}")
        return cls(
            local_dir=str(Path(tempfile.gettempdir()) / (LOCAL_STAGING_PREFIX + token)),
            remote_dir=f"{REMOTE_STAGING_PARENT}/{STAGING_PREFIX + token}",
        )

    @property
    def local_bundle(self) -> str:
        return str(Path(self.local_dir) / BUNDLE_NAME)

    def remote(self, name: str) -> str:
        return f"{self.remote_dir}/{name}"

    @property
    def remote_bundle(self) -> str:
        return self.remote(BUNDLE_NAME)


def create_local_dir_argv(staging: Staging) -> list[str]:
    return ["mkdir", "-m", "0700", staging.local_dir]


def generate_bundle_argv(
    staging: Staging, services_config_path: str, market_stats_job_mode: str
) -> list[str]:
    """Run this checkout's generator, as the operator, on the same config the
    plan uploads."""
    return [
        sys.executable,
        str(SERVICES_SCRIPT),
        "generate",
        "--config",
        services_config_path,
        "--output-dir",
        staging.local_bundle,
        "--market-stats-job",
        market_stats_job_mode,
    ]


def remove_local_dir_argv(staging: Staging) -> list[str]:
    return ["rm", "-rf", staging.local_dir]


def create_remote_dir_command(staging: Staging) -> str:
    """Run as the SSH user, which then owns the directory and uploads into it."""
    return f"mkdir -m 0700 {shlex.quote(staging.remote_dir)}"


def remove_remote_dir_command(staging: Staging, become: str) -> str:
    """Root may have taken the directory by then, so remove it as root."""
    return f"{become}rm -rf {shlex.quote(staging.remote_dir)}"


def local_commit() -> str:
    """The commit of the checkout whose generator writes the bundle."""
    return subprocess.run(
        ["git", "-C", str(SERVICES_SCRIPT.parents[2]), "rev-parse", "HEAD"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()


def check_commit_command(repo_path: str, commit: str) -> str:
    """Fail unless the host checkout is at `commit`, the commit the bundle is
    generated from, so its units match the binaries the host builds. Run as
    the service user, which owns the checkout."""
    repo = shlex.quote(repo_path)
    expected = shlex.quote(commit)
    return (
        f'head=$(git -C {repo} rev-parse HEAD) && if [ "$head" != {expected} ]; then '
        f'echo "deploy: host checkout is at $head, but the bundle is generated from "{expected}'
        '"; deploy from a checkout at the host\'s commit, or pass --allow-commit-mismatch" >&2; '
        "exit 1; fi"
    )


def with_cleanup(command: str, cleanup: str) -> str:
    """Run `cleanup` whether or not `command` succeeds, keeping its status."""
    return f"({command}); status=$?; {cleanup}; exit $status"


@dataclass(frozen=True)
class BundleFiles:
    """The names in a generated bundle that root installs by name."""

    units: tuple[str, ...]
    recorded_instruments: tuple[str, ...]


def bundle_files(config: DeploymentConfig, market_stats_job_mode: str) -> BundleFiles:
    """Generate the bundle `config` makes into a scratch directory and list
    the unit and recorded instruments files in it.

    The plan's generate action, run later from the same config, writes the
    same names. Each is checked, so a name from the config cannot reach the
    install command as a path or a shell word.
    """
    config = with_market_stats_job_mode(config, market_stats_job_mode)
    # Checked before generating, which writes them as paths; a recorder's
    # unit name also reaches `systemctl`.
    for service in config.recorders:
        _check_name(service.unit_name, _UNIT_NAME, "systemd unit")
        _check_name(
            recorded_instruments.file_name(service.name),
            _INSTRUMENTS_NAME,
            "recorded instruments file",
        )
    with TemporaryDirectory() as tmp:
        written = [
            PurePosixPath(path.relative_to(tmp).as_posix())
            for path in generate_deployment(config, tmp)
        ]
    units = sorted(path.name for path in written if path.parent == PurePosixPath("systemd"))
    instruments = sorted(
        path.name
        for path in written
        if path.parent == PurePosixPath(recorded_instruments.BUNDLE_DIR)
    )
    for unit in units:
        _check_name(unit, _UNIT_NAME, "systemd unit")
    for name in instruments:
        _check_name(name, _INSTRUMENTS_NAME, "recorded instruments file")
    return BundleFiles(units=tuple(units), recorded_instruments=tuple(instruments))


def _check_name(name: str, pattern: re.Pattern[str], kind: str) -> None:
    if not pattern.fullmatch(name):
        raise ValueError(f"refusing to install {name!r}: not a valid {kind} name")


# Units that recorded spot and perp in one process, before each category got
# its own unit (see `CATEGORY_RECORDERS` in services.py).
COMBINED_CATEGORY_RECORDER_UNITS = (
    "algo-mm-recorder-binance.service",
    "algo-mm-recorder-bybit.service",
    "algo-mm-recorder-okx.service",
)


def env_file_roots_check(services_config: DeploymentConfig, become: str) -> str:
    """Fail unless the installed env file's roots, if it sets them, are this
    config's colo trees.

    Units load the env file with `EnvironmentFile=`, whose settings override
    the units' own `Environment=`, and the env file is installed only once. A
    root left from before colos would keep every recorder writing outside its
    colo tree, where nothing registers or uploads it.
    """
    env_file = shlex.quote(services_config.env_file)
    checks = []
    for key, root in (
        ("MARKET_DATA_ROOT", services_config.market_data_root),
        ("ALGO_MM_CATALOG_ROOT", services_config.catalog_root),
    ):
        expected = shlex.quote(f"{key}={root}")
        message = shlex.quote(
            f"{services_config.env_file} sets {key} to another root than {root}: "
            "set it to that, since it overrides the units' own"
        )
        checks.append(
            f"if {become}grep -q '^{key}=' {env_file} && ! {become}grep -qx {expected} {env_file}; "
            f"then echo {message} >&2; exit 1; fi"
        )
    # The install joins its commands as `(cmd) && (cmd)`. A check that opened
    # with its own parenthesis would start `((`, which bash reads as arithmetic.
    return "; ".join(checks)


def install_services_commands(
    *,
    services_config: DeploymentConfig,
    become: str,
    enable_recorders: bool,
    runs_market_stats_job: bool,
    bundle_dir: str,
    bundle: BundleFiles,
) -> list[str]:
    """Root's commands that install the staged bundle at `bundle_dir`
    (shell-quoted already), each file by its exact name."""
    service_units = " ".join(
        shlex.quote(service.unit_name)
        for service in services_config.recorders
    )
    # Recorder units were named algo-mm-capture-<venue>.service, and the
    # venues that now record each category in its own unit had one unit for
    # both. Stop and remove those first: a replacement started beside its old
    # twin would fail on the archive lock the old one still holds.
    configured_units = {service.unit_name for service in services_config.recorders}
    combined_units = " ".join(
        f"/etc/systemd/system/{unit}"
        for unit in COMBINED_CATEGORY_RECORDER_UNITS
        if unit not in configured_units
    )
    retire_legacy_units = (
        f"for unit in /etc/systemd/system/algo-mm-capture-*.service {combined_units}; do "
        '[ -e "$unit" ] || continue; '
        f'{become}systemctl disable --now "$(basename "$unit")" && {become}rm -f "$unit"; '
        f"done && {become}systemctl daemon-reload"
    )
    # The viewer unit was algo-mm-market-data-viewer.service. It holds the
    # viewer port, so stop it, and start its replacement only where the old
    # one was installed: a fresh viewer is still enabled by hand.
    legacy_viewer = "/etc/systemd/system/algo-mm-market-data-viewer.service"
    start_viewer = (
        f" && {become}systemctl enable --now {services_config.viewer_service.unit_name}"
        if services_config.viewer_service.enabled
        else ""
    )
    retire_legacy_viewer = (
        f"if [ -e {legacy_viewer} ]; then "
        f"{become}systemctl disable --now algo-mm-market-data-viewer.service && "
        f"{become}rm -f {legacy_viewer} && {become}systemctl daemon-reload{start_viewer}; fi"
    )
    enable_recording = (
        f"{retire_legacy_units} && "
        f"{become}systemctl enable {service_units} && {become}systemctl restart {service_units}"
        if enable_recorders and service_units
        else "true"
    )
    instruments_dir = shlex.quote(services_config.recorded_instruments_dir)
    runs_stats = runs_market_stats_job and services_config.market_stats_job.enabled
    units = " ".join(f"{bundle_dir}/systemd/{shlex.quote(unit)}" for unit in bundle.units)
    instruments = " ".join(
        f"{bundle_dir}/etc/recorded-instruments/{shlex.quote(name)}"
        for name in bundle.recorded_instruments
    )
    return [
        f"{become}install -d -m 0755 /opt/algo-mm/bin /etc/algo-mm /etc/systemd/system",
        f"{become}install -m 0755 {bundle_dir}/bin/algo-mm-spool-ingest.sh /opt/algo-mm/bin/algo-mm-spool-ingest.sh",
        f"{become}install -m 0755 {bundle_dir}/bin/algo-mm-catalog-upload.sh /opt/algo-mm/bin/algo-mm-catalog-upload.sh",
        f"{become}install -m 0755 {bundle_dir}/bin/algo-mm-manifest-export.sh /opt/algo-mm/bin/algo-mm-manifest-export.sh",
        *(
            [
                f"{become}install -m 0755 {bundle_dir}/bin/algo-mm-hourly-market-stats.sh /opt/algo-mm/bin/algo-mm-hourly-market-stats.sh"
            ]
            if runs_stats
            else []
        ),
        (
            f"test -f {shlex.quote(services_config.env_file)} || "
            f"{become}install -m 0640 -o root -g {shlex.quote(services_config.group)} "
            f"{bundle_dir}/etc/algo-mm.env.example {shlex.quote(services_config.env_file)}"
        ),
        env_file_roots_check(services_config, become),
        *(
            [
                f"{become}install -d -m 0755 {instruments_dir}",
                f"{become}install -m 0644 {instruments} {instruments_dir}/",
            ]
            if bundle.recorded_instruments
            else []
        ),
        f"{become}install -m 0644 {units} /etc/systemd/system/",
        # CPU weights for strategies, NATS, and SSH sessions, units this
        # bundle does not write. A reload applies them to running units.
        *(
            f"{become}install -D -m 0644 {bundle_dir}/systemd/{directory}/{DROPIN_FILE_NAME} "
            f"/etc/systemd/system/{directory}/{DROPIN_FILE_NAME}"
            for directory, _, _ in DROPINS
        ),
        f"{become}systemctl daemon-reload",
        retire_legacy_viewer,
        f"{become}systemctl enable --now algo-mm-spool-ingest.timer",
        f"{become}systemctl enable --now algo-mm-catalog-upload.timer",
        f"{become}systemctl enable --now algo-mm-manifest-export.timer",
        (
            f"{become}systemctl enable --now {MARKET_STATS_TIMER}"
            if runs_stats
            else retire_market_stats_job_command(become)
        ),
        *segment_compaction.install_commands(services_config, become),
        enable_recording,
    ]
