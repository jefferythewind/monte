#!/usr/bin/env python3
"""Enforce repository-wide architectural and hygiene invariants.

Checks mechanical rules from AGENTS.md and docs/checklists/ so they are
enforced programmatically in CI instead of relying on memory or prompts:
  1. `crates/market_data/config/` contains only approved metadata files.
  2. `RENAMED_VENUES` matches exactly between Rust (`crates/core/src/lib.rs`)
     and Python (`src/monte/market_data/venue_names.py`).
  3. No `#[derive(Debug)]` struct in Rust has an unredacted secret/private-key
     field (`private_key`, `api_secret`, `secret_key`, `signing_key`,
     `passphrase`).
  4. Markout helpers in Python do not construct `Midpoint` or `Microprice`
     without `exclude_own_orders=True`.
  5. Production Rust and Python files stay within the 1,000-LOC budget
     (existing oversized files are ratcheted at their current ceiling so they
     cannot grow further).
"""
from __future__ import annotations

import ast
from pathlib import Path
import re
import sys

REPO = Path(__file__).resolve().parent.parent

ALLOWED_MARKET_DATA_CONFIG_FILES = {
    "instrument-metadata.json",
    "perpl-market-ids.json",
}

MAX_PROD_LOC = 1000

# Existing oversized production files (production LOC excluding inline
# `#[cfg(test)]` tail modules). Ratcheted so no new file exceeds MAX_PROD_LOC
# and existing oversized files do not grow further.
OVERSIZED_PROD_FILE_CEILINGS: dict[str, int] = {
    "crates/config/src/lib.rs": 1700,
    "crates/config/src/validation.rs": 2500,
    "crates/engine/src/market_data.rs": 1310,
    "crates/engine/src/market_data_engine.rs": 1560,
    "crates/execution/src/manager.rs": 1040,
    "crates/feed/src/lib.rs": 1650,
    "crates/market_data/src/avro_decode.rs": 1025,
    "crates/market_data/src/binance/mod.rs": 1120,
    "crates/market_data/src/live_consume.rs": 1030,
    "crates/market_data/src/replay/mod.rs": 1185,
    "crates/runtime/src/bot/live.rs": 1380,
    "crates/runtime/src/bot/mod.rs": 2410,
    "crates/runtime/src/strategy_simulation/handler.rs": 1105,
    "crates/signal_sampling/src/process.rs": 1085,
    "crates/signals/src/lib.rs": 1670,
    "crates/simulator/src/simulator.rs": 1945,
    "crates/strategy/src/engine.rs": 1880,
    "crates/strategy/src/runtime.rs": 1450,
    "crates/venues/src/hyperliquid/orders.rs": 1340,
    "crates/venues/src/kraken/orders.rs": 1165,
    "crates/venues/src/kuru/mod.rs": 2170,
    "crates/venues/src/lighter/orders.rs": 1020,
    "crates/venues/src/wallet_balances.rs": 1035,
    "src/monte/market_data/metadata_db.py": 1110,
    "src/monte/market_data/sync.py": 1030,
    "src/monte/signal_sampling/historical_research.py": 1320,
    "src/monte/signal_sampling/signal_viewer/_html.py": 3510,
    "src/monte/signal_sampling/signal_viewer_sim.py": 1210,
}

SECRET_FIELD_RE = re.compile(
    r"\b(?:pub\s+)?(?:\([^)]*\)\s+)?(private_key|api_secret|secret_key|signing_key|passphrase)\s*:"
)


def check_market_data_config_dir(repo: Path) -> list[str]:
    config_dir = repo / "crates/market_data/config"
    if not config_dir.is_dir():
        return ["crates/market_data/config directory is missing"]
    actual = {p.name for p in config_dir.iterdir() if not p.name.startswith(".")}
    unexpected = sorted(actual - ALLOWED_MARKET_DATA_CONFIG_FILES)
    if unexpected:
        return [
            f"crates/market_data/config contains unexpected file(s): {', '.join(unexpected)} "
            f"(allowed: {', '.join(sorted(ALLOWED_MARKET_DATA_CONFIG_FILES))})"
        ]
    return []


def parse_rust_renamed_venues(text: str) -> dict[str, str]:
    match = re.search(
        r"pub const RENAMED_VENUES:\s*&\[\(&str,\s*&str\)\]\s*=\s*&\[(.*?)\];",
        text,
        re.DOTALL,
    )
    if not match:
        raise ValueError("RENAMED_VENUES not found in crates/core/src/lib.rs")
    pairs = re.findall(r'\(\s*"([^"]+)"\s*,\s*"([^"]+)"\s*\)', match.group(1))
    return dict(pairs)


def parse_python_renamed_venues(text: str) -> dict[str, str]:
    tree = ast.parse(text)
    for node in tree.body:
        if isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
            if node.target.id == "RENAMED_VENUES" and node.value is not None:
                return ast.literal_eval(node.value)
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == "RENAMED_VENUES":
                    return ast.literal_eval(node.value)
    raise ValueError("RENAMED_VENUES not found in src/monte/market_data/venue_names.py")


def check_renamed_venues_parity(repo: Path) -> list[str]:
    rust_map = parse_rust_renamed_venues((repo / "crates/core/src/lib.rs").read_text())
    py_map = parse_python_renamed_venues(
        (repo / "src/monte/market_data/venue_names.py").read_text()
    )
    if rust_map != py_map:
        return [
            f"RENAMED_VENUES mismatch between Rust ({rust_map}) and Python ({py_map})"
        ]
    return []


