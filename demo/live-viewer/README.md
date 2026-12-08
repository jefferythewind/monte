# Interactive LiveViewer Demo

A static, browser-based replay of this repository's production **LiveViewer** UI (`crates/live_viewer/src/ui/`), running a continuous 15-second loop of real market data across 6 representative instruments alongside 6 simulated strategies trading them:

- `BINANCE.BTCUSDTP`
- `BINANCE.ETHUSDT`
- `COINBASE.SOLUSDT`
- `HYPERLIQUID.HYPEUSDCP`
- `LIGHTER.MONUSDCP`
- `OKX.ZECUSDTP`

All 6 ladders open automatically on load, with live order-book updates, market trades, resting strategy quotes, fills, fluctuating PnL and positions, markouts, strategy charts, and live logs.

## Run Locally

From the repository root:

```sh
python3 -m http.server 8000 --directory demo/live-viewer
```

Open `http://localhost:8000/`.

## Regenerate

To rebuild `demo/live-viewer/index.html` from the latest LiveViewer UI sources:

```sh
node scripts/build_live_viewer_demo.mjs
```

To re-run the 6-strategy simulation over the existing market data:

```sh
node scripts/build_live_viewer_demo.mjs --resim
```

To capture a fresh 15-second live market-data slice from all 6 exchanges and regenerate both `data.json` and `index.html`:

```sh
node scripts/build_live_viewer_demo.mjs --capture
```
