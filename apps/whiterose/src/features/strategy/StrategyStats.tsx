// A strategy's key figures in three layouts: a compact strip for the page
// header, a card of stats with trends, and a list for the side panel.

import type { CSSProperties } from "react";
import { Card, Meter, Sparkline, Stat, StatGroup, cx } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { drawdownLevel, netMarkouts } from "../../lib/health.ts";
import { onlyPosition, state, tradedInstruments } from "../../lib/store.ts";
import { quoteOf } from "../../lib/market.ts";
import type { Strategy } from "../../lib/types.ts";
import "./stats.css";

function deltas(series: number[]) {
  const out: number[] = [];
  for (let i = 1; i < series.length; i += 1) out.push(Math.max(0, series[i] - series[i - 1]));
  return out;
}

/** Every figure once, so each layout shows the same numbers. */
function figures(strategy: Strategy) {
  const id = strategy.strategy_id;
  const samples = state.samples.get(id) ?? [];
  const history = state.history.get(id);
  const points = history?.points ?? [];
  const pnlSeries = points.length > 1 ? points.slice(-240).map(p => Number(p.pnl)) : samples.map(s => s.pnl);
  const mo16Index = (history?.horizons_seconds ?? []).indexOf(16);
  const mo = netMarkouts(strategy).get(16);
  const drawdown = f.finite(strategy.drawdown);
  const reduce = f.finite(strategy.drawdown_reduce);
  const shutdown = f.finite(strategy.drawdown_shutdown);
  const level = drawdownLevel(strategy);
  const fills = Number(strategy.fills) || 0;
  const submits = Number(strategy.submit_actions_sent) || 0;
  const errors = state.unreadErrors.get(id) ?? 0;
  const starting = (strategy.positions ?? []).reduce((sum, p) => sum + (Number(p.starting_position) || 0), 0);
  const tone = level === "ok" ? "" as const : level;
  return [
    {
      key: "pnl", label: "PnL", info: `Net of fees, in ${quoteOf(tradedInstruments(strategy)) || "quote currency"}, marked to the strategy's PnL mark`,
      value: f.signed(strategy.pnl, 2), tone: f.tone(strategy.pnl),
      sub: `High water ${f.fixed(strategy.high_water_mark, 2)}${strategy.pnl_mark_valid === false ? " · mark invalid" : ""}`,
      trend: <Sparkline values={pnlSeries} width={120} height={22} baseline={0} tone={f.tone(strategy.pnl)} />,
    },
    {
      key: "drawdown", label: "Drawdown", info: "Distance below the high water mark. Reduce mode starts at the first limit, shutdown at the second.",
      value: drawdown == null ? "—" : f.fixed(drawdown, 2), tone,
      sub: `Reduce ${f.limit(reduce)} · Shutdown ${f.limit(shutdown)}${drawdown == null ? " · mark invalid" : ""}`,
      trend: (
        <Meter
          value={shutdown && drawdown != null ? Math.max(0, drawdown) / shutdown : null}
          mark={shutdown && reduce ? reduce / shutdown : null}
          tone={tone}
          label={`Drawdown ${drawdown == null ? "unknown" : f.fixed(drawdown, 2)}; shutdown ${f.limit(shutdown)}; reduce ${f.limit(reduce)}`}
        />
      ),
    },
    {
      key: "position", label: "Position", info: (strategy.positions ?? []).map(p => `${p.instrument}: ${p.position}`).join("\n") || "No positions",
      value: onlyPosition(strategy) != null ? f.compact(onlyPosition(strategy)) : `${(strategy.positions ?? []).length || "No"} instrument${(strategy.positions ?? []).length === 1 ? "" : "s"}`, tone: "" as const, sub: `Started at ${f.compact(starting)}`,
      trend: <Sparkline values={samples.map(s => s.position)} width={120} height={22} tone="accent" />,
    },
    {
      key: "fills", label: "Fills", value: fills.toLocaleString("en-US"), tone: "" as const,
      sub: `${f.money(strategy.fill_volume_quote, quoteOf(tradedInstruments(strategy)))} · ${submits ? f.percent(fills / submits, 1) : "—"} filled`,
      trend: <Sparkline values={deltas(samples.map(s => s.fills))} width={120} height={22} tone="accent" />,
    },
    {
      key: "mo16", label: "Markout 16s", info: "Marked to the strategy's PnL mark: use it to watch this run, not to compare strategies",
      value: f.signed(mo, 2), tone: f.tone(mo), sub: mo == null && !fills ? "No fills yet" : `Net of ${f.fixed(strategy.markouts?.[0]?.fee_quote, 2)} fees`,
      trend: <Sparkline values={points.slice(-240).map(p => Number(p.markouts?.[mo16Index]))} width={120} height={22} baseline={0} tone={f.tone(mo)} />,
    },
    {
      key: "rejects", label: "Rejects", value: String(Number(strategy.rejects) || 0), tone: errors ? "warning" as const : "" as const,
      sub: `${Number(strategy.cancel_rejects) || 0} cancel · ${errors} unread error${errors === 1 ? "" : "s"}`,
      trend: <Sparkline values={deltas(samples.map(s => s.rejects))} width={120} height={22} />,
    },
  ];
}

const toneClass = (tone: string) => (tone === "warning" ? "warning-text" : tone === "critical" ? "critical-text" : tone);

/** Card layout: large values, a sub-line and a trend under each. */
export function StatsCard({ strategy }: { strategy: Strategy }) {
  return (
    <Card className="strategy-stats">
      <StatGroup label="Key figures" min={150}>
        {figures(strategy).map(item => (
          <Stat key={item.key} label={item.label} info={item.info} value={item.value} tone={item.tone} sub={item.sub} extra={item.trend} />
        ))}
      </StatGroup>
    </Card>
  );
}

/** Header layout: one quiet line of figures; detail is in the tooltip. */
export function StatsStrip({ strategy, omit = [] }: { strategy: Strategy; omit?: string[] }) {
  const items = figures(strategy).filter(item => !omit.includes(item.key));
  return (
    <dl className="stats-strip" aria-label="Key figures" style={{ "--stats-cols": items.length } as CSSProperties}>
      {items.map(item => (
        // Focusable when it has more to say than shows: the keyboard reaches its tip too.
        <div key={item.key} className="stats-strip__item" data-tip={[item.info, item.sub].filter(Boolean).join("\n")} tabIndex={item.info ? 0 : undefined}>
          <dt>{item.label}</dt>
          <dd className={toneClass(item.tone)}>{item.value}</dd>
          {/* Drawdown keeps its limits in words under the meter: they are not on screen anywhere else with the panel folded. */}
          {item.key === "drawdown" ? <div className="stats-strip__meter">{item.trend}</div> : null}
          <span className="stats-strip__sub">{item.sub}</span>
        </div>
      ))}
    </dl>
  );
}

/** Side panel layout: label and value on one row each. */
export function StatsList({ strategy }: { strategy: Strategy }) {
  return (
    <dl className="stats-list">
      {figures(strategy).map(item => (
        <div key={item.key} className="stats-list__row" data-tip={item.info} tabIndex={item.info ? 0 : undefined}>
          <dt>{item.label}</dt>
          <dd className={cx(toneClass(item.tone))}>{item.value}</dd>
          <span className="stats-list__sub">{item.sub}</span>
        </div>
      ))}
    </dl>
  );
}
