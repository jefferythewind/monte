from __future__ import annotations

from monte.signal_sampling import build_signal_viewer
from monte.signals import PriceForSize


instr = "KURU2.MONUSDC"
signal = PriceForSize(instr, target_qty=10000, metric="mean")

starttime = "2026-11-03 01:00:00Z"
endtime = "2026-11-03 01:01:00Z"
build_signal_viewer(instr, [signal], starttime, endtime)
