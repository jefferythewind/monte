import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { BarChart, Card, CardHeader, Legend, Segmented, TimeChart, cx, type Series } from "../../ds/index.ts";
import { netMarkouts } from "../../lib/health.ts";
import { design } from "../../app/design.ts";
import * as f from "../../lib/format.ts";
import { setPref, state } from "../../lib/store.ts";

const RANGES = [
  { value: 15 * 60e3, label: "15m" },
  { value: 60 * 60e3, label: "1H" },
  { value: 4 * 60 * 60e3, label: "4H" },
  { value: 0, label: "All" },
];

const HORIZON_COLORS = ["var(--chart-6)", "var(--chart-5)", "var(--chart-4)", "var(--chart-3)", "var(--chart-2)", "var(--chart-1)"];

function historyPoints(strategyId: string) {
  const history = state.history.get(strategyId);
  if (!history?.points?.length) return { points: [], horizons: [] as number[] };
  const range = state.prefs.chartRange;
  const last = Number(history.points[history.points.length - 1].timestamp_ns) / 1e6;
  const from = range ? last - range : -Infinity;
  const points = history.points.map(p => ({ ...p, t: Number(p.timestamp_ns) / 1e6 })).filter(p => p.t >= from);
  return { points, horizons: history.horizons_seconds ?? [] };
}

/**
 * A chart that takes the height its cell is given (in the mosaic, the
 * height of the two cards beside it). The chart sits on top of the cell
 * rather than inside its flow, so it never makes the cell taller.
 */
function FillHeight({ min, children }: { min: number; children: (height: number) => ReactNode }) {
  const ref = useRef<HTMLDivElement>(null);
  const [height, setHeight] = useState(min);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const measure = () => setHeight(Math.max(min, Math.floor(el.clientHeight)));
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [min]);
  return (
    <div className="fill-height" ref={ref} style={{ minHeight: min }}>
      <div className="fill-height__inner">{children(height)}</div>
    </div>
  );
}

export function PerformanceTab({ strategyId }: { strategyId: string }) {
  const { points, horizons } = historyPoints(strategyId);
  const pnl = points.map(p => ({ t: p.t, v: Number(p.pnl) }));
  // Drawdown is measured from the high water mark, so the mark is PnL plus
  // drawdown; the shaded gap between them is the drawdown itself.
  const hwm = points.map(p => ({ t: p.t, v: Number(p.pnl) + Math.max(0, Number(p.drawdown) || 0) }));
  const range = (
    <Segmented label="Time range" value={state.prefs.chartRange} onChange={value => setPref("chartRange", value)} options={RANGES} />
  );
  const markoutSeries: Series[] = horizons.map((h, i) => ({
    key: `h${h}`,
    label: h === 0 ? "At fill" : `${h}s`,
    color: HORIZON_COLORS[i] ?? "var(--chart-1)",
    points: points.map(p => ({ t: p.t, v: Number(p.markouts?.[i]) })),
  }));
  const last = pnl[pnl.length - 1]?.v;
  const strategy = state.strategies.get(strategyId);
  const net = netMarkouts(strategy);
  const horizonBars = [0, 1, 2, 4, 8, 16].map(h => ({ key: String(h), label: h === 0 ? "Fill" : `${h}s`, value: net.get(h) ?? null }));
  const mosaic = design.markouts === "mosaic";
  const pnlChart = (height: number) => (
    <TimeChart
      label="PnL against its high water mark"
      height={height}
      format={v => f.fixed(v, 2)}
      series={[
        { key: "pnl", label: "PnL", color: "var(--chart-1)", points: pnl, area: true },
        { key: "hwm", label: "High water", color: "var(--color-text-muted)", points: hwm, dashed: true },
      ]}
      bands={[{ label: "Drawdown", upper: hwm, lower: pnl, color: "var(--color-neg)" }]}
      empty="PnL history appears after the strategy has run for a few seconds"
    />
  );
  const pnlCard = (
    <Card flush className="performance__pnl">
      <CardHeader
        title="PnL"
        subtitle={last != null ? <span className={f.tone(last)}>{f.signed(last, 2)}</span> : null}
        actions={range}
      />
      <div className="chart-pad chart-pad--fill">
        {mosaic ? <FillHeight min={260}>{pnlChart}</FillHeight> : pnlChart(260)}
        <Legend items={[
          { label: "PnL", color: "var(--chart-1)", kind: "line" },
          { label: "High water", color: "var(--color-text-muted)", kind: "dashed" },
          { label: "Drawdown", color: "var(--color-neg)", kind: "band" },
        ]} />
      </div>
    </Card>
  );
  const markoutCard = (
    <Card flush className="performance__markout">
      <CardHeader title="Cumulative markout" subtitle="Net of fees" actions={design.markouts === "stacked" ? range : null} />
      <div className="chart-pad">
        <TimeChart label="Cumulative markout by horizon" height={mosaic ? 170 : 220} format={v => f.fixed(v, 2)} series={markoutSeries} />
        <Legend items={markoutSeries.map(s => ({ label: s.label, color: s.color, kind: "line" }))} />
      </div>
    </Card>
  );
  const horizonCard = (
    <Card flush className="performance__horizon">
      <CardHeader title="Markout by horizon" subtitle="This run, net of fees" />
      <div className="chart-pad">
        <BarChart
          label="Net markout at each horizon after the fill"
          height={mosaic ? 190 : 250}
          format={v => f.signed(v, 1)}
          bars={horizonBars}
        />
      </div>
    </Card>
  );
  return (
    <div className="performance">
      {mosaic ? (
        <div className="performance__mosaic">
          {pnlCard}
          {markoutCard}
          {horizonCard}
        </div>
      ) : (
        <>
          {pnlCard}
          <div className={cx("performance__pair", design.markouts === "stacked" && "performance__pair--stacked")}>
            {markoutCard}
            {horizonCard}
          </div>
        </>
      )}
      <p className="footnote">Markouts are marked to the strategy's PnL mark. Good for watching this run; not comparable with research markouts, which use the microprice.</p>
    </div>
  );
}
