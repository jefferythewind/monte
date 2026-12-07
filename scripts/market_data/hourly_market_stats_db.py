#!/usr/bin/env python3
from __future__ import annotations

import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SRC = ROOT / "src"
sys.path.insert(0, str(SRC))

from monte.market_stats.hourly_market_stats_db import main


if __name__ == "__main__":
    raise SystemExit(main())
