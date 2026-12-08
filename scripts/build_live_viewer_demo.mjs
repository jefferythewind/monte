#!/usr/bin/env node
/**
 * Build the static interactive LiveViewer demo in `demo/live-viewer/`.
 *
 * Assembles `demo/live-viewer/index.html` directly from the production Rust
 * LiveViewer UI sources (`crates/live_viewer/src/ui/*` and
 * `apps/live-viewer/market-filters.*`) plus an in-browser EventSource/fetch
 * replay shim, and generates `demo/live-viewer/data.json` with 15 seconds of
 * real market data across 6 representative instruments and 6 simulated
 * strategies trading them.
 *
 * Usage:
 *   node scripts/build_live_viewer_demo.mjs              # rebuild HTML from UI sources (and keep data.json)
 *   node scripts/build_live_viewer_demo.mjs --resim      # re-simulate strategies over existing data.json + rebuild HTML
 *   node scripts/build_live_viewer_demo.mjs --capture    # capture fresh 15s live market data + simulate + rebuild HTML
 */

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "..");
const UI_DIR = path.join(REPO_ROOT, "crates/live_viewer/src/ui");
const SHARED_DIR = path.join(REPO_ROOT, "apps/live-viewer");
const OUT_DIR = path.join(REPO_ROOT, "demo/live-viewer");

const INSTRUMENTS = [
  "BINANCE.BTCUSDTP",
  "BINANCE.ETHUSDT",
  "COINBASE.SOLUSDT",
  "HYPERLIQUID.HYPEUSDCP",
  "LIGHTER.MONUSDCP",
  "OKX.ZECUSDTP",
];

const DEPTH = 15;
const DURATION_MS = 15000;
const TICK_MS = 200; // 5 Hz, matching LiveViewer's snapshot rate
const TOTAL_FRAMES = Math.round(DURATION_MS / TICK_MS); // 75 frames
const WARMUP_MS = 3500;

const STRATEGY_SPECS = [
  {
    strategy_id: "Strategy:btc_perp_mm",
    prod_strategy_id: 1,
    instrument: "BINANCE.BTCUSDTP",
    exchange: "BINANCE",
    mode: "Normal",
    initial_pnl: 18420.5,
    high_water_mark: 18610.0,
    drawdown_reduce: 2500,
    drawdown_shutdown: 5000,
    initial_pos: 0.185,
    quote_size: 0.045,
    fill_size: 0.018,
    tick_size: 0.1,
    initial_fills: 312,
    initial_submits: 4820,
    initial_cancels: 4504,
    initial_rejects: 2,
    initial_cancel_rejects: 14,
    initial_volume: 1_942_500,
    fee_bps: -0.5, // maker rebate
    alpha_phase: 0.3,
    alpha_bps: 0.65,
    fill_frames: [7, 19, 34, 48, 61, 70],
    markout_base: [185.4, 240.2, 312.8, 398.5, 462.1, 520.9],
  },
  {
    strategy_id: "Strategy:eth_spot_mm",
    prod_strategy_id: 2,
    instrument: "BINANCE.ETHUSDT",
    exchange: "BINANCE",
    mode: "Normal",
    initial_pnl: 11250.25,
    high_water_mark: 11420.0,
    drawdown_reduce: 2000,
    drawdown_shutdown: 4000,
    initial_pos: -4.8,
    quote_size: 1.4,
    fill_size: 0.55,
    tick_size: 0.01,
    initial_fills: 248,
    initial_submits: 3690,
    initial_cancels: 3438,
    initial_rejects: 1,
    initial_cancel_rejects: 9,
    initial_volume: 1_128_400,
    fee_bps: 0.0,
    alpha_phase: 1.4,
    alpha_bps: 0.85,
    fill_frames: [11, 25, 42, 57, 68],
    markout_base: [94.1, 132.6, 178.4, 219.0, 268.5, 310.2],
  },
  {
    strategy_id: "Strategy:sol_spot_mm",
    prod_strategy_id: 3,
    instrument: "COINBASE.SOLUSDT",
    exchange: "COINBASE",
    mode: "Normal",
    initial_pnl: 4680.8,
    high_water_mark: 4815.0,
    drawdown_reduce: 1500,
    drawdown_shutdown: 3000,
    initial_pos: 145.0,
    quote_size: 28.0,
    fill_size: 12.5,
    tick_size: 0.01,
    initial_fills: 164,
    initial_submits: 2140,
    initial_cancels: 1972,
    initial_rejects: 0,
    initial_cancel_rejects: 6,
    initial_volume: 486_200,
    fee_bps: 0.5,
    alpha_phase: 2.5,
    alpha_bps: 1.1,
    fill_frames: [14, 31, 52, 66],
    markout_base: [38.2, 54.0, 72.5, 96.8, 118.4, 142.0],
  },
  {
    strategy_id: "Strategy:hype_perp_mm",
    prod_strategy_id: 4,
    instrument: "HYPERLIQUID.HYPEUSDCP",
    exchange: "HYPERLIQUID",
    mode: "Normal",
    initial_pnl: 2190.4,
    high_water_mark: 2340.0,
    drawdown_reduce: 1200,
    drawdown_shutdown: 2500,
    initial_pos: -310.0,
    quote_size: 42.0,
    fill_size: 18.0,
    tick_size: 0.001,
    initial_fills: 193,
    initial_submits: 2840,
    initial_cancels: 2644,
    initial_rejects: 3,
    initial_cancel_rejects: 11,
    initial_volume: 615_900,
    fee_bps: -0.2,
    alpha_phase: 3.7,
    alpha_bps: 1.35,
    fill_frames: [5, 18, 36, 49, 64],
    markout_base: [19.5, 31.2, 48.9, 64.2, 81.0, 94.5],
  },
  {
    strategy_id: "Strategy:mon_perp_mm",
    prod_strategy_id: 5,
    instrument: "LIGHTER.MONUSDCP",
    exchange: "LIGHTER",
    mode: "ReducePosition",
    initial_pnl: -640.35,
    high_water_mark: 410.0,
    drawdown_reduce: 1000,
    drawdown_shutdown: 2000,
    initial_pos: 185000.0,
    quote_size: 45000.0,
    fill_size: 22000.0,
    tick_size: 0.00001,
    initial_fills: 128,
    initial_submits: 1790,
    initial_cancels: 1660,
    initial_rejects: 1,
    initial_cancel_rejects: 5,
    initial_volume: 214_800,
    fee_bps: 0.0,
    alpha_phase: 4.9,
    alpha_bps: 1.8,
    fill_frames: [9, 27, 45, 62],
    markout_base: [-14.2, -22.8, -31.5, -45.0, -58.4, -71.2],
  },
  {
    strategy_id: "Strategy:zec_perp_mm",
    prod_strategy_id: 6,
    instrument: "OKX.ZECUSDTP",
    exchange: "OKX",
    mode: "Normal",
    initial_pnl: 7910.6,
    high_water_mark: 8120.0,
    drawdown_reduce: 1800,
    drawdown_shutdown: 3500,
    initial_pos: 16.5,
    quote_size: 3.2,
    fill_size: 1.4,
    tick_size: 0.01,
    initial_fills: 219,
    initial_submits: 3120,
    initial_cancels: 2898,
    initial_rejects: 0,
    initial_cancel_rejects: 8,
    initial_volume: 892_300,
    fee_bps: -0.3,
    alpha_phase: 5.8,
    alpha_bps: 0.95,
    fill_frames: [6, 16, 29, 41, 55, 69],
    markout_base: [64.8, 92.4, 128.1, 165.0, 204.3, 241.7],
  },
];

