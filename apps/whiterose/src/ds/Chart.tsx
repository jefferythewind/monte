import type { CSSProperties, PointerEvent, ReactNode } from "react";
import { useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { cx } from "./cx.ts";
import "./Chart.css";

export interface Point { t: number; v: number }

export interface Series {
  key: string;
  label: string;
  /** A CSS color, usually a chart token: "var(--chart-1)". */
  color: string;
  points: Point[];
  /** Fill under the line with a fading gradient. */
  area?: boolean;
  dashed?: boolean;
}

export interface Band { upper: Point[]; lower: Point[]; color: string; label: string }

/** An event at a time and value: ▲ for "up" (a buy), ▼ for "down" (a sell). */
export interface Marker { key: string; t: number; v: number; dir: "up" | "down"; color: string; label: string }

export interface TimeChartProps {
  series: Series[];
  bands?: Band[];
  height?: number;
  format: (value: number) => string;
  formatTime?: (t: number) => string;
  label: string;
  empty?: ReactNode;
  markers?: Marker[];
}

const PAD = { top: 12, right: 64, bottom: 26, left: 4 };

function useWidth<T extends HTMLElement>(fallback = 640) {
  const ref = useRef<T>(null);
  const [width, setWidth] = useState(fallback);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const measure = () => setWidth(el.clientWidth || fallback);
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [fallback]);
  return [ref, width] as const;
}

function niceTicks(min: number, max: number, count = 4): number[] {
  if (!(max > min)) return [min];
  const raw = (max - min) / count;
  const magnitude = 10 ** Math.floor(Math.log10(raw));
  const step = [1, 2, 2.5, 5, 10].map(m => m * magnitude).find(s => s >= raw) ?? raw;
  const ticks: number[] = [];
  for (let v = Math.ceil(min / step) * step; v <= max + step * 1e-9; v += step) ticks.push(Number(v.toFixed(10)));
  return ticks;
}

const defaultTime = (t: number) =>
  new Date(t).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit", hour12: false, timeZone: "UTC" });

