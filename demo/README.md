# Hackathon demo — MON market maker

Single-page web UI showing **Coinbase MON-USD level2** next to the **live Kuru MON-USDC orderbook**, with paper quotes from the strategy highlighted in Monad Purple on the Kuru side.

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
| Paper quotes      | Local strategy: step a quarter-spread inside Kuru top-of-book, ~10k MON size |
| Strategy code path| Mirrors `feed → valuation → strategy` actor wiring in the workspace; nothing is signed or submitted onchain |

Production code paths for the Kuru feed (Binance-style ws + onchain reconstruction) and the strategy actors live in `crates/kuru`, `crates/feed`, and `crates/strategy`. This page is a stripped JS port that talks to the same Kuru ws endpoint the Rust client uses.

## Units

Kuru ws sends prices as `raw / 1e18` (USDC per MON) and sizes as `raw / 1e10` (MON). Coinbase sends prices in USD and sizes in MON natively.