function roundNum(value, decimals) {
  const factor = 10 ** decimals;
  return Math.round(value * factor) / factor;
}

function roundQty(q) {
  return Number(Number(q).toPrecision(8));
}

function roundToTick(price, tick) {
  const decimals = Math.max(0, Math.round(-Math.log10(tick)));
  return roundNum(Math.round(price / tick) * tick, decimals);
}

class LiveBook {
  constructor(instrument) {
    this.instrument = instrument;
    this.bids = new Map();
    this.asks = new Map();
    this.initialized = false;
    this.seq = 10000;
    this.updateCount = 0;
    this.trades = [];
  }

  setSnapshot(bids, asks) {
    this.bids.clear();
    this.asks.clear();
    for (const [p, q] of bids) {
      const pf = Number(p), qf = Number(q);
      if (pf > 0 && qf > 0) this.bids.set(pf, qf);
    }
    for (const [p, q] of asks) {
      const pf = Number(p), qf = Number(q);
      if (pf > 0 && qf > 0) this.asks.set(pf, qf);
    }
    this.initialized = this.bids.size > 0 && this.asks.size > 0;
    this.seq++;
    this.updateCount++;
  }

  applyDelta(bids, asks) {
    for (const [p, q] of bids) {
      const pf = Number(p), qf = Number(q);
      if (!Number.isFinite(pf) || pf <= 0) continue;
      if (qf <= 0) this.bids.delete(pf);
      else this.bids.set(pf, qf);
    }
    for (const [p, q] of asks) {
      const pf = Number(p), qf = Number(q);
      if (!Number.isFinite(pf) || pf <= 0) continue;
      if (qf <= 0) this.asks.delete(pf);
      else this.asks.set(pf, qf);
    }
    if (this.bids.size > 0 && this.asks.size > 0) {
      const topBid = Math.max(...this.bids.keys());
      const topAsk = Math.min(...this.asks.keys());
      if (topBid >= topAsk) {
        for (const p of [...this.bids.keys()]) {
          if (p >= topAsk) this.bids.delete(p);
        }
      }
    }
    this.seq++;
    this.updateCount++;
  }

  applyBbo(bid, ask) {
    if (bid && Number(bid.px) > 0 && Number(bid.sz) > 0) {
      const bp = Number(bid.px), bq = Number(bid.sz);
      for (const p of [...this.bids.keys()]) {
        if (p > bp) this.bids.delete(p);
      }
      this.bids.set(bp, bq);
    }
    if (ask && Number(ask.px) > 0 && Number(ask.sz) > 0) {
      const ap = Number(ask.px), aq = Number(ask.sz);
      for (const p of [...this.asks.keys()]) {
        if (p < ap) this.asks.delete(p);
      }
      this.asks.set(ap, aq);
    }
    this.seq++;
    this.updateCount++;
  }

  addTrade(tsMs, side, price, qty) {
    const pf = Number(price), qf = Number(qty);
    if (pf > 0 && qf > 0 && (side === "buy" || side === "sell")) {
      this.trades.push({ tsMs, side, price: pf, qty: qf });
    }
  }

  snapshot(depth = DEPTH) {
    const b = [...this.bids.entries()]
      .sort((a, c) => c[0] - a[0])
      .slice(0, depth)
      .map(([p, q]) => [p, roundQty(q)]);
    const a = [...this.asks.entries()]
      .sort((a, c) => a[0] - c[0])
      .slice(0, depth)
      .map(([p, q]) => [p, roundQty(q)]);
    return { b, a, s: this.seq };
  }
}

