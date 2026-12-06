// The fleet table's columns. A few are always shown; the rest come in views,
// so each question (risk, execution, markouts) has its own layout.

import type { ReactNode } from "react";
import { Meter, Sparkline } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { netMarkouts, telemetry, SEVERITY_RANK, DRAWDOWN_WARN_SHARE } from "../../lib/health.ts";
import { now, severityOf, state, totalPosition, type TableView } from "../../lib/store.ts";
import type { Strategy } from "../../lib/types.ts";

export interface MetricColumn {
  label: string;
  title?: string;
  align?: "left" | "right";
  value: (s: Strategy) => number | string | null;
  render: (s: Strategy) => ReactNode;
}

const HORIZONS = [0, 1, 2, 4, 8, 16];

function drawdownShare(s: Strategy): number | null {
  const drawdown = f.finite(s.drawdown);
  const shutdown = f.finite(s.drawdown_shutdown);
  if (drawdown == null || shutdown == null || shutdown <= 0) return null;
  return Math.max(0, drawdown) / shutdown;
}

function midOffsetBps(s: Strategy): number | null {
  const actor = (s.actors ?? []).find(a => a.fair_value_is_valid && a.instrument);
  if (!actor?.instrument) return null;
  const mid = state.books.get(actor.instrument)?.mid;
  const fv = Number(actor.fair_value_number ?? actor.fair_value);
  return mid && Number.isFinite(fv) ? ((fv - mid) / mid) * 1e4 : null;
}

const numeric = (
  label: string,
  value: (s: Strategy) => number | null,
  text: (v: number, s: Strategy) => ReactNode,
  title?: string,
  toneOf?: (v: number) => string,
): MetricColumn => ({
  label,
  title,
  align: "right",
  value,
  render: s => {
    const v = value(s);
    return v == null ? <span className="subtle">—</span> : <span className={toneOf?.(v)}>{text(v, s)}</span>;
  },
});

const count = (v: number) => v.toLocaleString("en-US");

export const COLUMNS: Record<string, MetricColumn> = {
  position: numeric("Position", totalPosition, v => f.compact(v), "Net position across the strategy's instruments, in base units"),
  drawdown: {
    label: "Drawdown",
    title: "Drawdown against the shutdown limit; the mark is the reduce limit",
    value: drawdownShare,
    render: s => {
      const share = drawdownShare(s);
      if (share == null) return <span className="subtle">—</span>;
      const reduce = Number(s.drawdown_reduce) / Number(s.drawdown_shutdown);
      const tone = share >= DRAWDOWN_WARN_SHARE ? "critical" : share >= reduce * DRAWDOWN_WARN_SHARE ? "warning" : "";
      return (
        <span className="meter-cell">
          <Meter value={share} mark={Number.isFinite(reduce) ? reduce : null} tone={tone} label={`${f.fixed(s.drawdown, 2)} of ${f.fixed(s.drawdown_shutdown, 0)} shutdown`} />
          <span className="meter-cell__text">{f.fixed(s.drawdown, 1)}</span>
        </span>
      );
    },
  },
  trend: {
    label: "Last 5 min",
    title: "PnL over the last five minutes",
    value: s => {
      const series = state.samples.get(s.strategy_id) ?? [];
      return series.length > 1 ? series[series.length - 1].pnl - series[0].pnl : null;
    },
    render: s => {
      const series = (state.samples.get(s.strategy_id) ?? []).map(p => p.pnl);
      const delta = series.length > 1 ? series[series.length - 1] - series[0] : 0;
      return <Sparkline values={series} width={88} height={24} tone={f.tone(delta)} />;
    },
  },
  fills: numeric("Fills", s => f.finite(s.fills), count),
  volume: numeric("Volume", s => f.finite(s.fill_volume_quote), v => f.usd(v), "Quote amount filled"),
  fairValue: numeric("Fair value", s => f.finite(s.fair_value), (v, s) => (s.pnl_mark_valid === false ? <span className="warning-text">invalid</span> : f.price(v))),
  midOffset: numeric("Δ mid", midOffsetBps, v => `${f.signed(v, 2)} bps`, "Fair value against the book midpoint"),
  hwm: numeric("High water", s => f.finite(s.high_water_mark), v => f.fixed(v, 2)),
  reduce: numeric("Reduce at", s => f.finite(s.drawdown_reduce), v => f.fixed(v, 0)),
  shutdown: numeric("Shutdown at", s => f.finite(s.drawdown_shutdown), v => f.fixed(v, 0)),
  orders: numeric("Open", s => (s.active_orders ?? []).length, count, "Open orders"),
  submits: numeric("Submits", s => f.finite(s.submit_actions_sent), count),
  cancels: numeric("Cancels", s => f.finite(s.cancel_actions_sent), count),
  fillRatio: numeric("Fill rate", s => (Number(s.submit_actions_sent) ? Number(s.fills) / Number(s.submit_actions_sent) : null), v => f.percent(v, 1), "Fills per submitted order"),
  rejects: numeric("Rejects", s => f.finite(s.rejects), count, "Orders the venue rejected"),
  cancelRejects: numeric("Cxl rejects", s => f.finite(s.cancel_rejects), count, "Cancels the venue refused, mostly orders that filled first"),
  errors: numeric("Unread errors", s => state.unreadErrors.get(s.strategy_id) ?? 0, v => (v ? <span className="warning-text">{v}</span> : <span className="subtle">—</span>), "Errors in the strategy log since you last read it"),
  gas: numeric("Gas", s => f.finite(s.gas_spent_mon), v => `${f.fixed(v, 3)} MON`, "MON paid for gas this run"),
  fees: numeric("Fees", s => f.finite(s.markouts?.[0]?.fee_quote), v => f.fixed(v, 2), "Fees paid on fills"),
  ...Object.fromEntries(HORIZONS.map(h => [`mo${h}`, numeric(
    h === 0 ? "MO at fill" : `MO ${h}s`,
    s => netMarkouts(s).get(h) ?? null,
    v => f.signed(v, 2),
    `Markout ${h === 0 ? "at the fill" : `${h} s after each fill`}, net of fees, marked to the strategy's PnL mark`,
    v => f.tone(v),
  )])),
};

