import type { HTMLAttributes, ReactNode } from "react";
import { cx } from "./cx.ts";
import "./Status.css";

export type StatusTone = "ok" | "warning" | "critical" | "accent" | "neutral";

export function StatusDot({ tone = "neutral", pulse, title }: { tone?: StatusTone; pulse?: boolean; title?: string }) {
  return <span className={cx("ds-dot", `ds-dot--${tone}`, pulse && "ds-dot--pulse")} data-tip={title} role={title ? "img" : undefined} aria-label={title} />;
}

export interface TagProps extends HTMLAttributes<HTMLSpanElement> {
  tone?: "neutral" | "accent" | "ok" | "warning" | "critical" | "bid" | "ask";
  outline?: boolean;
  caps?: boolean;
  /** A neutral tag led by a small dot in this colour: the hue marks the side without filling the tag. */
  dot?: "bid" | "ask" | "accent" | "muted";
  children: ReactNode;
}

export function Tag({ tone = "neutral", outline, caps, dot, className, title, children, ...rest }: TagProps) {
  return (
    <span className={cx("ds-tag", `ds-tag--${tone}`, outline && "ds-tag--outline", caps && "ds-tag--caps", className)} data-tip={title} {...rest}>
      {dot ? <span className={cx("ds-tag__dot", `ds-tag__dot--${dot}`)} aria-hidden="true" /> : null}
      {children}
    </span>
  );
}

/** A count. Critical by default; `tone` for a warning or a neutral one (`muted` is the same as neutral). */
export function Badge({ children, muted, tone = muted ? "neutral" : "critical", title, className }: {
  children: ReactNode;
  muted?: boolean;
  tone?: "critical" | "warning" | "neutral";
  title?: string;
  className?: string;
}) {
  return <span className={cx("ds-badge", tone !== "critical" && `ds-badge--${tone === "neutral" ? "muted" : tone}`, className)} data-tip={title}>{children}</span>;
}

export function Kbd({ children }: { children: ReactNode }) {
  return <kbd className="ds-kbd">{children}</kbd>;
}
