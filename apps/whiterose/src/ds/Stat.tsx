import type { ReactNode } from "react";
import { cx } from "./cx.ts";
import { Icon } from "./Icon.tsx";
import "./Stat.css";

export function StatGroup({ children, min = 150, label }: { children: ReactNode; min?: number; label?: string }) {
  return (
    <div className="ds-stats" style={{ ["--stat-min" as string]: `${min}px` }} role="group" aria-label={label}>
      {children}
    </div>
  );
}

export interface StatProps {
  label: ReactNode;
  value: ReactNode;
  /** Explains the figure; shown as a tooltip on the info icon. */
  info?: string;
  sub?: ReactNode;
  tone?: "pos" | "neg" | "warning" | "critical" | "";
  small?: boolean;
  /** Anything under the value: a meter, a trend line. */
  extra?: ReactNode;
}

export function Stat({ label, value, info, sub, tone, small, extra }: StatProps) {
  const toneClass = tone === "warning" ? "warning-text" : tone === "critical" ? "critical-text" : tone;
  return (
    <div className="ds-stat">
      <div className="ds-stat__label">
        {label}
        {info ? <span className="ds-stat__info" data-tip={info} aria-label={info} role="img" tabIndex={0}><Icon name="info" size={13} /></span> : null}
      </div>
      <div className={cx("ds-stat__value", small && "ds-stat__value--sm", toneClass)}>{value}</div>
      {sub != null && sub !== "" ? <div className="ds-stat__sub">{sub}</div> : null}
      {extra ? <div className="ds-stat__extra">{extra}</div> : null}
    </div>
  );
}
