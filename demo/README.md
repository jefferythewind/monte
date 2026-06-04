# Hackathon demo — MON market maker

Single-page web UI showing **Coinbase ETH-USD level2** (live, public ws) next to a **simulated Kuru MON-USDC orderbook**, with paper quotes from the strategy highlighted in Monad Purple on the Kuru side.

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
| Coinbase book     | Real. `wss://ws-feed.exchange.coinbase.com` · `level2_batch` · ETH-USD |
| Kuru book         | Simulated locally — random-walk mid around 0.02100, 14 levels per side |
| Paper quotes      | Local strategy: step one tick inside Kuru top-of-book, fixed-ish size |
| Strategy code path| Mirrors `feed → valuation → strategy` actor wiring in the workspace; nothing is submitted onchain |

The production codepaths for both the Kuru feed reconstruction (from Monad onchain logs) and the strategy actors live in `crates/kuru`, `crates/feed`, and `crates/strategy`. For the demo we keep the surface light and fake the parts that would require running the full bot.
