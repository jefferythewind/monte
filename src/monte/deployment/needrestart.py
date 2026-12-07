"""Keep needrestart from restarting monte services after package upgrades;
see docs/operations/deployment.md#automatic-restarts."""

from __future__ import annotations

import shlex

NEEDRESTART_CONF_DIR = "/etc/needrestart/conf.d"
NEEDRESTART_DROPIN_PATH = f"{NEEDRESTART_CONF_DIR}/monte.conf"
# Ubuntu's unattended upgrades run needrestart, which restarts every service
# whose binary or libraries changed. A rebuild replaces the monte binaries
# in place, so the next upgrade window would restart every monte service:
# strategies come back up Stopped, and recorders split a window's segments.
# Mapping the units to 0 defers them; the operator restarts them instead.
NEEDRESTART_DROPIN = (
    "# Never restart monte services automatically after package upgrades.\n"
    "# Strategies come back up Stopped, and recording splits segments mid-window;\n"
    "# restart what a rebuild replaced yourself instead.\n"
    "$nrconf{override_rc}->{qr(^monte-)} = 0;\n"
)


def needrestart_exclusion_command(become: str) -> str:
    # Written on every run, since the file is ours alone, and only where
    # needrestart is installed.
    conf_dir = shlex.quote(NEEDRESTART_CONF_DIR)
    dropin = shlex.quote(NEEDRESTART_DROPIN_PATH)
    return (
        f"if [ -d {conf_dir} ]; then "
        f"printf %s {shlex.quote(NEEDRESTART_DROPIN)} | {become}tee {dropin} >/dev/null; fi"
    )