async function captureMarketData() {
  const books = Object.fromEntries(INSTRUMENTS.map((inst) => [inst, new LiveBook(inst)]));
  let captureStartMs = null;
  const sockets = [];

  function connect(name, url, onOpen, onMsg) {
    const ws = new WebSocket(url);
    ws.onopen = () => onOpen && onOpen(ws);
    ws.onmessage = (ev) => {
      try {
        onMsg(JSON.parse(ev.data));
      } catch {
        // ignore malformed frames
      }
    };
    ws.onerror = (e) => console.error(`[${name}] ws error:`, e.message || e.type);
    sockets.push(ws);
    return ws;
  }

  let okxCtVal = 0.01;
  try {
    const res = await fetch("https://www.okx.com/api/v5/public/instruments?instType=SWAP&instId=ZEC-USDT-SWAP");
    const json = await res.json();
    if (json?.data?.[0]?.ctVal) okxCtVal = Number(json.data[0].ctVal);
  } catch {
    // default 0.01
  }

  // 1. BINANCE.BTCUSDTP
  connect(
    "BINANCE.BTCUSDTP",
    "wss://fstream.binance.com/stream?streams=btcusdt@depth20@100ms/btcusdt@trade",
    null,
    (msg) => {
      const b = books["BINANCE.BTCUSDTP"];
      if (msg.stream?.includes("depth20")) {
        b.setSnapshot(msg.data.b || [], msg.data.a || []);
      } else if (msg.stream?.includes("trade")) {
        const now = Date.now();
        if (captureStartMs && now >= captureStartMs) {
          b.addTrade(now, msg.data.m ? "sell" : "buy", msg.data.p, msg.data.q);
        }
      }
    }
  );

  // 2. BINANCE.ETHUSDT
  connect(
    "BINANCE.ETHUSDT",
    "wss://data-stream.binance.vision/stream?streams=ethusdt@depth20@100ms/ethusdt@trade",
    null,
    (msg) => {
      const b = books["BINANCE.ETHUSDT"];
      if (msg.stream?.includes("depth20")) {
        b.setSnapshot(msg.data.bids || [], msg.data.asks || []);
      } else if (msg.stream?.includes("trade")) {
        const now = Date.now();
        if (captureStartMs && now >= captureStartMs) {
          b.addTrade(now, msg.data.m ? "sell" : "buy", msg.data.p, msg.data.q);
        }
      }
    }
  );

  // 3. COINBASE.SOLUSDT
  connect(
    "COINBASE.SOLUSDT",
    "wss://ws-feed.exchange.coinbase.com",
    (ws) => {
      ws.send(JSON.stringify({
        type: "subscribe",
        product_ids: ["SOL-USDT"],
        channels: ["level2_batch", "matches"],
      }));
    },
    (msg) => {
      const b = books["COINBASE.SOLUSDT"];
      if (msg.type === "snapshot") {
        b.setSnapshot(msg.bids || [], msg.asks || []);
      } else if (msg.type === "l2update") {
        const bids = [], asks = [];
        for (const [side, px, sz] of msg.changes || []) {
          if (side === "buy") bids.push([px, sz]);
          else if (side === "sell") asks.push([px, sz]);
        }
        b.applyDelta(bids, asks);
      } else if (msg.type === "match") {
        const now = Date.now();
        if (captureStartMs && now >= captureStartMs) {
          const aggressor = msg.side === "buy" ? "sell" : "buy";
          b.addTrade(now, aggressor, msg.price, msg.size);
        }
      }
    }
  );

  // 4. HYPERLIQUID.HYPEUSDCP
  connect(
    "HYPERLIQUID.HYPEUSDCP",
    "wss://api.hyperliquid.xyz/ws",
    (ws) => {
      ws.send(JSON.stringify({ method: "subscribe", subscription: { type: "l2Book", coin: "HYPE" } }));
      ws.send(JSON.stringify({ method: "subscribe", subscription: { type: "bbo", coin: "HYPE" } }));
      ws.send(JSON.stringify({ method: "subscribe", subscription: { type: "trades", coin: "HYPE" } }));
    },
    (msg) => {
      const b = books["HYPERLIQUID.HYPEUSDCP"];
      if (msg.channel === "l2Book" && msg.data?.levels) {
        const [rawBids, rawAsks] = msg.data.levels;
        b.setSnapshot(
          (rawBids || []).map((l) => [l.px, l.sz]),
          (rawAsks || []).map((l) => [l.px, l.sz])
        );
      } else if (msg.channel === "bbo" && Array.isArray(msg.data?.bbo)) {
        b.applyBbo(msg.data.bbo[0], msg.data.bbo[1]);
      } else if (msg.channel === "trades" && Array.isArray(msg.data)) {
        const now = Date.now();
        if (captureStartMs && now >= captureStartMs) {
          for (const t of msg.data) {
            if (t.time && t.time < captureStartMs - 500) continue;
            b.addTrade(now, t.side === "B" ? "buy" : "sell", t.px, t.sz);
          }
        }
      }
    }
  );

  // 5. LIGHTER.MONUSDCP
  connect(
    "LIGHTER.MONUSDCP",
    "wss://mainnet.zklighter.elliot.ai/stream?readonly=true",
    (ws) => {
      ws.send(JSON.stringify({ type: "subscribe", channel: "order_book/91" }));
      ws.send(JSON.stringify({ type: "subscribe", channel: "trade/91" }));
    },
    (msg) => {
      const b = books["LIGHTER.MONUSDCP"];
      if (msg.type === "subscribed/order_book" && msg.order_book) {
        b.setSnapshot(
          (msg.order_book.bids || []).map((l) => [l.price, l.size]),
          (msg.order_book.asks || []).map((l) => [l.price, l.size])
        );
      } else if (msg.type === "update/order_book" && msg.order_book) {
        b.applyDelta(
          (msg.order_book.bids || []).map((l) => [l.price, l.size]),
          (msg.order_book.asks || []).map((l) => [l.price, l.size])
        );
      } else if (msg.type === "update/trade" && Array.isArray(msg.trades)) {
        const now = Date.now();
        if (captureStartMs && now >= captureStartMs) {
          for (const t of msg.trades) {
            b.addTrade(now, t.is_maker_ask ? "buy" : "sell", t.price, t.size);
          }
        }
      }
    }
  );

  // 6. OKX.ZECUSDTP
  connect(
    "OKX.ZECUSDTP",
    "wss://ws.okx.com:8443/ws/v5/public",
    (ws) => {
      ws.send(JSON.stringify({
        op: "subscribe",
        args: [
          { channel: "books", instId: "ZEC-USDT-SWAP" },
          { channel: "trades", instId: "ZEC-USDT-SWAP" },
        ],
      }));
    },
    (msg) => {
      const b = books["OKX.ZECUSDTP"];
      if (msg.arg?.channel === "books" && Array.isArray(msg.data) && msg.data[0]) {
        const d = msg.data[0];
        const mapLvl = (arr) => (arr || []).map(([px, sz]) => [px, Number(sz) * okxCtVal]);
        if (msg.action === "snapshot") b.setSnapshot(mapLvl(d.bids), mapLvl(d.asks));
        else b.applyDelta(mapLvl(d.bids), mapLvl(d.asks));
      } else if (msg.arg?.channel === "trades" && Array.isArray(msg.data)) {
        const now = Date.now();
        if (captureStartMs && now >= captureStartMs) {
          for (const t of msg.data) {
            b.addTrade(now, t.side, t.px, Number(t.sz) * okxCtVal);
          }
        }
      }
    }
  );

  console.log(`Warming up 6 live exchange WebSockets for ${WARMUP_MS}ms...`);
  await new Promise((r) => setTimeout(r, WARMUP_MS));

  for (const inst of INSTRUMENTS) {
    const b = books[inst];
    if (!b.initialized) {
      throw new Error(`Instrument ${inst} failed to initialize during warmup`);
    }
  }

  captureStartMs = Date.now();
  console.log(`Capturing ${TOTAL_FRAMES} frames (${DURATION_MS / 1000}s @ ${1000 / TICK_MS}Hz)...`);

  const frames = [];
  for (let i = 0; i < TOTAL_FRAMES; i++) {
    const targetMs = captureStartMs + i * TICK_MS;
    const wait = targetMs - Date.now();
    if (wait > 0) await new Promise((r) => setTimeout(r, wait));
    const booksObj = {};
    for (const inst of INSTRUMENTS) {
      booksObj[inst] = books[inst].snapshot(DEPTH);
    }
    frames.push({ t: i * TICK_MS, books: booksObj });
  }

  for (const ws of sockets) {
    try { ws.close(); } catch {}
  }

  const trades = {};
  for (const inst of INSTRUMENTS) {
    trades[inst] = books[inst].trades.map((tr) => [
      Math.max(0, Math.min(DURATION_MS, tr.tsMs - captureStartMs)),
      tr.side === "buy" ? 0 : 1,
      tr.price,
      roundQty(tr.qty),
    ]);
    console.log(`  ${inst}: updates=${books[inst].updateCount}, trades=${trades[inst].length}`);
  }

  return {
    capturedAt: new Date(captureStartMs).toISOString(),
    durationMs: DURATION_MS,
    tickMs: TICK_MS,
    depth: DEPTH,
    instruments: INSTRUMENTS,
    frames,
    trades,
  };
}