def is_test_mod_start(lines: list[str], idx: int) -> bool:
    """Return True when line `idx` is a `#[cfg(test)]` attribute on a `mod` item."""
    if lines[idx].strip() != "#[cfg(test)]":
        return False
    j = idx + 1
    while j < len(lines):
        stripped = lines[j].strip()
        if not stripped or stripped.startswith(("//", "#[")):
            j += 1
            continue
        return bool(re.match(r"^(?:pub(?:\([^)]*\))?\s+)?mod\s+", stripped))
    return False


def check_debug_secret_structs(repo: Path) -> list[str]:
    errors: list[str] = []
    derive_debug_re = re.compile(r"#\[derive\([^)]*\bDebug\b[^)]*\)\]")
    struct_re = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?struct\s+([A-Za-z0-9_]+)\s*\{")
    for rs_path in sorted((repo / "crates").rglob("*.rs")):
        rel = rs_path.relative_to(repo).as_posix()
        if "/tests/" in rel or rel.endswith("_tests.rs") or rel.endswith("/tests.rs"):
            continue
        lines = rs_path.read_text().splitlines()
        has_debug = False
        i = 0
        while i < len(lines):
            if is_test_mod_start(lines, i):
                break
            line = lines[i]
            if derive_debug_re.search(line):
                has_debug = True
                i += 1
                continue
            m = struct_re.match(line)
            if m and has_debug:
                struct_name = m.group(1)
                depth = line.count("{") - line.count("}")
                j = i + 1
                while j < len(lines) and depth > 0:
                    field_match = SECRET_FIELD_RE.search(lines[j])
                    if field_match and "redacted" not in lines[j].lower():
                        errors.append(
                            f"{rel}:{j + 1}: struct `{struct_name}` derives `Debug` and has "
                            f"secret field `{field_match.group(1)}` (implement redacted Debug manually)"
                        )
                    depth += lines[j].count("{") - lines[j].count("}")
                    j += 1
                has_debug = False
                i = j
                continue
            if line.strip() and not line.strip().startswith(("#[", "//")):
                has_debug = False
            i += 1
    return errors


def check_markout_microprice(repo: Path) -> list[str]:
    errors: list[str] = []
    for root_dir in ("src", "scripts"):
        base = repo / root_dir
        if not base.is_dir():
            continue
        for py_path in sorted(base.rglob("*.py")):
            rel = py_path.relative_to(repo).as_posix()
            tree = ast.parse(py_path.read_text(), filename=rel)
            file_is_markout = "markout" in py_path.stem.lower()
            for node in ast.walk(tree):
                if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    in_markout = file_is_markout or "markout" in node.name.lower()
                    if not in_markout:
                        continue
                    for call in ast.walk(node):
                        if not isinstance(call, ast.Call):
                            continue
                        func_name = (
                            call.func.id
                            if isinstance(call.func, ast.Name)
                            else call.func.attr
                            if isinstance(call.func, ast.Attribute)
                            else ""
                        )
                        if func_name == "Midpoint":
                            errors.append(
                                f"{rel}:{call.lineno}: markout code uses `Midpoint`; "
                                "use `Microprice(..., exclude_own_orders=True)` per AGENTS.md"
                            )
                        elif func_name == "Microprice":
                            kw = next(
                                (k for k in call.keywords if k.arg == "exclude_own_orders"),
                                None,
                            )
                            is_true = (
                                kw is not None
                                and isinstance(kw.value, ast.Constant)
                                and kw.value.value is True
                            )
                            if not is_true:
                                errors.append(
                                    f"{rel}:{call.lineno}: markout `Microprice` must pass "
                                    "`exclude_own_orders=True` per AGENTS.md"
                                )
    return errors


def rust_prod_loc(path: Path) -> int:
    lines = path.read_text().splitlines()
    for idx in range(len(lines)):
        if is_test_mod_start(lines, idx):
            return idx
    return len(lines)


def check_prod_file_sizes(repo: Path) -> list[str]:
    errors: list[str] = []
    # Rust production files
    for rs_path in sorted((repo / "crates").rglob("*.rs")):
        rel = rs_path.relative_to(repo).as_posix()
        name = rs_path.name
        if (
            "/tests/" in rel
            or "/simulation_test/" in rel
            or name.endswith("_tests.rs")
            or name.endswith("_test.rs")
            or name.endswith("_bench.rs")
            or name in {"tests.rs", "test_env.rs", "latency_bench.rs", "relay_mock.rs"}
        ):
            continue
        loc = rust_prod_loc(rs_path)
        ceiling = OVERSIZED_PROD_FILE_CEILINGS.get(rel, MAX_PROD_LOC)
        if loc > ceiling:
            errors.append(
                f"{rel}: {loc} prod LOC exceeds limit of {ceiling} "
                "(split into smaller modules per AGENTS.md)"
            )
    # Python production files
    for py_path in sorted((repo / "src").rglob("*.py")):
        rel = py_path.relative_to(repo).as_posix()
        loc = len(py_path.read_text().splitlines())
        ceiling = OVERSIZED_PROD_FILE_CEILINGS.get(rel, MAX_PROD_LOC)
        if loc > ceiling:
            errors.append(
                f"{rel}: {loc} LOC exceeds limit of {ceiling} "
                "(split into smaller modules per AGENTS.md)"
            )
    return errors


def run_all(repo: Path = REPO) -> list[str]:
    errors: list[str] = []
    errors.extend(check_market_data_config_dir(repo))
    errors.extend(check_renamed_venues_parity(repo))
    errors.extend(check_debug_secret_structs(repo))
    errors.extend(check_markout_microprice(repo))
    errors.extend(check_prod_file_sizes(repo))
    return errors


def main() -> int:
    errors = run_all(REPO)
    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        return 1
    print("All repository invariants passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
