# Hackathon demo — MON market maker

Single-page web UI showing **Coinbase MON-USD** and **Kuru MON-USDC** as a single unified orderbook indexed on a shared price ladder. Coinbase depth grows toward the center from the left, Kuru depth grows toward the center from the right. Paper quotes derived from Coinbase mid ± 5 bps are highlighted in Monad Purple on the Kuru side, with SVG elbow connectors drawn from the Coinbase mid line into each quote.

This directory is intentionally isolated from the rest of the workspace — no Rust changes, no new crate deps, no backend.

## Run

Anything that serves the file works. Examples:

```bash
# from the repo root
python3 -m http.server 8000 --directory demo
# then open http://localhost:8000/index.html
```

Or open `demo/index.html` directly in a browser (modern browsers allow `wss://` from `file://`).

## What's real vs. simulated

| Surface           | Source                                                |
|-------------------|-------------------------------------------------------|
| Coinbase book     | Real. `wss://ws-feed.exchange.coinbase.com` · `level2_batch` · `MON-USD` |
| Kuru book         | Real. `wss://ws.kuru.io/ws` · `orderbook` channel · market `0x065c9d28e428a0db40191a54d33d5b7c71a9c394` (MON-USDC). Server emits the full updated book on every onchain event (OrderCreated / OrderCancelled / Trade). |
| Paper quotes      | Local strategy: `bid = cbMid · (1 − 5/10 000)`, `ask = cbMid · (1 + 5/10 000)`, ~10k MON size. Coinbase is the only fair-value input. |
| Connector visuals | SVG overlay: a dashed line marks the Coinbase mid across the panel, two elbow paths fan out from the mid to the paper bid and ask rows on the Kuru side, with ±5 bps labelled. |
| Strategy code path| Same intent as the in-repo `valuation` + `strategy` actors (Coinbase fair value → symmetric quoter); the JS implementation is intentionally minimal. Nothing is signed or submitted onchain. |

Production code paths for the Kuru feed (Binance-style ws + onchain reconstruction) and the strategy actors live in `crates/kuru`, `crates/feed`, and `crates/strategy`. This page is a stripped JS port that talks to the same Kuru ws endpoint the Rust client uses.

## Units

Kuru ws sends prices as `raw / 1e18` (USDC per MON) and sizes as `raw / 1e10` (MON). Coinbase sends prices in USD and sizes in MON natively.
