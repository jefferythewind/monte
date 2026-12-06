import test from "node:test";
import assert from "node:assert/strict";
import {
  telemetry, strategyAlerts, worstSeverity, netMarkouts, countsAsError, AlertClock, drawdownLevel,
} from "../src/lib/health.ts";
import type { Alert } from "../src/lib/types.ts";

const NOW = 1_800_000_000_000;

function strategy(overrides = {}) {
  return {
    strategy_id: "Strategy:a",
    received_unix_ms: NOW - 500,
    mode: "Normal",
    drawdown: 0,
    drawdown_reduce: 100,
    drawdown_shutdown: 400,
    pnl_mark_valid: true,
    feeds_valid: true,
    feeds: [{ instrument: "X.Y", valid: true, stale: false, crossed: false, gapped: false }],
    ...overrides,
  };
}

test("telemetry ages through online, stale and offline", () => {
  assert.equal(telemetry(strategy(), NOW).state, "online");
  assert.equal(telemetry(strategy({ received_unix_ms: NOW - 5000 }), NOW).state, "stale");
  assert.equal(telemetry(strategy({ received_unix_ms: NOW - 20000 }), NOW).state, "offline");
  assert.equal(telemetry(strategy({ received_unix_ms: 0 }), NOW).state, "unknown");
});

test("a healthy strategy raises nothing", () => {
  const alerts = strategyAlerts(strategy(), NOW);
  assert.deepEqual(alerts, []);
  assert.equal(worstSeverity(alerts), "ok");
});

test("a crossed feed is critical and names the instrument", () => {
  const alerts = strategyAlerts(strategy({
    feeds_valid: false,
    feeds: [{ instrument: "X.Y", valid: false, crossed: true, stale: false, gapped: false }],
  }), NOW);
  assert.equal(alerts.length, 1);
  assert.equal(alerts[0].severity, "critical");
  assert.match(alerts[0].title, /crossed/);
  assert.match(alerts[0].detail, /X\.Y/);
});

test("drawdown warns near reduce and is critical near shutdown", () => {
  const nearReduce = strategyAlerts(strategy({ drawdown: 80 }), NOW);
  assert.equal(nearReduce[0].severity, "warning");
  const nearShutdown = strategyAlerts(strategy({ drawdown: 320 }), NOW);
  assert.equal(nearShutdown[0].severity, "critical");
  assert.equal(strategyAlerts(strategy({ drawdown: 50 }), NOW).length, 0);
});

test("reduce and stopped modes warn, worst alerts sort first", () => {
  const alerts = strategyAlerts(strategy({ mode: "ReducePositionPaused", received_unix_ms: NOW - 60000 }), NOW);
  assert.deepEqual(alerts.map(a => a.severity), ["critical", "warning"]);
  assert.equal(strategyAlerts(strategy({ mode: "Stopped" }), NOW)[0].title, "Stopped");
});

test("only a burst of errors raises an alert", () => {
  assert.equal(strategyAlerts(strategy(), NOW, { recentErrors: 4 }).length, 0);
  const alerts = strategyAlerts(strategy(), NOW, { recentErrors: 5 });
  assert.equal(alerts[0].title, "Error burst");
  assert.match(alerts[0].detail, /5 errors in the last minute/);
});

test("markouts are net of fees", () => {
  const mo = netMarkouts({ strategy_id: "s", markouts: [{ horizon_seconds: 16, markout_quote: 10, fee_quote: 2.5 }] });
  assert.equal(mo.get(16), 7.5);
});

test("a cancel that lost the race with its fill is not an error", () => {
  assert.equal(countsAsError({ level: "error", kind: "cancel_reject", reject_reason: "order_already_filled" }), false);
  assert.equal(countsAsError({ level: "error", kind: "submit_reject", reject_reason: "tick" }), true);
  assert.equal(countsAsError({ level: "info", kind: "submit" }), false);
});

test("alert clock keeps the first time an alert fired until it clears", () => {
  const clock = new AlertClock();
  const alert = (): Alert[] => [{ key: "a|x", strategyId: "a", severity: "warning", title: "t", detail: "d" }];
  assert.equal(clock.stamp(alert(), 100)[0].since, 100);
  assert.equal(clock.stamp(alert(), 200)[0].since, 100);
  clock.stamp([], 300);
  assert.equal(clock.stamp(alert(), 400)[0].since, 400);
});

test("drawdown level warns near reduce and is critical near shutdown", () => {
  const at = (drawdown: number) => drawdownLevel({ strategy_id: "s", drawdown, drawdown_reduce: 40, drawdown_shutdown: 100 });
  assert.equal(at(0), "ok");
  assert.equal(at(29), "ok");
  assert.equal(at(30), "warning");
  assert.equal(at(74), "warning");
  assert.equal(at(75), "critical");
});