export const VIEWS: Record<TableView, { label: string; hint: string; columns: string[] }> = {
  overview: { label: "Overview", hint: "Position, drawdown, fills, trend", columns: ["position", "drawdown", "fills", "volume", "mo16", "trend"] },
  risk: { label: "Risk", hint: "Limits, high water, fair value", columns: ["position", "drawdown", "hwm", "reduce", "shutdown", "fairValue", "midOffset"] },
  execution: { label: "Execution", hint: "Orders, fills, rejects, gas", columns: ["orders", "submits", "cancels", "fills", "fillRatio", "rejects", "cancelRejects", "errors", "gas"] },
  markouts: { label: "Markouts", hint: "Net markout by horizon", columns: ["mo0", "mo1", "mo2", "mo4", "mo8", "mo16", "fees"] },
};

export const VIEW_KEYS = Object.keys(VIEWS) as TableView[];

const FIXED_SORTS: Record<string, (s: Strategy) => number | string | null> = {
  severity: s => SEVERITY_RANK[severityOf(s.strategy_id)],
  name: s => f.strategyName(s.strategy_id),
  telemetry: s => ({ online: 0, stale: 1, offline: 2, unknown: 3 })[telemetry(s, now()).state],
  mode: s => s.mode ?? "",
  pnl: s => f.finite(s.pnl),
};

function sortValue(s: Strategy, key: string) {
  return FIXED_SORTS[key] ? FIXED_SORTS[key](s) : COLUMNS[key]?.value(s) ?? null;
}

/** Strategies in table order, optionally only those of one severity. */
export function sortedStrategies(filter: string | null): Strategy[] {
  const { key, dir } = state.prefs.sort;
  let list = Array.from(state.strategies.values());
  if (filter) list = list.filter(s => severityOf(s.strategy_id) === filter);
  return list.sort((a, b) => {
    const va = sortValue(a, key);
    const vb = sortValue(b, key);
    const missingA = va == null || (typeof va === "number" && Number.isNaN(va));
    const missingB = vb == null || (typeof vb === "number" && Number.isNaN(vb));
    if (missingA !== missingB) return missingA ? 1 : -1;
    const cmp = typeof va === "string" ? va.localeCompare(String(vb)) : Number(va) - Number(vb);
    const byName = f.strategyName(a.strategy_id).localeCompare(f.strategyName(b.strategy_id));
    return cmp ? cmp * dir : byName;
  });
}

/** The direction a column sorts in when first chosen: names A→Z, figures high→low. */
export function firstDirection(key: string): 1 | -1 {
  return key === "name" || key === "severity" || key === "telemetry" || key === "mode" ? 1 : -1;
}