function bookMicroprice(book) {
  if (!book?.b?.length || !book?.a?.length) return null;
  const [bp, bq] = book.b[0];
  const [ap, aq] = book.a[0];
  if (bq + aq <= 0) return (bp + ap) / 2;
  return (bp * aq + ap * bq) / (bq + aq);
}

function simulateStrategies(marketData) {
  const { frames } = marketData;
  const horizons = [0, 1, 2, 4, 8, 16];

  return STRATEGY_SPECS.map((spec) => {
    const inst = spec.instrument;
    const startBook = frames[0].books[inst];
    const startMark = bookMicroprice(startBook);
    const tick = spec.tick_size;
    const priceDecimals = Math.max(0, Math.round(-Math.log10(tick)));

    let pos = spec.initial_pos;
    let realizedDelta = 0;
    let totalFees = 0;
    let hwm = spec.high_water_mark;
    let fills = spec.initial_fills;
    let submits = spec.initial_submits;
    let cancels = spec.initial_cancels;
    let volume = spec.initial_volume;
    let orderCounter = 1;

    const fillRecords = []; // { frameIdx, tMs, side, price, qty, fee, markAtFill, orderId }
    const recentFills = []; // kept for 3000ms
    const logs = [];
    let logId = 1;

    // Seed initial startup/recent log lines before t=0
    logs.push(
      { id: logId++, t: -12000, level: "info", text: `Session started for ${spec.strategy_id} on ${inst} (mode=${spec.mode})` },
      { id: logId++, t: -6400, level: "info", text: `Resting 2-sided quotes around microprice ${roundNum(startMark, priceDecimals)}` },
      { id: logId++, t: -2100, level: "info", text: `Position synced: ${pos} ${inst.split(".")[1]} · PnL ${spec.initial_pnl >= 0 ? "+" : ""}${spec.initial_pnl.toFixed(2)}` }
    );

    let prevBidPx = null;
    let prevAskPx = null;
    let bidOrderId = `${spec.strategy_id}-b-${orderCounter++}`;
    let askOrderId = `${spec.strategy_id}-a-${orderCounter++}`;
    let bidCreatedT = -1200;
    let askCreatedT = -1200;

    // Track markout series across all frames (microprice for each frame)
    const marks = frames.map((f) => bookMicroprice(f.books[inst]));

    const frameStates = [];
    for (let i = 0; i < frames.length; i++) {
      const tMs = frames[i].t;
      const book = frames[i].books[inst];
      const mark = marks[i];
      const bestBid = book.b[0][0];
      const bestAsk = book.a[0][0];

      // Smooth alpha skew around real microprice
      const wave = Math.sin((i / frames.length) * Math.PI * 2 * 1.5 + spec.alpha_phase)
        + 0.45 * Math.cos((i / frames.length) * Math.PI * 2 * 3 + spec.alpha_phase * 0.7);
      const skewBps = wave * spec.alpha_bps;
      const fairValue = roundNum(mark * (1 + skewBps / 10000), priceDecimals + 2);

      // Desired quote prices (resting at or 1 tick outside top-of-book)
      const invSkewTicks = spec.mode === "ReducePosition" ? (pos > 0 ? -1 : 1) : 0;
      const desiredBid = roundToTick(Math.min(bestBid, fairValue - tick * (1 - Math.min(0, invSkewTicks))), tick);
      const desiredAsk = roundToTick(Math.max(bestAsk, fairValue + tick * (1 + Math.max(0, invSkewTicks))), tick);

      if (prevBidPx !== null && desiredBid !== prevBidPx) {
        cancels++;
        submits++;
        bidOrderId = `${spec.strategy_id}-b-${orderCounter++}`;
        bidCreatedT = tMs;
      }
      if (prevAskPx !== null && desiredAsk !== prevAskPx) {
        cancels++;
        submits++;
        askOrderId = `${spec.strategy_id}-a-${orderCounter++}`;
        askCreatedT = tMs;
      }
      prevBidPx = desiredBid;
      prevAskPx = desiredAsk;

      // Trigger realistic fills on scheduled frames
      const fillIdx = spec.fill_frames.indexOf(i);
      if (fillIdx !== -1) {
        // Alternate sides (for ReducePosition, bias toward reducing inventory)
        let side;
        if (spec.mode === "ReducePosition") {
          side = fillIdx % 3 === 2 ? "buy" : "sell";
        } else {
          side = fillIdx % 2 === 0 ? "buy" : "sell";
        }
        const fillPrice = side === "buy" ? desiredBid : desiredAsk;
        const sizeJitter = 0.75 + ((fillIdx * 37 + spec.prod_strategy_id * 13) % 50) / 100;
        const fillQty = roundQty(spec.fill_size * sizeJitter);
        const signedQty = side === "buy" ? fillQty : -fillQty;
        const notional = fillPrice * fillQty;
        const fee = (notional * spec.fee_bps) / 10000;

        // Realized cash delta relative to startMark
        realizedDelta += signedQty * (startMark - fillPrice);
        totalFees += fee;
        pos = roundQty(pos + signedQty);
        fills++;
        volume += notional;
        submits++;

        const fillOrderId = `${spec.strategy_id}-f-${orderCounter++}`;
        fillRecords.push({ frameIdx: i, tMs, side, price: fillPrice, qty: fillQty, fee, markAtFill: mark, orderId: fillOrderId });
        recentFills.push({
          internal_order_id: fillOrderId,
          actor_id: `${spec.strategy_id}_quoter`,
          instrument: inst,
          side,
          price: fillPrice,
          quantity: fillQty,
          filled_quantity: fillQty,
          remaining_quantity: 0,
          fee_quote: roundNum(fee, 4),
          status: "filled",
          created_t: Math.max(0, tMs - 600),
          updated_t: tMs,
        });
        logs.push({
          id: logId++,
          t: tMs,
          level: "info",
          text: `FILL ${side.toUpperCase()} ${fillQty} ${inst} @ ${fillPrice} (pos=${pos})`,
        });
      }

      // Prune recent fills older than 3000ms
      while (recentFills.length > 0 && tMs - recentFills[0].updated_t >= 3000) {
        recentFills.shift();
      }

      // Mark-to-market PnL
      const pnl = roundNum(
        spec.initial_pnl + realizedDelta + pos * (mark - startMark) - totalFees,
        2
      );
      if (pnl > hwm) hwm = pnl;
      const drawdown = roundNum(Math.max(0, hwm - pnl), 2);

      // Dynamic markouts using instrument Microprice
      const markouts = horizons.map((h, hIdx) => {
        let deltaQuote = 0;
        let deltaFee = 0;
        for (const f of fillRecords) {
          if (tMs - f.tMs >= h * 1000) {
            const evalFrame = Math.min(frames.length - 1, f.frameIdx + Math.round((h * 1000) / TICK_MS));
            const evalMark = marks[evalFrame];
            const signed = f.side === "buy" ? f.qty : -f.qty;
            deltaQuote += signed * (evalMark - f.price);
            deltaFee += f.fee;
          }
        }
        return {
          horizon_seconds: h,
          markout_quote: roundNum(spec.markout_base[hIdx] + deltaQuote, 2),
          fee_quote: roundNum(deltaFee, 2),
        };
      });

      const active_orders = [
        {
          internal_order_id: bidOrderId,
          actor_id: `${spec.strategy_id}_quoter`,
          instrument: inst,
          side: "buy",
          price: desiredBid,
          quantity: spec.quote_size,
          remaining_quantity: spec.quote_size,
          filled_quantity: 0,
          status: "resting",
          created_t: bidCreatedT,
          updated_t: bidCreatedT,
        },
        {
          internal_order_id: askOrderId,
          actor_id: `${spec.strategy_id}_quoter`,
          instrument: inst,
          side: "sell",
          price: desiredAsk,
          quantity: spec.quote_size,
          remaining_quantity: spec.quote_size,
          filled_quantity: 0,
          status: "resting",
          created_t: askCreatedT,
          updated_t: askCreatedT,
        },
      ];

      frameStates.push({
        pnl,
        hwm: roundNum(hwm, 2),
        dd: drawdown,
        pos,
        fv: fairValue,
        sub: submits,
        cxl: cancels,
        fills,
        vol: roundNum(volume, 2),
        mo: markouts.map((m) => [m.markout_quote, m.fee_quote]),
        ao: active_orders.map((o) => [o.internal_order_id, o.side === "buy" ? 0 : 1, o.price, o.quantity, o.created_t]),
        rf: recentFills.map((o) => [o.internal_order_id, o.side === "buy" ? 0 : 1, o.price, o.filled_quantity, o.fee_quote, o.created_t, o.updated_t]),
      });
    }

    // Build 5-minute pre-run chart history (60 points @ 5s spacing) leading smoothly into frame 0
    const historyPoints = [];
    const histCount = 60;
    const stepMs = 5000;
    const pnlDrift = spec.initial_pnl >= 0 ? spec.initial_pnl * 0.14 : spec.initial_pnl * 0.45;
    let runHwm = spec.initial_pnl - pnlDrift;
    for (let k = 0; k < histCount; k++) {
      const frac = k / (histCount - 1);
      const tOffsetMs = -(histCount - 1 - k) * stepMs;
      const noise = Math.sin(k * 0.45 + spec.alpha_phase) * Math.abs(pnlDrift) * 0.18
        + Math.cos(k * 1.1 + spec.prod_strategy_id) * Math.abs(pnlDrift) * 0.08;
      const p = roundNum(
        k === histCount - 1 ? spec.initial_pnl : spec.initial_pnl - pnlDrift * (1 - frac) + noise,
        2
      );
      if (p > runHwm) runHwm = p;
      const dd = roundNum(Math.max(0, runHwm - p), 2);
      const mos = spec.markout_base.map((base, idx) => {
        const startVal = base * 0.82;
        return roundNum(startVal + (base - startVal) * frac + noise * 0.02 * (idx + 1), 2);
      });
      historyPoints.push([tOffsetMs, p, dd, mos]);
    }

    return {
      strategy_id: spec.strategy_id,
      prod_strategy_id: spec.prod_strategy_id,
      session_id: `demo-${spec.prod_strategy_id}`,
      instrument: inst,
      exchange: spec.exchange,
      mode: spec.mode,
      starting_position: spec.initial_pos,
      drawdown_reduce: spec.drawdown_reduce,
      drawdown_shutdown: spec.drawdown_shutdown,
      rejects: spec.initial_rejects,
      cancel_rejects: spec.initial_cancel_rejects,
      horizons,
      history: historyPoints,
      logs,
      frames: frameStates,
    };
  });
}

