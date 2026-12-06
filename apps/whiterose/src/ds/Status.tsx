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
  children: ReactNode;
}

export function Tag({ tone = "neutral", outline, caps, className, title, ...rest }: TagProps) {
  return <span className={cx("ds-tag", `ds-tag--${tone}`, outline && "ds-tag--outline", caps && "ds-tag--caps", className)} data-tip={title} {...rest} />;
}

export function Badge({ children, muted, title }: { children: ReactNode; muted?: boolean; title?: string }) {
  return <span className={cx("ds-badge", muted && "ds-badge--muted")} data-tip={title}>{children}</span>;
}

export function Kbd({ children }: { children: ReactNode }) {
  return <kbd className="ds-kbd">{children}</kbd>;
}
