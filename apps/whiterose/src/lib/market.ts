// What an instrument name says: venue, base and quote assets, spot or perp.
// "HYPERLIQUID.MONUSDCP" → venue HYPERLIQUID, MON / USDC, perpetual.

const QUOTES = ["USDC", "USDT", "USDE", "USD", "EUR", "BTC", "ETH", "MON"];

export interface Market {
  instrument: string;
  venue: string;
  symbol: string;
  base: string;
  quote: string;
  perp: boolean;
  /** "MON/USDC" */
  pair: string;
}

function splitPair(text: string): { base: string; quote: string } | null {
  for (const quote of QUOTES) {
    if (text.length > quote.length && text.endsWith(quote)) return { base: text.slice(0, -quote.length), quote };
  }
  return null;
}

export function parseMarket(instrument: string): Market {
  const text = String(instrument ?? "");
  const dot = text.indexOf(".");
  const venue = dot < 0 ? "" : text.slice(0, dot);
  const symbol = dot < 0 ? text : text.slice(dot + 1);
  let perp = false;
  let pair = splitPair(symbol);
  // Perpetuals carry a trailing P after the quote: BTCUSDTP.
  if (!pair && symbol.endsWith("P")) {
    pair = splitPair(symbol.slice(0, -1));
    perp = pair != null;
  }
  const base = pair?.base ?? symbol;
  const quote = pair?.quote ?? "";
  return { instrument: text, venue, symbol, base, quote, perp, pair: quote ? `${base}/${quote}` : symbol };
}

/** Readable venue name: "HYPERLIQUID" → "Hyperliquid", "KURU2" → "Kuru". */
export function venueName(venue: string): string {
  const known: Record<string, string> = { OKX: "OKX", KURU2: "Kuru", KURU: "Kuru", HYPERLIQUID: "Hyperliquid", COINBASE: "Coinbase", BINANCE: "Binance" };
  if (known[venue]) return known[venue];
  const plain = venue.replace(/\d+$/, "").toLowerCase();
  return plain.charAt(0).toUpperCase() + plain.slice(1);
}
