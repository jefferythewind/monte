// One market's book as a price ladder: asks above, bids below, the spread in
// between, with our own resting orders, recent trades and fair values marked.
//
// Rows are keyed by position, not price, and every ladder always has the same
// number of rows: depth bars glide from one update to the next, and the page
// never changes height while a book moves.

import type { CSSProperties, HTMLAttributes, ReactNode } from "react";
import { useEffect, useRef } from "react";
import { Icon, StatusDot, Tag, cx } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { fairValuesFor, now, ownOrdersAt, state, type OwnLevel } from "../../lib/store.ts";
import type { Book, Level, Trade } from "../../lib/types.ts";
import { design } from "../../app/design.ts";
import { MarketName } from "../assets/MarketIdentity.tsx";
import "./books.css";

const TRADE_FADE_MS = 3000;

type FadingTrade = Trade & { fade: number };
type Side = "ask" | "bid";

function tradesByPrice(book: Book, nowMs: number) {
  const out = new Map<string, FadingTrade>();
  for (const trade of book.trades ?? []) {
    const ageMs = nowMs - Number(trade.last_trade_unix_ms || 0);
    if (ageMs > TRADE_FADE_MS) continue;
    out.set(`${trade.side}|${trade.price}`, { ...trade, fade: 1 - ageMs / TRADE_FADE_MS });
  }
  return out;
}

const vars = (values: Record<string, string | number>) => values as CSSProperties;

function Own({ level, side }: { level?: OwnLevel; side: "buy" | "sell" }) {
  if (!level) return <span className="ladder__own" />;
  const filled = level.filled > 0 ? <span className="own__filled" data-tip="Filled">{f.compact(level.filled)}</span> : null;
  if (level.count === 0) {
    // Fully filled: only the fill remains, fading out where it happened.
    return <span className="ladder__own"><span className="own own--done" style={vars({ "--fade": level.fade.toFixed(2) })}>0 / {filled}</span></span>;
  }
  const title = `${level.count} of our order${level.count === 1 ? "" : "s"}: remaining${level.filled ? " / filled" : ""}`;
  return (
    <span className="ladder__own">
      <span className={cx("own", `own--${side}`, level.pending === level.count && "own--pending")} data-tip={title}>
        {f.compact(level.remaining)}
        {filled ? <> / {filled}</> : null}
      </span>
    </span>
  );
}

function TradeMark({ trade, title }: { trade?: FadingTrade | null; title?: string }) {
  if (!trade) return <span className="ladder__trade" />;
  return (
    <span className={cx("ladder__trade", `ladder__trade--${trade.side}`)} style={vars({ "--fade": trade.fade.toFixed(2) })} data-tip={title}>
      {f.compact(trade.quantity)}
    </span>
  );
}

interface RowData {
  level: Level | null;
  depth: number;
  flash: "up" | "down" | null;
}

function Row({ data, side, own, trades, decimals }: {
  data: RowData;
  side: Side;
  own: Map<string, OwnLevel>;
  trades: Map<string, FadingTrade>;
  decimals: number;
}) {
  const { level, depth, flash } = data;
  if (!level) {
    return <div className={cx("ladder__row", `ladder__row--${side}`, "ladder__row--empty")}><span className="ladder__bar" style={vars({ "--depth": 0 })} /></div>;
  }
  const orderSide = side === "ask" ? "sell" : "buy";
  const mine = own.get(`${orderSide}|${level.price}`);
  const buy = trades.get(`buy|${level.price}`);
  const sell = trades.get(`sell|${level.price}`);
  const trade = buy && sell ? (buy.fade > sell.fade ? buy : sell) : buy ?? sell;
  return (
    <div className={cx("ladder__row", `ladder__row--${side}`, (mine?.count ?? 0) > 0 && "ladder__row--mine")}>
      <span className="ladder__bar" style={vars({ "--depth": depth.toFixed(4) })} />
      <Own level={mine} side={orderSide} />
      <span className="ladder__price">{f.price(level.price, decimals)}</span>
      <span className="ladder__size">
        <span key={`${level.price}|${level.quantity}`} className={cx("ladder__qty", flash && `ladder__qty--${flash}`)}>{f.quantity(level.quantity)}</span>
      </span>
      <TradeMark trade={trade} />
    </div>
  );
}

