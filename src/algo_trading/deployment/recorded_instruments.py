"""The instruments each recorder unit records.

Each recorder entry in the production services config lists its recorded
instruments under ``instruments``. There is no "everything": every unit lists
what it records. Generation writes each list to the unit's own JSON file,
``{"instruments": [...]}``, and the unit points the recorder at it through
``MARKET_DATA_RECORDED_INSTRUMENTS``. The recorder refuses to start without
it, so the choice is always explicit and local to the host.

Most recorders list instrument IDs their checked-in venue config defines. A
recorder that resolves its own market definitions lists the venue's native
IDs instead: Hyperliquid takes ``{"coin": "xyz:ANT"}``, and names the market
itself.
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

# Recorders that resolve their own markets, and the one key each entry has.
NATIVE_ID_RECORDERS = {"hyperliquid_recorder": "coin"}


def parse_instruments(name: str, binary: str, value: Any) -> tuple[Any, ...]:
    """A recorder entry's ``instruments``: instrument IDs, or for a recorder
    in ``NATIVE_ID_RECORDERS``, objects naming the venue's own IDs."""
    native_key = NATIVE_ID_RECORDERS.get(binary)
    example = f'[{{"{native_key}": "..."}}]' if native_key else '["KURU2.MONUSDC"]'
    if not isinstance(value, list) or not value:
        raise ValueError(
            f"recorder {name}: instruments is required and must be a non-empty list, "
            f"such as {example}; there is no all"
        )
    instruments: list[Any] = []
    for item in value:
        if native_key is not None:
            native_id = item.get(native_key) if isinstance(item, dict) else None
            if (
                set(item if isinstance(item, dict) else ()) != {native_key}
                or not isinstance(native_id, str)
                or not native_id
                or native_id != native_id.strip()
            ):
                raise ValueError(
                    f"recorder {name}: invalid instrument {item!r}; {binary} takes "
                    f'{{"{native_key}": "..."}} entries'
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