const DEMO_BANNER_CSS = `
.demo-banner {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  padding: 8px 16px;
  background: var(--surface-subtle, #1a1a28);
  border-bottom: 1px solid var(--border-default, #2d2d44);
  font-size: 12.5px;
  line-height: 1.4;
  color: var(--text-primary, #f0f0f8);
}
.demo-banner-main {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  min-width: 0;
}
.demo-banner-badge {
  display: inline-flex;
  align-items: center;
  padding: 2px 7px;
  border-radius: 3px;
  background: #6345ff;
  color: #ffffff;
  font-family: "Roboto Mono", ui-monospace, monospace;
  font-weight: 600;
  font-size: 10.5px;
  letter-spacing: 0.08em;
}
.demo-banner-controls {
  display: inline-flex;
  align-items: center;
  gap: 10px;
  flex: 0 0 auto;
  white-space: nowrap;
}
.demo-play-btn {
  height: 26px;
  padding: 0 10px;
  border-radius: 4px;
  border: 1px solid var(--border-default, #3a3a55);
  background: var(--surface-elevated, #232336);
  color: var(--text-primary, #f0f0f8);
  font-family: "Roboto Mono", ui-monospace, monospace;
  font-size: 11px;
  cursor: pointer;
}
.demo-play-btn:hover {
  border-color: #6345ff;
}
.demo-clock {
  font-family: "Roboto Mono", ui-monospace, monospace;
  font-size: 11.5px;
  color: var(--text-secondary, #a2a2be);
  min-width: 92px;
  text-align: right;
}
.demo-banner a {
  color: #8f7bff;
  text-decoration: none;
  font-weight: 500;
}
.demo-banner a:hover {
  text-decoration: underline;
}
[data-theme="light"] .demo-banner a {
  color: #5538ee;
}
@media (max-width: 960px) {
  .demo-banner {
    flex-direction: column;
    align-items: flex-start;
  }
}
`;

