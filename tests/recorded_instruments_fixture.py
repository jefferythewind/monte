"""Recorded instruments files for tests that run a recorder binary."""

from __future__ import annotations

import json
from pathlib import Path

from algo_trading.market_data.instrument_metadata_check import CONFIG, configured_markets


def every_configured_instrument(root: Path, exchange: str) -> str:
    """Write a recorded instruments file under `root` listing every instrument
    the checked-in `exchange` config defines, and return its path."""
    instruments = [market.instrument for market in configured_markets(CONFIG, {exchange})]
    path = root / f"{exchange.lower()}-recorded-instruments.json"
    path.write_text(json.dumps({"instruments": instruments}), encoding="utf-8")
    return str(path)


def every_configured_native_id(root: Path, exchange: str, key: str, entry_key: str | None = None) -> str:
    """Write a recorded instruments file under `root` listing, for a recorder
    that resolves its own markets, the native ID (config field `key`, written
    as `entry_key`, by default the same) of every market the checked-in
    `exchange` config defines, and return its path."""
    instruments = [
        {entry_key or key: market.settings[key]} for market in configured_markets(CONFIG, {exchange})
    ]
    path = root / f"{exchange.lower()}-recorded-instruments.json"
    path.write_text(json.dumps({"instruments": instruments}), encoding="utf-8")
    return str(path)