/** Lines over time with a right-hand value axis, an end dot and a hover readout. */
export function TimeChart({ series, bands = [], height = 240, format, formatTime = defaultTime, label, empty, markers = [] }: TimeChartProps) {
  const [ref, width] = useWidth<HTMLDivElement>();
  const [hover, setHover] = useState<number | null>(null);
  const gradientBase = useId().replace(/:/g, "");

  const geometry = useMemo(() => {
    const all = series.flatMap(s => s.points).concat(bands.flatMap(b => b.upper.concat(b.lower)), markers.map(m => ({ t: m.t, v: m.v })));
    const finitePoints = all.filter(p => Number.isFinite(p.v) && Number.isFinite(p.t));
    if (finitePoints.length < 2) return null;
    let tMin = Infinity, tMax = -Infinity, vMin = Infinity, vMax = -Infinity;
    for (const p of finitePoints) {
      tMin = Math.min(tMin, p.t); tMax = Math.max(tMax, p.t);
      vMin = Math.min(vMin, p.v); vMax = Math.max(vMax, p.v);
    }
    if (vMin === vMax) { vMin -= 1; vMax += 1; }
    const padV = (vMax - vMin) * 0.08;
    vMin -= padV; vMax += padV;
    const innerW = Math.max(10, width - PAD.left - PAD.right);
    const innerH = height - PAD.top - PAD.bottom;
    const x = (t: number) => PAD.left + ((t - tMin) / Math.max(1, tMax - tMin)) * innerW;
    const y = (v: number) => PAD.top + (1 - (v - vMin) / (vMax - vMin)) * innerH;
    return { tMin, tMax, vMin, vMax, x, y, innerW, innerH };
  }, [series, bands, markers, width, height]);

  if (!geometry) {
    return <div className="ds-chart ds-chart__empty" style={{ height }} ref={ref}>{empty ?? "Not enough data yet"}</div>;
  }
  const { x, y, vMin, vMax, tMin, tMax, innerH } = geometry;
  const path = (points: Point[]) => {
    let d = "";
    let pen = false;
    for (const p of points) {
      if (!Number.isFinite(p.v)) { pen = false; continue; }
      d += `${pen ? "L" : "M"}${x(p.t).toFixed(1)},${y(p.v).toFixed(1)}`;
      pen = true;
    }
    return d;
  };
  const yTicks = niceTicks(vMin, vMax, 4);
  const xTicks = niceTicks(tMin, tMax, Math.max(2, Math.floor(width / 140))).filter(t => t >= tMin && t <= tMax);
  const base = series[0]?.points.filter(p => Number.isFinite(p.v)) ?? [];
  const hoverPoint = hover != null ? base[hover] : null;

  const onMove = (event: PointerEvent<SVGSVGElement>) => {
    if (!base.length) return;
    const rect = event.currentTarget.getBoundingClientRect();
    const px = event.clientX - rect.left;
    let best = 0;
    let bestDist = Infinity;
    for (let i = 0; i < base.length; i += 1) {
      const dist = Math.abs(x(base[i].t) - px);
      if (dist < bestDist) { bestDist = dist; best = i; }
    }
    setHover(best);
  };

  const valueAt = (points: Point[], t: number) => {
    let best: Point | null = null;
    for (const p of points) if (p.t <= t && Number.isFinite(p.v)) best = p;
    return best?.v;
  };

  const tipLeft = hoverPoint ? Math.min(width - 170, Math.max(0, x(hoverPoint.t) + 12)) : 0;

  return (
    <div className="ds-chart" ref={ref} style={{ height }}>
      <svg width={width} height={height} role="img" aria-label={label} onPointerMove={onMove} onPointerLeave={() => setHover(null)}>
        <defs>
          {series.filter(s => s.area).map(s => (
            <linearGradient key={s.key} id={`${gradientBase}-${s.key}`} x1="0" x2="0" y1="0" y2="1">
              <stop offset="0%" stopColor={s.color} stopOpacity={0.32} />
              <stop offset="100%" stopColor={s.color} stopOpacity={0} />
            </linearGradient>
          ))}
        </defs>
        {yTicks.map(v => (
          <g key={v}>
            <line className={v === 0 ? "ds-chart__zero" : "ds-chart__grid"} x1={PAD.left} x2={width - PAD.right + 8} y1={y(v)} y2={y(v)} />
            <text className="ds-chart__axis" x={width - PAD.right + 14} y={y(v) + 4}>{format(v)}</text>
          </g>
        ))}
        {xTicks.map(t => (
          <text key={t} className="ds-chart__axis" x={x(t)} y={height - 6} textAnchor="middle">{formatTime(t)}</text>
        ))}
        {bands.map(band => {
          const upper = band.upper.filter(p => Number.isFinite(p.v));
          const lower = band.lower.filter(p => Number.isFinite(p.v));
          if (upper.length < 2 || lower.length < 2) return null;
          const d = `${path(upper)}L${lower.slice().reverse().map(p => `${x(p.t).toFixed(1)},${y(p.v).toFixed(1)}`).join("L")}Z`;
          return <path key={band.label} className="ds-chart__band" d={d} fill={band.color} />;
        })}
        {series.map(s => {
          const points = s.points.filter(p => Number.isFinite(p.v));
          if (points.length < 2) return null;
          const line = path(points);
          const last = points[points.length - 1];
          return (
            <g key={s.key}>
              {s.area ? (
                <path
                  d={`${line}L${x(last.t).toFixed(1)},${(PAD.top + innerH).toFixed(1)}L${x(points[0].t).toFixed(1)},${(PAD.top + innerH).toFixed(1)}Z`}
                  fill={`url(#${gradientBase}-${s.key})`}
                />
              ) : null}
              <path className={cx("ds-chart__line", s.dashed && "ds-chart__line--dashed")} d={line} stroke={s.color} />
              {!s.dashed ? (
                <>
                  <circle className="ds-chart__end-halo" cx={x(last.t)} cy={y(last.v)} r={7} fill={s.color} />
                  <circle cx={x(last.t)} cy={y(last.v)} r={3.5} fill={s.color} />
                </>
              ) : null}
            </g>
          );
        })}
        {markers.map(m => {
          const cx = x(m.t);
          const cy = y(m.v);
          const d = m.dir === "up"
            ? `M${cx},${cy - 4}L${cx + 4.5},${cy + 3.5}L${cx - 4.5},${cy + 3.5}Z`
            : `M${cx},${cy + 4}L${cx + 4.5},${cy - 3.5}L${cx - 4.5},${cy - 3.5}Z`;
          return <path key={m.key} className="ds-chart__marker" d={d} fill={m.color}><title>{m.label}</title></path>;
        })}
        {hoverPoint ? (
          <g>
            <line className="ds-chart__cursor" x1={x(hoverPoint.t)} x2={x(hoverPoint.t)} y1={PAD.top} y2={PAD.top + innerH} />
            {series.map(s => {
              const v = valueAt(s.points, hoverPoint.t);
              return v == null ? null : <circle key={s.key} cx={x(hoverPoint.t)} cy={y(v)} r={3.5} fill={s.color} stroke="var(--color-surface)" strokeWidth={2} />;
            })}
          </g>
        ) : null}
      </svg>
      {hoverPoint ? (
        <div className="ds-chart__tip" style={{ left: tipLeft }}>
          <div className="ds-chart__tip-time">{formatTime(hoverPoint.t)} UTC</div>
          {series.map(s => {
            const v = valueAt(s.points, hoverPoint.t);
            return v == null ? null : (
              <div className="ds-chart__tip-row" key={s.key}>
                <span className="ds-swatch ds-swatch--line" style={{ "--swatch": s.color } as CSSProperties} />
                {s.label}
                <b>{format(v)}</b>
              </div>
            );
          })}
        </div>
      ) : null}
    </div>
  );
}

