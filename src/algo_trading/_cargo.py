"""The Cargo profile the Python wrappers build Rust binaries with.

`ALGO_MM_CARGO_PROFILE` names it: `dev` (the default) or `release`, or any
profile `Cargo.toml` defines. Tests and CI keep `dev`, which compiles faster
and keeps overflow checks and `debug_assert!`s. Research replays on real data
should set `release`, which runs the same code 5-7x faster with identical
output.
"""

from __future__ import annotations

from collections.abc import Mapping
import os

CARGO_PROFILE_ENV = "ALGO_MM_CARGO_PROFILE"
DEFAULT_CARGO_PROFILE = "dev"


def cargo_profile(env: Mapping[str, str] | None = None) -> str:
    """The profile `env` (default: the process environment) selects."""
    source = os.environ if env is None else env
    profile = source.get(CARGO_PROFILE_ENV, "").strip()
    return profile or DEFAULT_CARGO_PROFILE


def cargo_profile_args(env: Mapping[str, str] | None = None) -> list[str]:
    """Arguments for `cargo build` or `cargo run` that select the profile."""
    profile = cargo_profile(env)
    return [] if profile == DEFAULT_CARGO_PROFILE else ["--profile", profile]


def cargo_profile_dir(env: Mapping[str, str] | None = None) -> str:
    """The `target/` subdirectory the profile builds into."""
    profile = cargo_profile(env)
    return "debug" if profile == DEFAULT_CARGO_PROFILE else profile
