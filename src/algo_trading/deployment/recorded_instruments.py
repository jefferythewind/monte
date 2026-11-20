"""The instruments each recorder unit records.

Each recorder entry in the production services config lists its recorded
instruments under ``instruments``: instrument IDs from the venue config the
unit points at, or ``"all"`` to record every market that config defines.
Generation writes each list to its own JSON file,
``{"instruments": [...]}``, and the unit points the recorder at it through
``MARKET_DATA_RECORDED_INSTRUMENTS``; a unit recording everything sets the
variable to ``all`` and has no file. The recorder refuses to start without
the variable, so the choice is always explicit and local to the host.
"""

from __future__ import annotations

import json
from pathlib import Path, PurePosixPath
from typing import Any

from algo_trading.market_data._metadata_check_common import CheckError
from algo_trading.market_data.instrument_metadata_check import instrument_id, read_json

RECORDED_INSTRUMENTS_ENV = "MARKET_DATA_RECORDED_INSTRUMENTS"
ALL_INSTRUMENTS = "all"
DEFAULT_RECORDED_INSTRUMENTS_DIR = "/etc/algo-mm/recorded-instruments"
# Where generation writes the files, relative to the bundle.
BUNDLE_DIR = "etc/recorded-instruments"


def parse_instruments(name: str, value: Any) -> tuple[str, ...]:
    """A recorder entry's ``instruments``: ``("all",)`` or instrument IDs."""
    if value is None:
        raise ValueError(
            f"recorder {name}: instruments is required; list the instrument IDs "
            f'to record, such as ["KURU2.MONUSDC"], or set it to "{ALL_INSTRUMENTS}"'
        )
    if value == ALL_INSTRUMENTS:
        return (ALL_INSTRUMENTS,)
    if not isinstance(value, list) or not value:
        raise ValueError(
            f'recorder {name}: instruments must be "{ALL_INSTRUMENTS}" or a '
            "non-empty list of instrument IDs"
        )
    instruments: list[str] = []
    for item in value:
        if (
            not isinstance(item, str)
            or "." not in item
            or "," in item
            or item != item.strip()
            or not item.strip()
        ):
            raise ValueError(f"recorder {name}: invalid instrument ID {item!r}")
        if item in instruments:
            raise ValueError(f"recorder {name}: instrument {item} is listed twice")
        instruments.append(item)
    return tuple(instruments)


def records_all(instruments: tuple[str, ...]) -> bool:
    return instruments == (ALL_INSTRUMENTS,)


def file_name(service_name: str) -> str:
    return f"{service_name}.json"


def env_value(installed_dir: str, service_name: str, instruments: tuple[str, ...]) -> str:
    """``all``, or where the unit's recorded instruments file is installed."""
    if records_all(instruments):
        return ALL_INSTRUMENTS
    return str(PurePosixPath(installed_dir) / file_name(service_name))


def file_contents(instruments: tuple[str, ...]) -> str:
    return json.dumps({"instruments": list(instruments)}, indent=2) + "\n"


def validate_instruments(
    name: str,
    instruments: tuple[str, ...],
    config_path: Path,
    category: str | None,
) -> list[str]:
    """Errors for listed instruments the unit's venue config does not define.

    ``category`` is ``spot`` or ``perp`` for a recorder that records one
    category per unit; an instrument of the other category is an error there
    too, since that unit would never record it.
    """
    if records_all(instruments):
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
