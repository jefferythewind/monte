# Instrument metadata

The per-instrument quantity multipliers in
`crates/market_data/config/instrument-metadata.json`: what they mean, the
current values, and how to check and change them.

```json
{
  "schema_version": 1,
  "instruments": {
    "OKX.XAUUSDTP": { "quantity_multiplier": 0.001 }
  }
}
```

## Rules

- One entry per instrument ID (`VENUE.SYMBOL`). Add one when adding a market
  to a venue config; keep delisted instruments so their archives still
  replay.
- Unknown instruments and nonpositive multipliers fail explicitly, except on
  venues whose quantities are always base units (Hyperliquid, Binance spot and
  USD-M perpetuals, Bybit spot and linear perpetuals: `BASE_UNIT_VENUES` in
  `instrument_metadata.rs`), which need no entry.
- An OKX swap without an entry replays scaled by the contract value in its
  segments' `market_definition` header. Live consumers have no such
  fallback: a strategy reading a new OKX swap off the live stream needs its
  entry here (or an `INSTRUMENT_METADATA_PATH` override); without one it drops
  every envelope of that feed as unparseable, and the feed never becomes
  valid.
- One value applies to all history. A contract change would need an
  effective-dated schema and a book-state conversion at the boundary; neither
  is implemented.
- `quantity_multiplier` converts the adapter's **decoded venue quantity** into
  underlying units. Apply it after integer/decimal decoding, not to the wire
  integer. Prices are unchanged, so quote notional is
  `decoded_quantity * quantity_multiplier * price`.
- Wire encodings (Perpl's `size_decimals`, Drake's `size_scale`, and others)
  stay in their venue configs; this factor does not replace them.

## Catalog values

The catalog covers configured spot, perpetual, and equity instruments,
including the Crystal example config.

- Every non-OKX entry, and OKX spot, uses 1, preserving existing adapters'
  underlying/share units. These encode the current adapter convention, not an
  independent audit of every venue's contract specification.
- Lighter's [order-book metadata API](https://mainnet.zklighter.elliot.ai/api/v1/orderBookDetails)
  also reported multiplier 1 for all five configured perp markets on
  2026-09-24.
- OKX linear swaps use these contract values, checked against
  [OKX's public instruments API](https://www.okx.com/api/v5/public/instruments?instType=SWAP)
  on 2026-09-24:

| Underlying | Units per contract |
| --- | ---: |
| BTC | 0.01 |
| ETH | 0.1 |
| HYPE | 0.1 |
| MON | 10 |
| SOL | 1 |
| XAU | 0.001 |

These are linear-contract conversions. An inverse contract needs its
price-dependent conversion, not a constant base multiplier.

## Check values

The checker compares configured values with venue APIs where supported. It
does not edit the catalog.

```sh
PYTHONPATH=src python3 scripts/market_data/check_instrument_metadata.py --exchanges OKX LIGHTER
```

- Omit `--exchanges` to check all configured markets.
- `OK`: the API agrees with the catalog.
- `FIXED`: a fixed unit convention was used without an API check.
  `--require-api` rejects these.
- `CHANGED`: the observed multiplier differs.
- `ERROR`: the check could not complete.

## Application

- Replay and live NATS consumers apply the same conversion to snapshots,
  level deltas, order quantities, and trades. Venue-specific decoded quantity
  fields and notionals are converted too; raw fields, prices, and identifiers
  are kept.
- Segments (Avro) and NATS publisher envelopes keep decoded venue units, so
  existing archives work without rewriting and nothing is converted twice.
- Replay resolves the multiplier once per instrument load; a multiplier of 1
  passes packets through untouched.
- The catalog is embedded in the binaries: rebuild to pick up edits, or set
  `INSTRUMENT_METADATA_PATH` to a full replacement JSON file before starting a
  process. It is loaded once per process, so changing an override needs a
  restart. No API access is needed during replay or live consumption.

## Recompute derived data

When a multiplier changes:

- Recompute statistics that used the old value: volume, buy/sell notionals,
  and notional-depth spreads. Trade counts and prices do not change. Stats
  already in a deployed database are not updated automatically.
- Refit valuation configs with absolute size or notional thresholds on OKX
  swaps (for example `scripts/research/kuru_xaut0usdc/`).
