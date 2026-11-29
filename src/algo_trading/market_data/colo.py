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

from pathlib import Path

# Falkenstein (Hetzner fsn1) and Tokyo (AWS ap-northeast-1).
COLOS = ("fal", "tok")

# Where a host keeps market data and manifests by default; each colo's tree
# is under these.
DEFAULT_MARKET_DATA_BASE = "/data/market_data"
DEFAULT_CATALOG_BASE = "/data/algo-mm-catalog"

DATA_PREFIX = "market-data/v1"
CATALOG_PREFIX = "catalog/v1"


def require_colo(value: object) -> str:
    """Return ``value`` if it names a known colo, else raise ``ValueError``."""
    if not isinstance(value, str) or value not in COLOS:
        raise ValueError(f"colo must be one of {', '.join(COLOS)}, not {value!r}")
    return value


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
