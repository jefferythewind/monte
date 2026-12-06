import test from "node:test";
import assert from "node:assert/strict";
import { parseMarket, venueName } from "../src/lib/market.ts";

test("spot and perpetual instruments split into venue, base and quote", () => {
  assert.deepEqual(
    { ...parseMarket("KURU2.MONUSDC") },
    { instrument: "KURU2.MONUSDC", venue: "KURU2", symbol: "MONUSDC", base: "MON", quote: "USDC", perp: false, pair: "MON/USDC" },
  );
  const perp = parseMarket("OKX.BTCUSDTP");
  assert.equal(perp.pair, "BTC/USDT");
  assert.equal(perp.perp, true);
  assert.equal(parseMarket("COINBASE.BTCUSD").quote, "USD");
  assert.equal(parseMarket("HYPERLIQUID.MONUSDCP").base, "MON");
});

test("unknown symbols are kept whole", () => {
  const market = parseMarket("FOO");
  assert.equal(market.venue, "");
  assert.equal(market.pair, "FOO");
  assert.equal(market.perp, false);
});

test("venue names read well", () => {
  assert.equal(venueName("KURU2"), "Kuru");
  assert.equal(venueName("HYPERLIQUID"), "Hyperliquid");
  assert.equal(venueName("NEWVENUE3"), "Newvenue");
});