function Spread({ book, trades, decimals }: { book: Book; trades: Map<string, FadingTrade>; decimals: number }) {
  // Trades inside the spread have no level row of their own; they share this one.
  const bestBid = Number(book.best_bid?.price ?? book.bids?.[0]?.price);
  const bestAsk = Number(book.best_ask?.price ?? book.asks?.[0]?.price);
  let inside = null as FadingTrade | null;
  for (const trade of trades.values()) {
    const p = Number(trade.price);
    if (!(p > bestBid && p < bestAsk)) continue;
    const quantity: number = Number(inside?.quantity ?? 0) + Number(trade.quantity);
    inside = !inside || trade.fade > inside.fade ? { ...trade, quantity } : { ...inside, quantity };
  }
  const move = book.previousMid != null && book.mid != null ? Math.sign(book.mid - book.previousMid) : 0;
  return (
    <div className="ladder__spread">
      <span className="ladder__spread-label">Spread <b>{f.bps(book.spread_bps, 2)}</b></span>
      <span className={cx("ladder__mid", move > 0 && "pos", move < 0 && "neg")}>
        {move ? <Icon name={move > 0 ? "arrowUp" : "arrowDown"} size={12} /> : null}
        {f.price(book.mid, decimals + 1).replace(/(\.\d*?)0$/, "$1")}
      </span>
      <TradeMark trade={inside} title="Trades inside the spread" />
    </div>
  );
}

/** Depth share of each visible level, by size or accumulated from the touch. */
function depths(levels: Level[], scale: number, cumulative: boolean): number[] {
  let running = 0;
  return levels.map(level => {
    const quantity = Number(level.quantity) || 0;
    running += quantity;
    return Math.min(1, (cumulative ? running : quantity) / scale);
  });
}

/** The ladder for `instrument`, always `levels` rows on each side. */
export function Ladder({ instrument, levels, strategyId }: { instrument: string; levels: number; strategyId?: string }) {
  const previous = useRef(new Map<string, string>());
  const book = state.books.get(instrument);
  const asks = (book?.asks ?? []).slice(0, levels);
  const bids = (book?.bids ?? []).slice(0, levels);
  const all = asks.concat(bids);
  const decimals = Math.max(...all.map(level => f.priceDecimals(level.price)), f.priceDecimals(book?.mid));
  const cumulative = design.depth === "cumulative";
  const sum = (side: Level[]) => side.reduce((total, level) => total + (Number(level.quantity) || 0), 0);
  const scale = Math.max(1e-12, cumulative ? Math.max(sum(asks), sum(bids)) : Math.max(...all.map(level => Number(level.quantity) || 0), 0));

  const rows = (side: Side, list: Level[]): RowData[] => {
    const shares = depths(list, scale, cumulative);
    const out: RowData[] = list.map((level, i) => {
      const before = previous.current.get(`${side}|${level.price}`);
      const now = String(level.quantity);
      const flash = design.motion && before != null && before !== now ? (Number(now) > Number(before) ? "up" : "down") : null;
      return { level, depth: shares[i], flash };
    });
    while (out.length < levels) out.push({ level: null, depth: 0, flash: null });
    return out;
  };
  const askRows = rows("ask", asks).reverse();
  const bidRows = rows("bid", bids);

  // Remember sizes after the render commits, so a double render compares
  // against the same previous book.
  useEffect(() => {
    const next = new Map<string, string>();
    for (const level of asks) next.set(`ask|${level.price}`, String(level.quantity));
    for (const level of bids) next.set(`bid|${level.price}`, String(level.quantity));
    previous.current = next;
  });

  const own = ownOrdersAt(instrument, strategyId);
  const trades = book ? tradesByPrice(book, now()) : new Map<string, FadingTrade>();
  const props = { own, trades, decimals };
  return (
    <div
      className={cx("ladder", book?.valid === false && "ladder--invalid", design.motion && "ladder--motion", design.density === "compact" && "ladder--compact")}
      role="group"
      aria-label={`${instrument} book`}
      aria-busy={!book}
    >
      <div className="ladder__head">
        <span className="ladder__own" data-tip="Our orders at the price: remaining / filled">Ours</span>
        <span className="ladder__price">Price</span>
        <span className="ladder__size">Size</span>
        <span className="ladder__trade" data-tip="Market trades in the last 3 s">Trades</span>
      </div>
      {askRows.map((row, i) => <Row key={`a${i}`} data={row} side="ask" {...props} />)}
      {book ? <Spread book={book} trades={trades} decimals={decimals} /> : <div className="ladder__spread ladder__spread--waiting"><StatusDot tone="accent" pulse />Waiting for book…</div>}
      {bidRows.map((row, i) => <Row key={`b${i}`} data={row} side="bid" {...props} />)}
    </div>
  );
}

