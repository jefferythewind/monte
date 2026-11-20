"""The instruments each recorder unit records.

Each recorder entry in the production services config lists its recorded
instruments under ``instruments``. There is no "everything": every unit lists
what it records. Generation writes each list to the unit's own JSON file,
``{"instruments": [...]}``, and the unit points the recorder at it through
``MARKET_DATA_RECORDED_INSTRUMENTS``. The recorder refuses to start without
it, so the choice is always explicit and local to the host.

Most recorders list instrument IDs their checked-in venue config defines. A
recorder that resolves its own market definitions lists the venue's native
IDs instead, and names the market itself: Hyperliquid takes
``{"coin": "xyz:ANT"}``, Lighter ``{"market_index": 91}``, KURU2 and Crystal
``{"market_address": "0x..."}``, Perpl and Drake ``{"market_id": 10}``, and
Binance and Bybit, whose symbols repeat across spot and perpetuals,
``{"category": "spot", "symbol": "BTCUSDT"}``.
"""

from __future__ import annotations

import json
from pathlib import Path, PurePosixPath
from typing import Any

from algo_trading.market_data._metadata_check_common import CheckError
from algo_trading.market_data.instrument_metadata_check import instrument_id, read_json

RECORDED_INSTRUMENTS_ENV = "MARKET_DATA_RECORDED_INSTRUMENTS"
DEFAULT_RECORDED_INSTRUMENTS_DIR = "/etc/algo-mm/recorded-instruments"
# Where generation writes the files, relative to the bundle.
BUNDLE_DIR = "etc/recorded-instruments"

# Recorders that resolve their own markets: the keys each entry has, and the
# type of each key's value.
NATIVE_ID_RECORDERS: dict[str, dict[str, type]] = {
    "hyperliquid_recorder": {"coin": str},
    "binance_recorder": {"category": str, "symbol": str},
    "bybit_recorder": {"category": str, "symbol": str},
    "okx_recorder": {"inst_id": str},
    "coinbase_recorder": {"product_id": str},
    "kraken_recorder": {"pair": str},
    "lighter_recorder": {"market_index": int},
    "databento_recorder": {"raw_symbol": str},
    # A strategy's HelloTrade venue block names the same symbol `native_id`.
    "hellotrade_recorder": {"native_id": str},
    "kuru2_recorder": {"market_address": str},
    "crystal_recorder": {"market_address": str},
    "perpl_recorder": {"market_id": int},
    "drake_recorder": {"market_id": int},
}

# The category each one-category unit (``spot`` or ``perp``) records, as a
# native-ID entry names it: Binance's own ``perp``, Bybit's ``linear``, and an
# OKX instrument ID's ``-SWAP`` suffix.
_NATIVE_CATEGORY = {
    "binance_recorder": lambda entry: entry["category"],
    "bybit_recorder": lambda entry: "perp" if entry["category"] == "linear" else entry["category"],
    "okx_recorder": lambda entry: "perp" if entry["inst_id"].endswith("-SWAP") else "spot",
}


def _entry_shape(keys: dict[str, type]) -> str:
    """How an entry looks, for error messages: ``{"market_index": 0}``."""
    placeholders = {int: "0", str: '"..."'}
    return "{" + ", ".join(f'"{key}": {placeholders[kind]}' for key, kind in keys.items()) + "}"


def _valid_native_id(value: Any, kind: type) -> bool:
    if kind is int:
        return isinstance(value, int) and not isinstance(value, bool) and value >= 0
    return isinstance(value, str) and bool(value) and value == value.strip()


def parse_instruments(name: str, binary: str, value: Any) -> tuple[Any, ...]:
    """A recorder entry's ``instruments``: instrument IDs, or for a recorder
    in ``NATIVE_ID_RECORDERS``, objects naming the venue's own IDs."""
    native_keys = NATIVE_ID_RECORDERS.get(binary)
    entry_shape = _entry_shape(native_keys) if native_keys else None
    example = f"[{entry_shape}]" if entry_shape else '["VENUE.SYMBOL"]'
    if not isinstance(value, list) or not value:
        raise ValueError(
            f"recorder {name}: instruments is required and must be a non-empty list, "
            f"such as {example}; there is no all"
        )
    instruments: list[Any] = []
    for item in value:
        if native_keys is not None:
            if (
                not isinstance(item, dict)
                or set(item) != set(native_keys)
                or not all(_valid_native_id(item[key], kind) for key, kind in native_keys.items())
            ):
                raise ValueError(
                    f"recorder {name}: invalid instrument {item!r}; {binary} takes "
                    f"{entry_shape} entries"
                )
        elif (
            not isinstance(item, str)
            or "." not in item
            or item != item.strip()
        ):
            raise ValueError(f"recorder {name}: invalid instrument ID {item!r}")
        if item in instruments:
            raise ValueError(f"recorder {name}: instrument {item} is listed twice")
        instruments.append(item)
    return tuple(instruments)


def file_name(service_name: str) -> str:
    return f"{service_name}.json"


def env_value(installed_dir: str, service_name: str) -> str:
    """Where the unit's recorded instruments file is installed."""
    return str(PurePosixPath(installed_dir) / file_name(service_name))


def file_contents(instruments: tuple[Any, ...]) -> str:
    return json.dumps({"instruments": list(instruments)}, indent=2) + "\n"


def validate_instruments(
    name: str,
    instruments: tuple[Any, ...],
    config_path: Path,
    category: str | None,
) -> list[str]:
    """Errors for listed instruments the unit's venue config does not define.

    ``category`` is ``spot`` or ``perp`` for a recorder that records one
    category per unit; an instrument of the other category is an error there
    too, since that unit would never record it.
    """
    if not all(isinstance(instrument, str) for instrument in instruments):
        # Native IDs: the recorder resolves and names them at startup.
        return []
    try:
        defined = defined_instruments(config_path, category)
    except (CheckError, KeyError, OSError, ValueError) as exc:
        return [f"{name}: cannot read instruments from {config_path}: {exc}"]
    scope = f"{category} " if category else ""
    return [
        f"{name}: {config_path.name} defines no {scope}instrument {instrument}"
        for instrument in instruments
        if instrument not in defined
    ]


def defined_instruments(config_path: Path, category: str | None) -> set[str]:
    exchange = config_path.name.split("-")[0].upper()
    config = read_json(config_path)
    return {
        instrument_id(exchange, market)
        for market in config["markets"]
        if category is None or _market_category(market) == category
    }


def _market_category(market: dict) -> str:
    # Binance calls its perps `perp`, Bybit `linear`, and OKX `swap`.
    return "spot" if market.get("category") == "spot" else "perp"


def native_category_errors(
    name: str,
    binary: str,
    instruments: tuple[Any, ...],
    category: str | None,
) -> list[str]:
    """Errors for native-ID entries a one-category unit would refuse at
    startup: an entry of the other category than the unit's ``spot`` or
    ``perp``."""
    entry_category = _NATIVE_CATEGORY.get(binary)
    if entry_category is None or category is None:
        return []
    return [
        f"{name}: a {category} unit cannot record {instrument!r}"
        for instrument in instruments
        if isinstance(instrument, dict) and entry_category(instrument) != category
    ]
