from __future__ import annotations

from collections.abc import Sequence

from monte.fit_signals.trade_price import (
    EventWeightedEMATradePriceFitSignal,
    VolumeClockedEMATradePriceFitSignal,
)

from ._validation import positive_number_sequence


def get_event_weighted_ema_trade_price_signals(
    instrument: str,
    lengths: Sequence[int | float] = (5,),
) -> list[EventWeightedEMATradePriceFitSignal]:
    """Return event-clocked, quantity-weighted trade-price EMA fit signals."""
    positive_number_sequence("lengths", lengths)
    return [
        EventWeightedEMATradePriceFitSignal(instrument=instrument, length=length)
        for length in lengths
    ]


def get_volume_clocked_ema_trade_price_signals(
    instrument: str,
    half_lives: Sequence[int | float] = (1000,),
) -> list[VolumeClockedEMATradePriceFitSignal]:
    """Return volume-clocked trade-price EMA fit signals."""
    positive_number_sequence("half_lives", half_lives)
    return [
        VolumeClockedEMATradePriceFitSignal(
            instrument=instrument,
            half_life=half_life,
        )
        for half_life in half_lives
    ]