export interface LegendItem { label: string; color: string; kind?: "line" | "dashed" | "band" | "box" }

export function Legend({ items }: { items: LegendItem[] }) {
  return (
    <div className="ds-legend">
      {items.map(item => (
        <span className="ds-legend__item" key={item.label}>
          <span className={cx("ds-swatch", item.kind && item.kind !== "box" && `ds-swatch--${item.kind}`)} style={{ "--swatch": item.color } as CSSProperties} />
          {item.label}
        </span>
      ))}
    </div>
  );
}

/** A tiny trend line; `baseline` draws a dashed reference, usually zero. */
export function Sparkline({ values, width = 96, height = 24, tone, baseline }: {
  values: number[];
  width?: number;
  height?: number;
  tone?: "pos" | "neg" | "accent" | "";
  baseline?: number;
}) {
  const clean = values.filter(Number.isFinite);
  if (clean.length < 2) return <svg className="ds-spark" width={width} height={height} aria-hidden="true" />;
  let min = Math.min(...clean);
  let max = Math.max(...clean);
  if (baseline != null) { min = Math.min(min, baseline); max = Math.max(max, baseline); }
  if (min === max) { min -= 1; max += 1; }
  const x = (i: number) => (i / (clean.length - 1)) * width;
  const y = (v: number) => 2 + (1 - (v - min) / (max - min)) * (height - 4);
  const d = clean.map((v, i) => `${i ? "L" : "M"}${x(i).toFixed(1)},${y(v).toFixed(1)}`).join("");
  return (
    <svg className={cx("ds-spark", tone && `ds-spark--${tone}`)} width={width} height={height} aria-hidden="true">
      {baseline != null ? <line x1={0} x2={width} y1={y(baseline)} y2={y(baseline)} /> : null}
      <path d={d} />
    </svg>
  );
}

export interface Bar { key: string; label: string; value: number | null }

/** Bars around a zero line, positive up and negative down, each with its value. */
export function BarChart({ bars, height = 220, format, label }: {
  bars: Bar[];
  height?: number;
  format: (value: number) => string;
  label: string;
}) {
  const values = bars.map(bar => bar.value).filter((v): v is number => v != null && Number.isFinite(v));
  if (!values.length) return <div className="ds-chart ds-chart__empty" style={{ height }}>Not enough data yet</div>;
  const max = Math.max(...values, 0);
  const min = Math.min(...values, 0);
  const span = max - min || 1;
  const zero = (max / span) * 100;
  return (
    <div className="ds-bars" style={{ height }} role="img" aria-label={label}>
      <div className="ds-bars__plot">
        <span className="ds-bars__zero" style={{ top: `${zero}%` }} />
        {bars.map(bar => {
          const v = bar.value;
          const ok = v != null && Number.isFinite(v);
          const size = ok ? (Math.abs(v) / span) * 100 : 0;
          return (
            <div className="ds-bars__slot" key={bar.key}>
              {ok ? (
                <>
                  <span className={cx("ds-bars__bar", v >= 0 ? "ds-bars__bar--pos" : "ds-bars__bar--neg")} style={v >= 0 ? { bottom: `${100 - zero}%`, height: `${size}%` } : { top: `${zero}%`, height: `${size}%` }} />
                  <span className={cx("ds-bars__value", v >= 0 ? "pos" : "neg")} style={v >= 0 ? { bottom: `calc(${100 - zero + size}% + 4px)` } : { top: `calc(${zero + size}% + 4px)` }}>{format(v)}</span>
                </>
              ) : null}
            </div>
          );
        })}
      </div>
      <div className="ds-bars__labels">
        {bars.map(bar => <span key={bar.key}>{bar.label}</span>)}
      </div>
    </div>
  );
}
