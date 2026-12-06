// What needs an operator's attention. Pure functions of strategy status, so
// the same rules can be tested without a browser.

import type { Alert, Feed, LogLine, Severity, Strategy } from "./types.ts";

export const TELEMETRY_STALE_MS = 3000;
export const TELEMETRY_OFFLINE_MS = 10000;

/** Drawdown, as a share of the limit that acts on it, from which we warn. */
export const DRAWDOWN_WARN_SHARE = 0.75;

/** Errors within `ERROR_WINDOW_MS` from which the log becomes an alert. */
export const ERROR_BURST = 5;
export const ERROR_WINDOW_MS = 60_000;

// A cancel or modify refused because the order had already filled is an
// error in the log but not a problem: a quoting strategy races its own fills.
const FILL_RACE_KINDS = new Set(["cancel_reject", "modify_reject"]);
const FILL_RACE_REASONS = new Set(["order_already_filled", "replaced_order_gone"]);

export const SEVERITY_RANK: Record<Severity, number> = { critical: 0, warning: 1, ok: 2 };

export type TelemetryState = "online" | "stale" | "offline" | "unknown";

export interface Telemetry { state: TelemetryState; label: string; ageMs: number | null }

export function telemetry(strategy: Strategy | null | undefined, nowMs: number): Telemetry {
  const received = Number(strategy?.received_unix_ms ?? 0);
  if (!Number.isFinite(received) || received <= 0) {
    return { state: "unknown", label: "Unknown", ageMs: null };
  }
  const ageMs = Math.max(0, nowMs - received);
  if (ageMs <= TELEMETRY_STALE_MS) return { state: "online", label: "Online", ageMs };
  if (ageMs <= TELEMETRY_OFFLINE_MS) return { state: "stale", label: "Stale", ageMs };
  return { state: "offline", label: "Offline", ageMs };
}

export function countsAsError(line: LogLine | null | undefined): boolean {
  if (line?.level !== "error") return false;
  return !(FILL_RACE_KINDS.has(line.kind ?? "") && FILL_RACE_REASONS.has(line.reject_reason ?? ""));
}

/** Markouts net of fees, keyed by horizon in seconds. */
export function netMarkouts(strategy: Strategy | null | undefined): Map<number, number> {
  const out = new Map<number, number>();
  for (const entry of strategy?.markouts ?? []) {
    const markout = Number(entry?.markout_quote);
    if (entry?.markout_quote == null || !Number.isFinite(markout)) continue;
    const fee = Number(entry?.fee_quote);
    out.set(Number(entry.horizon_seconds), markout - (Number.isFinite(fee) ? fee : 0));
  }
  return out;
}

export function isReduceMode(mode: unknown): boolean {
  return typeof mode === "string" && mode.startsWith("ReducePosition");
}

export function feedProblems(feed: Feed): string[] {
  const problems: string[] = [];
  if (feed.crossed) problems.push("crossed");
  if (feed.gapped) problems.push("gapped");
  if (feed.stale) problems.push("stale");
  if (problems.length === 0 && feed.valid === false) problems.push("invalid");
  return problems;
}

/** Drawdown level against the limits: "critical" near shutdown, "warning" near reduce. */
export function drawdownLevel(strategy: Strategy): Severity {
  const drawdown = Number(strategy.drawdown);
  const shutdown = Number(strategy.drawdown_shutdown);
  const reduce = Number(strategy.drawdown_reduce);
  if (!Number.isFinite(drawdown) || drawdown <= 0) return "ok";
  if (shutdown > 0 && drawdown >= shutdown * DRAWDOWN_WARN_SHARE) return "critical";
  if (reduce > 0 && drawdown >= reduce * DRAWDOWN_WARN_SHARE) return "warning";
  return "ok";
}

export interface AlertContext { recentErrors?: number }

/**
 * Every condition on one strategy that an operator should see, worst first.
 * `context.recentErrors` is the count of errors in the last minute.
 */
export function strategyAlerts(strategy: Strategy, nowMs: number, context: AlertContext = {}): Alert[] {
  const id = strategy.strategy_id;
  const alerts: Alert[] = [];
  const add = (key: string, severity: Severity, title: string, detail: string) =>
    alerts.push({ key: `${id}|${key}`, strategyId: id, severity, title, detail });

  const tele = telemetry(strategy, nowMs);
  if (tele.state === "offline") {
    add("telemetry", "critical", "Telemetry lost", "No status from the strategy for over 10 s");
  } else if (tele.state === "stale") {
    add("telemetry", "warning", "Telemetry delayed", "Last status is more than 3 s old");
  }

  for (const feed of strategy.feeds ?? []) {
    const problems = feedProblems(feed);
    if (problems.length === 0) continue;
    add(`feed:${feed.instrument}`, "critical", `Feed ${problems.join(", ")}`,
      `${feed.instrument}: the strategy cannot trust this book`);
  }
  if (strategy.feeds_valid === false && !(strategy.feeds ?? []).some(f => feedProblems(f).length)) {
    add("feeds", "critical", "Feeds invalid", "The strategy reports an invalid feed");
  }

  const drawdown = Number(strategy.drawdown);
  const shutdown = Number(strategy.drawdown_shutdown);
  const reduce = Number(strategy.drawdown_reduce);
  const level = drawdownLevel(strategy);
  if (level === "critical") {
    add("drawdown", "critical", drawdown >= shutdown ? "Over shutdown limit" : "Near shutdown limit",
      `Drawdown ${drawdown.toFixed(2)} of ${shutdown} shutdown`);
  } else if (level === "warning") {
    add("drawdown", "warning", drawdown >= reduce ? "Over reduce limit" : "Near reduce limit",
      `Drawdown ${drawdown.toFixed(2)} of ${reduce} reduce`);
  }

  if (strategy.mode === "Stopped") {
    add("mode", "warning", "Stopped", "The strategy is not quoting");
  } else if (isReduceMode(strategy.mode)) {
    add("mode", "warning", "Reducing position", "Only orders that reduce the position are placed");
  }

  if (strategy.pnl_mark_valid === false) {
    add("pnl-mark", "warning", "PnL mark invalid", "PnL and markouts cannot be trusted right now");
  }

  // Single rejects are routine for a quoting strategy; only a burst is news.
  const recent = Number(context.recentErrors || 0);
  if (recent >= ERROR_BURST) {
    add("errors", "warning", "Error burst", `${recent} errors in the last minute`);
  }

  return alerts.sort((a, b) => SEVERITY_RANK[a.severity] - SEVERITY_RANK[b.severity]);
}

export function worstSeverity(alerts: Alert[]): Severity {
  if (alerts.some(alert => alert.severity === "critical")) return "critical";
  if (alerts.some(alert => alert.severity === "warning")) return "warning";
  return "ok";
}

/** Remembers when each alert first fired, so the list can say "for 2m". */
export class AlertClock {
  since = new Map<string, number>();

  stamp(alerts: Alert[], nowMs: number): Alert[] {
    const active = new Set<string>();
    for (const alert of alerts) {
      active.add(alert.key);
      if (!this.since.has(alert.key)) this.since.set(alert.key, nowMs);
      alert.since = this.since.get(alert.key);
    }
    for (const key of this.since.keys()) {
      if (!active.has(key)) this.since.delete(key);
    }
    return alerts;
  }
}