/** Our open orders on each side, and every fair value held for the market. Always one line tall. */
function OursLine({ instrument, book, strategyId }: { instrument: string; book?: Book; strategyId?: string }) {
  let bidCount = 0, bidQty = 0, askCount = 0, askQty = 0;
  for (const level of ownOrdersAt(instrument, strategyId).values()) {
    if (level.side === "buy") { bidCount += level.count; bidQty += level.remaining; }
    else { askCount += level.count; askQty += level.remaining; }
  }
  const fair = fairValuesFor(instrument, strategyId);
  const decimals = f.priceDecimals(book?.mid);
  return (
    <div className="ladder-card__ours">
      {bidCount ? <Tag tone="bid" title="Our open bids: count and remaining quantity">{bidCount} bid · {f.compact(bidQty)}</Tag> : null}
      {askCount ? <Tag tone="ask" title="Our open asks: count and remaining quantity">{askCount} ask · {f.compact(askQty)}</Tag> : null}
      {fair.map(item => {
        const offset = book?.mid ? ((item.value - book.mid) / book.mid) * 1e4 : null;
        return (
          <Tag key={`${item.strategy}|${item.actor}`} tone="accent" title={`${f.strategyName(item.strategy)} · ${item.actor} fair value`}>
            FV {f.price(item.value, decimals)}
            {offset != null ? <em className="fv-offset">{f.signed(offset, 1)}</em> : null}
          </Tag>
        );
      })}
      {!bidCount && !askCount && !fair.length ? <span className="ladder-card__none">No orders or fair value here</span> : null}
    </div>
  );
}

/** A market card: what it is, mid and spread, our orders and fair value, the ladder. */
export function LadderCard({ instrument, levels, role, actions, reorder, strategyId }: {
  instrument: string;
  /** Shows only this strategy's orders and fair values; every running strategy's otherwise. */
  strategyId?: string;
  levels: number;
  role?: "traded" | "reference";
  actions?: ReactNode;
  /** Makes the header pick the card up, and adds a keyboard grip. */
  reorder?: { handle: HTMLAttributes<HTMLElement>; grip: HTMLAttributes<HTMLButtonElement> };
}) {
  const book = state.books.get(instrument);
  const feed = state.feeds.get(instrument);
  const valid = book ? book.valid !== false : null;
  const latencyMs = feed?.event_ts_ns && feed?.received_ts_ns
    ? (Number(feed.received_ts_ns) - Number(feed.event_ts_ns)) / 1e6 : null;
  return (
    <section className={cx("ladder-card", role && `ladder-card--${role}`)} data-instrument={instrument} aria-label={instrument}>
      <header className={cx("ladder-card__head", reorder && "ladder-card__head--movable")} {...reorder?.handle}>
        <div className="ladder-card__title">
          {reorder ? (
            <button type="button" className="ladder-card__grip" data-tip="Drag to reorder, or Space then arrows" {...reorder.grip}>
              <Icon name="grip" size={14} />
            </button>
          ) : null}
          <MarketName instrument={instrument} />
          <span className="ladder-card__end">
            {role ? <Tag caps outline>{role === "traded" ? "Trades" : "Reference"}</Tag> : null}
            {actions}
          </span>
        </div>
        <div className="ladder-card__facts">
          <StatusDot tone={valid == null ? "neutral" : valid ? "ok" : "warning"} title={valid == null ? "No book yet" : valid ? "Book valid" : "Not seeded: only what arrived since the viewer connected, not the resting book"} />
          <span className="ladder-card__fact" data-tip="Mid price">{book ? f.price(book.mid) : "—"}</span>
          {latencyMs != null ? <span className="ladder-card__fact" data-tip="Venue to recorder latency">{latencyMs.toFixed(0)} ms</span> : null}
          {book?.publisher_sequence != null ? <span className="ladder-card__fact subtle" data-tip="Publisher sequence">#{String(book.publisher_sequence)}</span> : null}
        </div>
        <OursLine instrument={instrument} book={book} strategyId={strategyId} />
      </header>
      <Ladder instrument={instrument} levels={levels} strategyId={strategyId} />
    </section>
  );
}