const DEMO_BANNER_HTML = `<div class="demo-banner" role="region" aria-label="Demo controls">
  <div class="demo-banner-main">
    <span class="demo-banner-badge">DEMO</span>
    <span>Interactive <strong>LiveViewer</strong> replay: 15 seconds of real market data across 6 venues with 6 strategies quoting and filling in a continuous loop. Try <strong>Chart</strong>, <strong>Log</strong>, <strong>Risk</strong>, or <strong>Price</strong> / <strong>Both</strong> views.</span>
  </div>
  <div class="demo-banner-controls">
    <span class="demo-clock" id="demo-clock">00.0s / 15.0s</span>
    <button type="button" class="demo-play-btn" id="demo-play-btn" aria-pressed="false">Pause</button>
    <a href="/core-workflow/live-viewer/">LiveViewer Docs</a>
    <a href="/">&larr; Docs</a>
  </div>
</div>
`;

const DEMO_SHIM_JS = `
(function installLiveViewerDemoShim() {
  const DEFAULT_MARKETS = ${JSON.stringify(INSTRUMENTS)};
  const TRADE_FADE_MS = 3000;

  // Start with all 6 ladders open unless the URL already specifies markets.
  const initUrl = new URL(window.location.href);
  if (!initUrl.searchParams.has("markets") && !initUrl.searchParams.has("market")) {
    initUrl.searchParams.set("markets", DEFAULT_MARKETS.join(","));
    window.history.replaceState(null, "", initUrl);
  }

  let demoData = null;
  let demoLoadPromise = null;
  let frameIndex = 0;
  let loopCount = 0;
  let playing = true;
  let timer = null;
  let demoStartEpochMs = Date.now();
  const clients = new Set();

  const nativeFetch = window.fetch.bind(window);

  function loadDemoData() {
    if (!demoLoadPromise) {
      demoLoadPromise = nativeFetch("./data.json")
        .then((res) => {
          if (!res.ok) throw new Error("Failed to load demo data: HTTP " + res.status);
          return res.json();
        })
        .then((data) => {
          demoData = data;
          demoStartEpochMs = Date.now();
          startLoop();
          for (const client of clients) client.sendInitial();
          return data;
        });
    }
    return demoLoadPromise;
  }

  function updateClockUi() {
    const el = document.getElementById("demo-clock");
    if (!el || !demoData) return;
    const curSec = (frameIndex * demoData.tickMs) / 1000;
    const totalSec = demoData.durationMs / 1000;
    el.textContent = curSec.toFixed(1).padStart(4, "0") + "s / " + totalSec.toFixed(1) + "s";
  }

  function computeTradesForFrame(inst, frameT, nowMs, bestBid, bestAsk) {
    const raw = demoData.trades[inst] || [];
    const byPrice = new Map();
    let spread = null;
    for (let i = 0; i < raw.length; i++) {
      const [tMs, sideNum, price, qty] = raw[i];
      let ageMs = frameT - tMs;
      if (ageMs < 0 && loopCount > 0) ageMs += demoData.durationMs;
      if (ageMs < 0 || ageMs >= TRADE_FADE_MS) continue;
      const side = sideNum === 0 ? "buy" : "sell";
      const lastUnixMs = nowMs - ageMs;
      const prev = byPrice.get(price);
      if (!prev || prev.side !== side) {
        byPrice.set(price, { side, price, quantity: qty, count: 1, last_trade_unix_ms: lastUnixMs });
      } else {
        prev.quantity = Number((prev.quantity + qty).toPrecision(8));
        prev.count += 1;
        if (lastUnixMs > prev.last_trade_unix_ms) prev.last_trade_unix_ms = lastUnixMs;
      }
      if (bestBid != null && bestAsk != null && price > bestBid && price < bestAsk) {
        if (!spread || spread.side !== side) {
          spread = { side, quantity: qty, count: 1, last_trade_unix_ms: lastUnixMs };
        } else {
          spread.quantity = Number((spread.quantity + qty).toPrecision(8));
          spread.count += 1;
          if (lastUnixMs > spread.last_trade_unix_ms) spread.last_trade_unix_ms = lastUnixMs;
        }
      }
    }
    return {
      trades: Array.from(byPrice.values()),
      spread_trades: spread,
    };
  }

  function buildSnapshot(requestedSet, includeAvailable) {
    const nowMs = Date.now();
    const nowNs = nowMs * 1e6;
    const frame = demoData.frames[frameIndex];
    const totalFrames = demoData.frames.length;
    const seqOffset = loopCount * totalFrames + frameIndex;

    const books = [];
    const feeds = [];
    for (const inst of demoData.instruments) {
      if (!requestedSet.has(inst)) continue;
      const fb = frame.books[inst];
      const bids = fb.b.map(([price, quantity]) => ({ price, quantity }));
      const asks = fb.a.map(([price, quantity]) => ({ price, quantity }));
      const bestBid = bids[0] || null;
      const bestAsk = asks[0] || null;
      const mid = bestBid && bestAsk ? (bestBid.price + bestAsk.price) / 2 : null;
      const spreadBps = bestBid && bestAsk && mid > 0 ? ((bestAsk.price - bestBid.price) / mid) * 10000 : null;
      const pubSeq = fb.s + loopCount * 200;
      const { trades, spread_trades } = computeTradesForFrame(
        inst,
        frame.t,
        nowMs,
        bestBid?.price,
        bestAsk?.price
      );
      feeds.push({
        feed_id: inst,
        instrument: inst,
        exchange: inst.split(".")[0],
        channel: "default",
        publisher_sequence: pubSeq,
        publisher_session_id: "demo",
        event_ts_ns: nowNs,
        received_ts_ns: nowNs,
        normalized_ts_ns: nowNs,
        published_ts_ns: nowNs,
      });
      books.push({
        instrument: inst,
        valid: true,
        bids,
        asks,
        best_bid: bestBid,
        best_ask: bestAsk,
        mid,
        spread_bps: spreadBps,
        last_update_ns: nowNs,
        publisher_sequence: pubSeq,
        trades,
        spread_trades,
      });
    }

    const strategies = demoData.strategies.map((s) => {
      const st = s.frames[frameIndex];
      const active_orders = st.ao.map(([id, sideNum, price, qty, createdT]) => {
        const ageMs = Math.max(0, frame.t - createdT);
        const tsNs = (nowMs - ageMs) * 1e6;
        return {
          internal_order_id: id,
          venue_order_id: id,
          actor_id: s.strategy_id + "_quoter",
          instrument: s.instrument,
          side: sideNum === 0 ? "buy" : "sell",
          order_type: "limit",
          time_in_force: "gtc",
          price,
          quantity: qty,
          remaining_quantity: qty,
          filled_quantity: 0,
          fee_quote: 0,
          status: "resting",
          created_timestamp: tsNs,
          updated_timestamp: tsNs,
        };
      });
      const recently_filled_orders = st.rf.map(([id, sideNum, price, filledQty, fee, createdT, updatedT]) => ({
        internal_order_id: id,
        venue_order_id: id,
        actor_id: s.strategy_id + "_quoter",
        instrument: s.instrument,
        side: sideNum === 0 ? "buy" : "sell",
        order_type: "limit",
        time_in_force: "gtc",
        price,
        quantity: filledQty,
        remaining_quantity: 0,
        filled_quantity: filledQty,
        fee_quote: fee,
        status: "filled",
        created_timestamp: (nowMs - Math.max(0, frame.t - createdT)) * 1e6,
        updated_timestamp: (nowMs - Math.max(0, frame.t - updatedT)) * 1e6,
      }));
      const markouts = s.horizons.map((h, idx) => ({
        horizon_seconds: h,
        markout_quote: st.mo[idx][0],
        fee_quote: st.mo[idx][1],
      }));
      return {
        schema_version: 1,
        message_type: "strategy_status",
        strategy_id: s.strategy_id,
        prod_strategy_id: s.prod_strategy_id,
        session_id: s.session_id,
        status_subject: "demo.status." + s.prod_strategy_id,
        control_subject: "demo.control." + s.prod_strategy_id,
        timestamp_ns: nowNs,
        sequence: 1000 + seqOffset,
        received_unix_ms: nowMs,
        wallet: null,
        wallets: [],
        mode: s.mode,
        positions: [{ instrument: s.instrument, position: st.pos, starting_position: s.starting_position }],
        pnl: st.pnl,
        high_water_mark: st.hwm,
        drawdown: st.dd,
        drawdown_reduce: s.drawdown_reduce,
        drawdown_shutdown: s.drawdown_shutdown,
        pnl_mark_valid: true,
        fair_value: st.fv,
        submit_actions_sent: st.sub,
        cancel_actions_sent: st.cxl,
        fills: st.fills,
        rejects: s.rejects,
        cancel_rejects: s.cancel_rejects,
        fill_volume_quote: st.vol,
        gas_spent_mon: null,
        markouts,
        feeds_valid: true,
        feeds: [{ instrument: s.instrument, valid: true, stale: false, crossed: false, gapped: false }],
        actors: [{
          actor_id: s.strategy_id + "_quoter",
          actor_type: "Quoter",
          instrument: s.instrument,
          valuation: "Microprice",
          fair_value: st.fv,
          fair_value_number: st.fv,
          fair_value_is_valid: true,
        }],
        active_orders,
        recently_filled_orders,
      };
    });

    const snap = {
      sequence: seqOffset + 1,
      now_unix_ms: nowMs,
      book_depth: demoData.depth,
      status: {
        connection: "connected",
        message: playing ? "demo replay (15s loop)" : "demo replay (paused)",
        nats_url: "demo://static-replay",
        subjects: ["md.*.*.*"],
        updated_unix_ms: nowMs,
      },
      feeds,
      books,
      strategies,
    };
    if (includeAvailable) snap.available_instruments = demoData.instruments.slice();
    return snap;
  }

  function emitFrameLogs(prevT, curT) {
    if (!demoData) return;
    const nowMs = Date.now();
    for (const s of demoData.strategies) {
      const fresh = [];
      for (const l of s.logs) {
        if (l.t >= 0 && l.t > prevT && l.t <= curT) {
          fresh.push({
            id: loopCount * 1000 + l.id,
            level: l.level,
            timestamp_ns: nowMs * 1e6,
            text: l.text,
          });
        }
      }
      if (fresh.length > 0) {
        const payload = JSON.stringify({ strategy_id: s.strategy_id, lines: fresh });
        for (const client of clients) client.emit("strategy_log", payload);
      }
    }
  }

  function tick() {
    if (!demoData || !playing) return;
    const prevT = demoData.frames[frameIndex].t;
    frameIndex += 1;
    if (frameIndex >= demoData.frames.length) {
      frameIndex = 0;
      loopCount += 1;
    }
    const curT = demoData.frames[frameIndex].t;
    updateClockUi();
    for (const client of clients) client.sendUpdate();
    emitFrameLogs(frameIndex === 0 ? -1 : prevT, curT);
  }

  function startLoop() {
    if (timer) return;
    updateClockUi();
    timer = setInterval(tick, demoData.tickMs);
  }

  class DemoEventSource {
    constructor(url) {
      this.url = url;
      this.listeners = new Map();
      this.closed = false;
      const parsed = new URL(url, window.location.origin);
      const raw = parsed.searchParams.get("instruments") || "";
      this.requested = new Set(
        raw.split(",").map((s) => s.trim().toUpperCase()).filter(Boolean)
      );
      clients.add(this);
      loadDemoData().then(() => {
        if (!this.closed) this.sendInitial();
      }).catch((err) => {
        console.error(err);
        if (typeof this.onerror === "function") this.onerror(err);
      });
    }

    addEventListener(type, fn) {
      if (!this.listeners.has(type)) this.listeners.set(type, []);
      this.listeners.get(type).push(fn);
    }

    emit(type, data) {
      if (this.closed) return;
      const list = this.listeners.get(type) || [];
      const event = { type, data };
      for (const fn of list) fn(event);
    }

    sendInitial() {
      if (this.closed || !demoData) return;
      this.emit("open", "");
      this.emit("snapshot", JSON.stringify(buildSnapshot(this.requested, true)));
    }

    sendUpdate() {
      if (this.closed || !demoData) return;
      this.emit("books", JSON.stringify(buildSnapshot(this.requested, false)));
    }

    close() {
      this.closed = true;
      clients.delete(this);
    }
  }

  window.EventSource = function (url, opts) {
    if (String(url).startsWith("/events")) return new DemoEventSource(url);
    return new EventSource(url, opts);
  };

  window.fetch = async function (input, init) {
    const urlStr = typeof input === "string" ? input : input?.url || "";
    if (urlStr.startsWith("/strategy-log")) {
      await loadDemoData();
      const parsed = new URL(urlStr, window.location.origin);
      const strategyId = parsed.searchParams.get("strategy_id");
      const s = demoData.strategies.find((item) => item.strategy_id === strategyId);
      const nowMs = Date.now();
      const curT = demoData.frames[frameIndex].t;
      const lines = s
        ? s.logs
            .filter((l) => l.t <= curT)
            .map((l) => ({
              id: loopCount * 1000 + l.id,
              level: l.level,
              timestamp_ns: (nowMs - Math.max(0, curT - l.t)) * 1e6,
              text: l.text,
            }))
        : [];
      return new Response(JSON.stringify({ strategy_id: strategyId, lines }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }
    if (urlStr.startsWith("/strategy-history")) {
      await loadDemoData();
      const parsed = new URL(urlStr, window.location.origin);
      const strategyId = parsed.searchParams.get("strategy_id");
      const s = demoData.strategies.find((item) => item.strategy_id === strategyId);
      const anchorMs = demoStartEpochMs;
      const body = s
        ? {
            strategy_id: s.strategy_id,
            session_id: s.session_id,
            sample_interval_ms: 5000,
            capacity: 5000,
            horizons_seconds: s.horizons,
            points: s.history.map(([offsetMs, pnl, drawdown, markouts]) => ({
              timestamp_ns: (anchorMs + offsetMs) * 1e6,
              pnl,
              drawdown,
              markouts,
            })),
          }
        : {
            strategy_id: strategyId || "",
            session_id: "",
            sample_interval_ms: 5000,
            capacity: 5000,
            horizons_seconds: [0, 1, 2, 4, 8, 16],
            points: [],
          };
      return new Response(JSON.stringify(body), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }
    return nativeFetch(input, init);
  };

  window.addEventListener("DOMContentLoaded", () => {
    const playBtn = document.getElementById("demo-play-btn");
    if (playBtn) {
      playBtn.addEventListener("click", () => {
        playing = !playing;
        playBtn.textContent = playing ? "Pause" : "Play";
        playBtn.setAttribute("aria-pressed", playing ? "false" : "true");
        for (const client of clients) client.sendUpdate();
      });
    }
  });
})();
`;

