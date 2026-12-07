# PassiveOFIImpulse

Packet-local [impulse](../concepts/signals.md#impulses) Signal that measures
near-touch passive order-flow imbalance (net additions minus cancellations on
bids vs. asks within `band_bps` of the top of book).

- **Feed subscription:** book and trade updates for `instrument`
- **Impulse:** yes (resets to `0.0` during after-packet cleanup)

## Parameters

| Parameter | Type | Default | Constraints |
| --- | --- | --- | --- |
| `instrument` | `str` | required | Canonical instrument ID |
| `band_bps` | `float` | `10.0` | `>= 0` (`0` restricts to the inside level only) |
| `unit` | `str` | `"base"` | `"base"` or `"notional"` |
| `component` | `str` | `"net"` | `"net"`, `"add"`, `"cancel"`, `"bid"`, or `"ask"` |
| `passive_only` | `bool` | `true` | When `true`, subtracts same-packet trade quantities from near-touch book decreases |
| `decay_bps` | `float \| None` | `None` | Optional `> 0`; exponential distance decay `exp(-dist_bps / decay_bps)` from the inside level |

## Behavior And Validity

Snapshots the visible order book inside `band_bps` of the best bid/ask at the
start of each packet and compares it against the end-of-packet book:

- Bid quantity increases and ask quantity decreases contribute positively; bid
  quantity decreases and ask quantity increases contribute negatively.
- When `passive_only` is `true`, quantities matched by trades in the same packet
  are attributed to aggressive fills rather than passive cancellations.
- `component` selects either the signed total (`"net"`), passive additions
  (`"add"`), passive cancellations (`"cancel"`), or one side (`"bid"`, `"ask"`).
- `unit="notional"` weights each level's delta by its price; `decay_bps` weights
  each level by `exp(-dist_bps / decay_bps)`.

**Reset and validity:**

- Invalid until the first valid book snapshot is observed (seeding the baseline
  book without emitting a spurious delta), and invalid across feed resets or
  empty/crossed books.
- Otherwise emits the packet's passive OFI delta and resets to `0.0` during
  after-packet cleanup.

## Python Usage

```python
from algo_trading.signals import PassiveOFIImpulse, VolumeClockedEMA

ofi = PassiveOFIImpulse(
    "BINANCE_PERP.ETHUSDT",
    band_bps=10.0,
    unit="notional",
    component="net",
    passive_only=True,
)
```

## FitSignal

See [Fit Signals](fit-signals.md) for what a `FitSignal` is and how it adds
fitting metadata and a stable feature name.

`PassiveOFIImpulse` has no built-in `FitSignal` wrapper yet.

## Related Signals

- [`BookField`](book-field.md): exposes individual aggregate book level prices
  and quantities.
- [`TradePacketAccumulatorImpulse`](trade-packet-accumulator-impulse.md):
  measures aggressive trade flow per packet.
- [`EMA`](ema.md): smooths impulse streams across packets.
