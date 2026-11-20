# Market Definitions

How a recorder learns what it records, names it, and leaves enough in each
segment that any installation can read it without a checked-in config entry.

## Contents

- [The contract](#the-contract)
- [Naming](#naming)
- [Where each piece lives](#where-each-piece-lives)
- [Older segments](#older-segments)
- [Quantity units](#quantity-units)
- [Adding a venue](#adding-a-venue)

## The contract

1. **The host lists native IDs.** Each recorder unit's recorded instruments
   file (`MARKET_DATA_RECORDED_INSTRUMENTS`, from `instruments` in the
   production services config) lists markets in the venue's own terms:
   `{"coin": "xyz:ANT"}` on Hyperliquid, a market address on chain. Never an
   instrument ID, and never precisions or decimals.
2. **The recorder resolves a definition.** At startup, and whenever the file
   changes, it looks each market up on the venue (an info API, a contract
   call) and refuses to start on one the venue does not list.
3. **Code names it.** The instrument ID comes from a naming rule checked in
   with the venue's resolver, so every installation sharing a bucket agrees
   on names. A host never configures one.
4. **Every segment carries it.** The recorder writes the definition as JSON
   into each segment's Avro header under `market_definition`. It is repeated
   in every segment on purpose: each segment reads on its own, and a change
   such as a new tick size is recorded where it happened.
5. **Readers use the segment.** Replay finds an instrument's partition from
   those headers (`replay::recorded_markets`), and the segment catalog names a
   partition from them (`catalog.header_symbol`), so a market any
   installation recorded replays and registers without a commit.

Every definition has `schema_version` and `instrument` (the full instrument
ID). The rest is the venue's, with `deny_unknown_fields`, and at least what
reading the recording needs: the native ID, kind (spot or perp), base and
quote, and the venue's price and size units.

## Naming

An instrument ID is `VENUE.SYMBOL`; the symbol is everything after the first
dot. A rule must:

- reproduce every name already recorded, pinned by a test that runs every
  entry of the venue's checked-in config through it. Where it cannot, rename
  the market in the checked-in config too, so its older segments move with
  it, and say so in the PR: the segment index needs those rows re-registered;
- give two markets the same name never: the resolver refuses a duplicate;
- use only uppercase ASCII letters and digits, plus a dot where a venue has
  namespaces within it (a Hyperliquid builder dex: `HYPERLIQUID.XYZ.TSLAUSDCP`).

## Where each piece lives

| Piece | Location |
| --- | --- |
| Resolver, definition type, naming rule | `crates/venues/src/<venue>` (shared with order entry) |
| Reading the recorded instruments file | `recorded_instruments::load_recorded` |
| Writing the header | the recorder's writer metadata |
| Replay lookup | `replay::recorded_markets::recorded_partition` |
| Catalog lookup | `header_symbol` in `src/algo_trading/market_data/catalog.py` |
| Deployment shape check | `NATIVE_ID_RECORDERS` in `src/algo_trading/deployment/recorded_instruments.py` |

Hyperliquid is the reference implementation: `crates/venues/src/hyperliquid.rs`
and `crates/market_data/src/hyperliquid.rs`.

Venues that resolve their own markets, and the entry each lists:

| Venue | Entry |
| --- | --- |
| Hyperliquid | `{"coin": "xyz:ANT"}` |
| Binance | `{"category": "spot" \| "perp", "symbol": "BTCUSDT"}` |
| Bybit | `{"category": "spot" \| "linear", "symbol": "BTCUSDT"}` |
| OKX | `{"inst_id": "BTC-USDT-SWAP"}` |
| Coinbase | `{"product_id": "MON-USD"}` |
| Kraken | `{"pair": "BTC/USD"}` |
| Lighter | `{"market_index": 91}` |
| Databento | `{"raw_symbol": "SPY"}`, within `DATABENTO_DATASET` |
| HelloTrade | `{"native_id": "BTC"}` |
| KURU2 | `{"market_address": "0x..."}` |
| Crystal | `{"market_address": "0x..."}` |
| Perpl | `{"market_id": 31}` |
| Drake | `{"market_id": 4}` |

The on-chain venues (KURU2, Crystal, Perpl, Drake) resolve from contract
views. Their resolvers share `evm::market_definition` in `crates/venues`
(view calls, tokens, name parts), the shared engine writes the header from
`MarketKey::definition`, and `onchain::resolve` decides the block: the latest
when following the chain, `START_BLOCK` for a bounded backfill, or
`END_BLOCK` for a market deployed inside the range. Drake is the one venue
whose chain state does not name a market's asset, so the asset per market ID
is kept in `ASSETS` in `crates/venues/src/drake.rs`.

## Older segments

Segments recorded before a venue resolved its own markets have no
`market_definition`. Replay and the catalog read the venue's checked-in config
first, and it stays for them; it no longer grows. A venue's recorder no longer
reads it.

## Quantity units

Replay and the live stream scale quantities to base units by the
instrument's quantity multiplier. A venue whose quantities are always in base
units is listed in `BASE_UNIT_VENUES` (`instrument_metadata.rs`) and needs no
`instrument-metadata.json` entry per instrument: Hyperliquid, Binance, and
Bybit, whose resolvers refuse their contract-sized kinds of market. A venue
with contract sizes (OKX perps) keeps its entries there, checked against the
venue by `instrument_metadata_check`; its definition also carries the
contract value, which replay falls back to for a swap without an entry. Live
consumers read only `instrument-metadata.json`.

## Adding a venue

Follow the Hyperliquid pattern above, and the
[adding a market data source](../../skills/adding-a-market-data-source/SKILL.md)
skill. Test the resolver against trimmed real responses, pin every existing
name, and run the recorder end to end against fakes: a segment carries the
definition, and a market outside the checked-in config replays and catalogs.