function buildHtml() {
  const fontsCss = fs.readFileSync(path.join(UI_DIR, "fonts.css"), "utf8");
  const viewerCss = fs.readFileSync(path.join(UI_DIR, "viewer.css"), "utf8");
  const marketFiltersCss = fs.readFileSync(path.join(SHARED_DIR, "market-filters.css"), "utf8");
  const bodyHtml = fs
    .readFileSync(path.join(UI_DIR, "body.html"), "utf8")
    .replace('class="read-only-tag" hidden', 'class="read-only-tag"')
    .replace("<body>\n", `<body>\n${DEMO_BANNER_HTML}`);

  const marketFiltersJs = fs.readFileSync(path.join(SHARED_DIR, "market-filters.js"), "utf8");
  const strategyChartJs = fs.readFileSync(path.join(UI_DIR, "strategy_chart.js"), "utf8");
  const strategyFiltersJs = fs.readFileSync(path.join(UI_DIR, "strategy_filters.js"), "utf8");
  const ladderMotionJs = fs.readFileSync(path.join(UI_DIR, "ladder_motion.js"), "utf8");
  const viewerJs = fs.readFileSync(path.join(UI_DIR, "viewer.js"), "utf8");

  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>monte — LiveViewer Demo</title>
<script>
try {
  const theme = localStorage.getItem("live-viewer-theme") ?? localStorage.getItem("market-data-viewer-theme");
  if (theme === "light" || theme === "dark") document.documentElement.dataset.theme = theme;
} catch (_) { /* Storage can be unavailable in private browser contexts. */ }
</script>
<style>
${fontsCss}
${viewerCss}
${marketFiltersCss}
${DEMO_BANNER_CSS}
</style>
</head>
${bodyHtml}
<script>
${DEMO_SHIM_JS}

${marketFiltersJs}

${strategyChartJs}

${strategyFiltersJs}

${ladderMotionJs}

${viewerJs}
</script>
</body>
</html>
`;
}

async function main() {
  const args = new Set(process.argv.slice(2));
  const doCapture = args.has("--capture");
  const doResim = args.has("--resim");

  fs.mkdirSync(OUT_DIR, { recursive: true });
  const dataPath = path.join(OUT_DIR, "data.json");
  const htmlPath = path.join(OUT_DIR, "index.html");

  if (doCapture || !fs.existsSync(dataPath)) {
    const marketData = await captureMarketData();
    const strategies = simulateStrategies(marketData);
    const payload = { ...marketData, strategies };
    fs.writeFileSync(dataPath, JSON.stringify(payload) + "\n", "utf8");
    console.log(`Wrote ${dataPath} (${(fs.statSync(dataPath).size / 1024).toFixed(1)} KiB)`);
  } else if (doResim) {
    const existing = JSON.parse(fs.readFileSync(dataPath, "utf8"));
    const strategies = simulateStrategies(existing);
    const payload = { ...existing, strategies };
    fs.writeFileSync(dataPath, JSON.stringify(payload) + "\n", "utf8");
    console.log(`Re-simulated strategies -> ${dataPath} (${(fs.statSync(dataPath).size / 1024).toFixed(1)} KiB)`);
  }

  const html = buildHtml();
  fs.writeFileSync(htmlPath, html, "utf8");
  console.log(`Wrote ${htmlPath} (${(fs.statSync(htmlPath).size / 1024).toFixed(1)} KiB)`);
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
