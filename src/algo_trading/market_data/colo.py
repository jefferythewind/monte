"""Colos: the sites that record market data, and where each keeps it.

A colo's recordings are a separate copy of every market it records, so each
colo has its own tree everywhere one is stored:

- in object storage, ``{colo}/market-data/v1`` (segments) and
  ``{colo}/catalog/v1`` (manifests);
- on a host's disk, ``{base}/{colo}`` under the configured market data root
  and catalog root, whether the host recorded the data or fetched it.

The segment index records each segment's colo, so coverage, manifest export,
and replay read one colo at a time and never mix two copies of a market.
"""

from __future__ import annotations

import csv
import re
from pathlib import Path

# An installation names its own colos, one per location it runs servers in:
# ideally three letters, such as `fal` (Falkenstein) or `tok` (Tokyo). The
# name is a path component and a SQL literal, so it is kept to lowercase
# letters and digits.
COLO_NAME = re.compile(r"[a-z][a-z0-9]{1,15}")

# The installation's colos file has one row per colo: `colo_abbrev,description`.
# It is `deploy/colos.csv` in the control repo (see
# `algo_trading.deployment.control_repo`; `control-repo-example/deploy/colos.csv`
# shows the format), read where a deployment is planned; hosts check only the name.
COLOS_HEADER = ["colo_abbrev", "description"]

# Where a host keeps market data and manifests by default; each colo's tree
# is under these.
DEFAULT_MARKET_DATA_BASE = "/data/market_data"
DEFAULT_CATALOG_BASE = "/data/algo-mm-catalog"

DATA_PREFIX = "market-data/v1"
CATALOG_PREFIX = "catalog/v1"


def require_colo(value: object) -> str:
    """Return ``value`` if it is a valid colo name, else raise ``ValueError``."""
    if not isinstance(value, str) or not COLO_NAME.fullmatch(value):
        raise ValueError(
            "colo must be 2 to 16 lowercase letters or digits, starting with a "
            f"letter, such as 'fal', not {value!r}"
        )
    return value


def read_colos(path: str | Path) -> dict[str, str]:
    """The colos ``path`` lists, abbreviation to description."""
    path = Path(path)
    if not path.exists():
        raise ValueError(
            f"{path} is missing: list a colo for each location you run servers in, "
            "in the format of algo-trading's control-repo-example/deploy/colos.csv"
        )
    with path.open(newline="", encoding="utf-8") as handle:
        rows = list(csv.reader(handle))
    if not rows or [cell.strip() for cell in rows[0]] != COLOS_HEADER:
        raise ValueError(f"{path} must start with the header {','.join(COLOS_HEADER)}")
    colos: dict[str, str] = {}
    for number, row in enumerate(rows[1:], start=2):
        if not any(cell.strip() for cell in row):
            continue
        if len(row) != 2:
            raise ValueError(f"{path}:{number}: expected colo_abbrev,description")
        abbrev, description = row[0].strip(), row[1].strip()
        try:
            require_colo(abbrev)
        except ValueError as error:
            raise ValueError(f"{path}:{number}: {error}") from None
        if abbrev in colos:
            raise ValueError(f"{path}:{number}: colo {abbrev!r} is listed twice")
        colos[abbrev] = description
    if not colos:
        raise ValueError(f"{path} lists no colos")
    return colos


def require_listed_colo(colo: object, path: str | Path) -> str:
    """Return ``colo`` if ``path`` lists it, else raise ``ValueError``."""
    colos = read_colos(path)
    if colo not in colos:
        raise ValueError(
            f"colo {colo!r} is not in {path}, which lists {', '.join(colos)}; "
            "add a row for it"
        )
    return str(colo)


def data_prefix(colo: str) -> str:
    """The object-storage prefix of ``colo``'s segments."""
    return f"{require_colo(colo)}/{DATA_PREFIX}"


def catalog_prefix(colo: str) -> str:
    """The object-storage prefix of ``colo``'s manifests."""
    return f"{require_colo(colo)}/{CATALOG_PREFIX}"


def colo_root(base: str | Path, colo: str) -> Path:
    """``colo``'s local tree under a market data or catalog root."""
    return Path(base) / require_colo(colo)


def sibling_catalog_root(market_data_root: str | Path, colo: str) -> Path:
    """The catalog tree beside a colo's market data tree:
    ``{base}/market_data/{colo}`` -> ``{base}/algo-mm-catalog/{colo}``."""
    return colo_root(Path(market_data_root).parent.parent / "algo-mm-catalog", colo)
