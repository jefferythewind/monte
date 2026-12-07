from __future__ import annotations

from collections.abc import Sequence


def positive_number_sequence(
    name: str,
    values: Sequence[int | float],
) -> Sequence[int | float]:
    if (
        isinstance(values, str | bytes | bytearray)
        or not isinstance(values, Sequence)
        or len(values) == 0
    ):
        raise ValueError(f"{name} must be a non-empty sequence of positive numbers; got {values}")
    for value in values:
        validate_positive_number(name, value)
    return values


def positive_number_list(
    name: str,
    values: Sequence[int | float],
) -> Sequence[int | float]:
    return positive_number_sequence(name, values)


def validate_number(name: str, value: int | float) -> None:
    if not isinstance(value, int | float) or isinstance(value, bool):
        raise ValueError(f"{name} must be a number; got {value}")


def validate_positive_number(name: str, value: int | float) -> None:
    validate_number(name, value)
    if value <= 0:
        raise ValueError(f"{name} must be a positive number; got {value}")
