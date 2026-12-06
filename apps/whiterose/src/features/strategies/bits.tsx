// Small pieces that describe a strategy the same way everywhere.

import { StatusDot, Tag } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { telemetry } from "../../lib/health.ts";
import { now } from "../../lib/store.ts";
import type { Severity, Strategy } from "../../lib/types.ts";
import { MarketStack } from "../assets/MarketIdentity.tsx";
import { parseMarket } from "../../lib/market.ts";
import "./strategies.css";

export const SEVERITY_LABEL: Record<Severity, string> = { critical: "Critical", warning: "Warning", ok: "Healthy" };

export function SeverityDot({ severity }: { severity: Severity }) {
  return <StatusDot tone={severity} title={SEVERITY_LABEL[severity]} />;
}

export function TelemetryLabel({ strategy }: { strategy: Strategy }) {
  const tele = telemetry(strategy, now());
  const tone = tele.state === "online" ? "ok" : tele.state === "stale" ? "warning" : tele.state === "offline" ? "critical" : "neutral";
  return (
    <span className={`telemetry telemetry--${tele.state}`} data-tip={`Last status ${tele.ageMs == null ? "never" : f.age(tele.ageMs)}`}>
      <StatusDot tone={tone} pulse={tele.state === "online"} />
      {tele.label}
    </span>
  );
}

export function ModeTag({ mode }: { mode: unknown }) {
  const tone = mode === "Normal" ? "ok" : mode === "Stopped" ? "critical" : "warning";
  return <Tag tone={tone}>{f.modeLabel(mode)}</Tag>;
}

export function StrategyTitle({ strategy, markets }: { strategy: Strategy; markets: string[] }) {
  return (
    <span className="strategy-title">
      <MarketStack instruments={markets} />
      <span className="strategy-title__text">
        <span className="strategy-title__name">{f.strategyName(strategy.strategy_id)}</span>
        <span className="strategy-title__markets">{markets.map(m => parseMarket(m).pair).join(" · ")}</span>
      </span>
    </span>
  );
}
