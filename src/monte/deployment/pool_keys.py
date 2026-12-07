"""Uniswap v4 pool IDs, to check a recorded instruments entry before deploying.

A v4 pool's ID is the Keccak-256 hash of its ABI-encoded key (currency0,
currency1, fee, tick spacing, hooks). A univ4_recorder entry lists both, and
the recorder refuses a key that does not hash to its ID; checking here refuses
it before a deploy, rather than when the recorder starts.

Keccak-256 is Ethereum's hash: SHA-3's permutation with the original padding,
so ``hashlib.sha3_256`` gives a different answer. This is the reference
algorithm, written out; it hashes a few hundred bytes per entry, so speed does
not matter.
"""

from __future__ import annotations

_ROUND_CONSTANTS = (
    0x0000000000000001, 0x0000000000008082, 0x800000000000808A, 0x8000000080008000,
    0x000000000000808B, 0x0000000080000001, 0x8000000080008081, 0x8000000000008009,
    0x000000000000008A, 0x0000000000000088, 0x0000000080008009, 0x000000008000000A,
    0x000000008000808B, 0x800000000000008B, 0x8000000000008089, 0x8000000000008003,
    0x8000000000008002, 0x8000000000000080, 0x000000000000800A, 0x800000008000000A,
    0x8000000080008081, 0x8000000000008080, 0x0000000080000001, 0x8000000080008008,
)
# Rotation of lane (x, y), by x then y.
_ROTATIONS = (
    (0, 36, 3, 41, 18),
    (1, 44, 10, 45, 2),
    (62, 6, 43, 15, 61),
    (28, 55, 25, 21, 56),
    (27, 20, 39, 8, 14),
)
_MASK = (1 << 64) - 1
_RATE = 136  # bytes absorbed per permutation, for a 256-bit output


def _rotate(lane: int, bits: int) -> int:
    return ((lane << bits) | (lane >> (64 - bits))) & _MASK if bits else lane


def _permute(state: list[list[int]]) -> list[list[int]]:
    for constant in _ROUND_CONSTANTS:
        columns = [state[x][0] ^ state[x][1] ^ state[x][2] ^ state[x][3] ^ state[x][4] for x in range(5)]
        mix = [columns[(x - 1) % 5] ^ _rotate(columns[(x + 1) % 5], 1) for x in range(5)]
        state = [[state[x][y] ^ mix[x] for y in range(5)] for x in range(5)]
        moved = [[0] * 5 for _ in range(5)]
        for x in range(5):
            for y in range(5):
                moved[y][(2 * x + 3 * y) % 5] = _rotate(state[x][y], _ROTATIONS[x][y])
        state = [
            [moved[x][y] ^ (~moved[(x + 1) % 5][y] & moved[(x + 2) % 5][y]) for y in range(5)]
            for x in range(5)
        ]
        state[0][0] ^= constant
    return state


def keccak256(data: bytes) -> bytes:
    padded = bytearray(data) + b"\x01"
    padded += b"\x00" * (-len(padded) % _RATE)
    padded[-1] |= 0x80
    state = [[0] * 5 for _ in range(5)]
    for start in range(0, len(padded), _RATE):
        block = padded[start:start + _RATE]
        for index in range(_RATE // 8):
            x, y = index % 5, index // 5
            state[x][y] ^= int.from_bytes(block[8 * index:8 * index + 8], "little")
        state = _permute(state)
    return b"".join(state[index % 5][index // 5].to_bytes(8, "little") for index in range(4))


def _address_word(value: str) -> bytes:
    body = value[2:] if value.startswith("0x") else value
    if len(body) != 40:
        raise ValueError(f"{value!r} is not an address")
    return bytes(12) + bytes.fromhex(body)


def univ4_pool_id(
    *, currency0: str, currency1: str, fee: int, tick_spacing: int, hooks: str
) -> str:
    """The pool ID of a v4 pool key, as lowercase ``0x`` hex."""
    encoded = (
        _address_word(currency0)
        + _address_word(currency1)
        + fee.to_bytes(32, "big")
        + (tick_spacing % (1 << 256)).to_bytes(32, "big")
        + _address_word(hooks)
    )
    return "0x" + keccak256(encoded).hex()
