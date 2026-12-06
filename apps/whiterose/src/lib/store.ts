// Application state: what the backend sent, what the operator chose, and the
// small amount of history the console keeps itself for trend lines.
//
// Updates are grouped by topic and flushed once per animation frame; a
// component re-renders only when a topic it reads has changed (`useTopics`).

import { useSyncExternalStore } from "react";
import {
  AlertClock, countsAsError, strategyAlerts, worstSeverity, SEVERITY_RANK, ERROR_WINDOW_MS,
} from "./health.ts";
import type { Alert, Book, Feed, History, LogLine, Order, Severity, Snapshot, Strategy } from "./types.ts";

export type Topic =
  | "status" | "strategies" | "books" | "instruments" | "alerts" | "log" | "history" | "tick" | "prefs";

const PREFS_KEY = "whiterose.prefs.v2";
const LOG_LIMIT = 1500;
const SAMPLE_LIMIT = 300; // one per second: five minutes of trend
const MID_LIMIT = 1800; // one per second: thirty minutes of price

export type TableView = "overview" | "risk" | "execution" | "markouts";
export type StrategyTab = "performance" | "orders" | "log" | "controls";

export interface Prefs {
  theme: "dark" | "light";
  selected: string | null;
  tableView: TableView;
  sort: { key: string; dir: 1 | -1 };
  strategyTab: StrategyTab;
  chartRange: number;
  workspace: { instrument: string }[];
  levels: number;
  bookLevels: number;
  /** Strategy books: the traded book wide with references lean, or all the same. */
  booksLayout: "focus" | "even";
  sidebarCollapsed: boolean;
  /** The strategy side panel folded to a strip of icons. */
  railCollapsed: boolean;
  /** Width of the open side panel, in CSS pixels. */
  railWidth: number;
}

export const RAIL_WIDTH = { min: 280, max: 520, initial: 340 } as const;

const DEFAULT_PREFS: Prefs = {
  theme: "dark",
  selected: null,
  tableView: "overview",
  sort: { key: "severity", dir: 1 },
  strategyTab: "performance",
  chartRange: 60 * 60 * 1000,
  workspace: [],
  levels: 12,
  bookLevels: 8,
  booksLayout: "focus",
  sidebarCollapsed: false,
  railCollapsed: false,
  railWidth: RAIL_WIDTH.initial,
};

function loadPrefs(): Prefs {
  try {
    return { ...DEFAULT_PREFS, ...JSON.parse(localStorage.getItem(PREFS_KEY) || "{}") };
  } catch {
    return { ...DEFAULT_PREFS };
  }
}

/** Drops stored values this version no longer understands. */
function validPrefs(prefs: Prefs): Prefs {
  const out = { ...prefs };
  if (!["performance", "orders", "log", "controls"].includes(out.strategyTab)) out.strategyTab = DEFAULT_PREFS.strategyTab;
  if (!["overview", "risk", "execution", "markouts"].includes(out.tableView)) out.tableView = DEFAULT_PREFS.tableView;
  if (!Array.isArray(out.workspace)) out.workspace = [];
  if (out.booksLayout !== "focus" && out.booksLayout !== "even") out.booksLayout = DEFAULT_PREFS.booksLayout;
  const width = Number(out.railWidth);
  out.railWidth = Number.isFinite(width) ? Math.min(RAIL_WIDTH.max, Math.max(RAIL_WIDTH.min, width)) : RAIL_WIDTH.initial;
  return out;
}

export interface Sample {
  t: number;
  pnl: number;
  drawdown: number;
  position: number;
  fills: number;
  volume: number;
  rejects: number;
  orders: number;
}

export interface MidSample { t: number; mid: number; fv: number | null }

export type ConnectionState = "connecting" | "live" | "degraded" | "down";

export const state = {
  connection: { state: "connecting" as ConnectionState, message: "Connecting…", lastEventMs: null as number | null },
  serverOffsetMs: 0,
  instruments: new Set<string>(),
  feeds: new Map<string, Feed>(),
  books: new Map<string, Book>(),
  strategies: new Map<string, Strategy>(),
  samples: new Map<string, Sample[]>(),
  history: new Map<string, History & { loadedAt: number }>(),
  logs: new Map<string, LogLine[]>(),
  unreadErrors: new Map<string, number>(),
  errorTimes: new Map<string, number[]>(),
  /** Mid price and first fair value per market, one sample a second. */
  mids: new Map<string, MidSample[]>(),
  /** Our fills per strategy, newest last, kept beyond the backend's short window. */
  fillTape: new Map<string, Order[]>(),
  alerts: [] as Alert[],
  alertsByStrategy: new Map<string, Alert[]>(),
  prefs: validPrefs(loadPrefs()),
};

// ---------- change notification ----------

const versions = new Map<Topic, number>();
const listeners = new Set<() => void>();
const dirty = new Set<Topic>();
let scheduled = false;

function flush() {
  scheduled = false;
  for (const topic of dirty) versions.set(topic, (versions.get(topic) ?? 0) + 1);
  dirty.clear();
  for (const listener of listeners) listener();
}

/** Marks topics as changed; components reading them redraw on the next frame. */
export function invalidate(...topics: Topic[]) {
  for (const topic of topics) dirty.add(topic);
  if (scheduled) return;
  scheduled = true;
  requestAnimationFrame(flush);
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** Re-renders the calling component when any of `topics` changes. */
export function useTopics(...topics: Topic[]): void {
  useSyncExternalStore(subscribe, () => topics.map(topic => versions.get(topic) ?? 0).join("."));
}

// ---------- clock and preferences ----------

export function now(): number {
  return Date.now() - state.serverOffsetMs;
}

export function setPref<K extends keyof Prefs>(key: K, value: Prefs[K]) {
  state.prefs = { ...state.prefs, [key]: value };
  try {
    localStorage.setItem(PREFS_KEY, JSON.stringify(state.prefs));
  } catch {
    // Storage can be unavailable; preferences then last for the session.
  }
  invalidate("prefs");
}

// ---------- backend updates ----------

export function applySnapshot(snapshot: Snapshot) {
  const topics: Topic[] = ["status", "alerts"];
  if (Number.isFinite(snapshot.now_unix_ms)) {
    state.serverOffsetMs = Date.now() - Number(snapshot.now_unix_ms);
  }
  if (snapshot.status) {
    const connected = snapshot.status.connection === "connected";
    state.connection = {
      state: connected ? "live" : "degraded",
      message: snapshot.status.message || snapshot.status.connection || "",
      lastEventMs: Date.now(),
    };
  } else {
    state.connection = { ...state.connection, lastEventMs: Date.now() };
  }
  for (const instrument of snapshot.available_instruments ?? []) {
    if (!state.instruments.has(instrument)) {
      state.instruments.add(instrument);
      topics.push("instruments");
    }
  }
  for (const feed of snapshot.feeds ?? []) {
    state.feeds.set(feed.instrument, feed);
    state.instruments.add(feed.instrument);
  }
  if (Array.isArray(snapshot.books)) {
    for (const book of snapshot.books) {
      book.previousMid = state.books.get(book.instrument)?.mid ?? null;
      state.books.set(book.instrument, book);
      state.instruments.add(book.instrument);
    }
    topics.push("books");
  }
  if (Array.isArray(snapshot.strategies)) {
    for (const strategy of snapshot.strategies) {
      state.strategies.set(strategy.strategy_id, strategy);
      recordFills(strategy);
      for (const position of strategy.positions ?? []) state.instruments.add(position.instrument);
    }
    if (!state.prefs.selected && snapshot.strategies.length > 0) {
      setPref("selected", snapshot.strategies[0].strategy_id);
    }
    topics.push("strategies");
  }
  recomputeAlerts();
  invalidate(...topics);
}

const FILL_TAPE_LIMIT = 50;

const fillKey = (order: Order) =>
  `${order.side}|${order.instrument}|${order.price}|${order.created_timestamp}|${order.actor_id}|${order.filled_quantity}`;

/** Adds fills not seen before to the strategy's tape. */
function recordFills(strategy: Strategy) {
  const fresh = strategy.recently_filled_orders ?? [];
  if (!fresh.length) return;
  const tape = state.fillTape.get(strategy.strategy_id) ?? [];
  const seen = new Set(tape.map(fillKey));
  const added = fresh.filter(order => !seen.has(fillKey(order)));
  if (!added.length) return;
  const next = tape.concat(added).sort((a, b) => Number(a.updated_timestamp) - Number(b.updated_timestamp));
  state.fillTape.set(strategy.strategy_id, next.slice(-FILL_TAPE_LIMIT));
}

export function applyInstruments(update: { available_instruments?: string[] }) {
  for (const instrument of update.available_instruments ?? []) state.instruments.add(instrument);
  invalidate("instruments");
}

/** Whether the operator is reading this strategy's log right now. */
let readingLogOf: string | null = null;
export function setReadingLog(strategyId: string | null) {
  readingLogOf = strategyId;
  if (strategyId) markErrorsRead(strategyId);
}

export function applyLog(update: { strategy_id: string; lines?: LogLine[] }) {
  const id = update.strategy_id;
  const lines = update.lines ?? [];
  if (!id || lines.length === 0) return;
  const existing = state.logs.get(id) ?? [];
  const lastId = existing.length ? existing[existing.length - 1].id ?? -Infinity : -Infinity;
  const fresh = lines.filter(line => line.id == null || line.id > lastId);
  state.logs.set(id, existing.concat(fresh).slice(-LOG_LIMIT));
  const errorCount = fresh.filter(countsAsError).length;
  if (errorCount) {
    const times = state.errorTimes.get(id) ?? [];
    const t = now();
    for (let i = 0; i < errorCount; i += 1) times.push(t);
    state.errorTimes.set(id, times);
    if (readingLogOf !== id) state.unreadErrors.set(id, (state.unreadErrors.get(id) ?? 0) + errorCount);
    recomputeAlerts();
    invalidate("alerts", "strategies");
  }
  invalidate("log");
}

export function replaceLog(strategyId: string, lines: LogLine[]) {
  const streamed = state.logs.get(strategyId) ?? [];
  const firstStreamed = streamed.length ? streamed[0].id ?? Infinity : Infinity;
  const older = lines.filter(line => line.id == null || line.id < firstStreamed);
  state.logs.set(strategyId, older.concat(streamed).slice(-LOG_LIMIT));
  invalidate("log");
}

export function markErrorsRead(strategyId: string) {
  if (!state.unreadErrors.has(strategyId)) return;
  state.unreadErrors.delete(strategyId);
  recomputeAlerts();
  invalidate("alerts", "strategies");
}

export function setHistory(strategyId: string, history: History) {
  state.history.set(strategyId, { ...history, loadedAt: Date.now() });
  invalidate("history");
}

/** Replaces one strategy's status, e.g. with the one a control returned. */
export function putStrategy(strategy: Strategy) {
  state.strategies.set(strategy.strategy_id, { ...strategy, received_unix_ms: now() });
  recomputeAlerts();
  invalidate("strategies", "alerts");
}

/**
 * Once a second: keep a short trend of values the backend sends only as
 * current totals, and re-age telemetry.
 */
export function sample() {
  const t = now();
  for (const strategy of state.strategies.values()) {
    const id = strategy.strategy_id;
    const series = state.samples.get(id) ?? [];
    series.push({
      t,
      pnl: Number(strategy.pnl),
      drawdown: Number(strategy.drawdown),
      position: totalPosition(strategy) ?? 0,
      fills: Number(strategy.fills) || 0,
      volume: Number(strategy.fill_volume_quote) || 0,
      rejects: Number(strategy.rejects) || 0,
      orders: (strategy.active_orders ?? []).length,
    });
    if (series.length > SAMPLE_LIMIT) series.splice(0, series.length - SAMPLE_LIMIT);
    state.samples.set(id, series);
  }
  for (const [instrument, book] of state.books) {
    const mid = Number(book.mid);
    if (!Number.isFinite(mid) || book.valid === false) continue;
    const series = state.mids.get(instrument) ?? [];
    series.push({ t, mid, fv: fairValuesFor(instrument)[0]?.value ?? null });
    if (series.length > MID_LIMIT) series.splice(0, series.length - MID_LIMIT);
    state.mids.set(instrument, series);
  }
  const last = state.connection.lastEventMs;
  if (last && Date.now() - last > 5000 && state.connection.state === "live") {
    state.connection = { ...state.connection, state: "degraded", message: "No updates for 5 s" };
  }
  recomputeAlerts();
  invalidate("tick", "alerts", "status");
}

export function setDisconnected(message: string) {
  state.connection = { ...state.connection, state: "down", message };
  invalidate("status");
}

const alertClock = new AlertClock();

function recomputeAlerts() {
  const t = now();
  const all: Alert[] = [];
  state.alertsByStrategy = new Map();
  for (const strategy of state.strategies.values()) {
    const id = strategy.strategy_id;
    const times = (state.errorTimes.get(id) ?? []).filter(time => t - time <= ERROR_WINDOW_MS);
    state.errorTimes.set(id, times);
    const alerts = strategyAlerts(strategy, t, { recentErrors: times.length });
    state.alertsByStrategy.set(id, alerts);
    all.push(...alerts);
  }
  alertClock.stamp(all, t);
  state.alerts = all.sort((a, b) =>
    SEVERITY_RANK[a.severity] - SEVERITY_RANK[b.severity] || (a.since ?? 0) - (b.since ?? 0));
}

// ---------- derived values ----------

export function severityOf(strategyId: string): Severity {
  return worstSeverity(state.alertsByStrategy.get(strategyId) ?? []);
}

export function totalPosition(strategy: Strategy): number | null {
  const positions = strategy.positions ?? [];
  if (positions.length === 0) return null;
  return positions.reduce((sum, p) => sum + (Number(p.position) || 0), 0);
}

/** Markets the strategy trades on. */
export function tradedInstruments(strategy: Strategy | null | undefined): string[] {
  const set = new Set((strategy?.positions ?? []).map(p => p.instrument));
  for (const actor of strategy?.actors ?? []) if (actor.instrument) set.add(actor.instrument);
  return Array.from(set);
}

/**
 * Every market the strategy reads: traded ones first, then the references it
 * values them from (its status lists every feed it consumes).
 */
export function strategyInstruments(strategy: Strategy | null | undefined): string[] {
  const set = new Set(tradedInstruments(strategy));
  for (const feed of strategy?.feeds ?? []) if (feed.instrument) set.add(feed.instrument);
  return Array.from(set);
}

/** Instruments the stream must carry books for. */
export function wantedInstruments(focusedStrategy: string | null): Set<string> {
  const wanted = new Set(state.prefs.workspace.map(panel => panel.instrument));
  const strategy = focusedStrategy ? state.strategies.get(focusedStrategy) : null;
  for (const instrument of strategyInstruments(strategy)) wanted.add(instrument);
  return wanted;
}

const FILL_FADE_MS = 3000;

export interface OwnLevel {
  side: "buy" | "sell";
  price: unknown;
  remaining: number;
  filled: number;
  count: number;
  pending: number;
  fade: number;
}

/**
 * Our orders at each price of an instrument, across strategies: what rests,
 * what of it has filled, and orders that filled in the last few seconds (with
 * `fade` going from 1 to 0), so a fill stays visible where it happened.
 */
export function ownOrdersAt(instrument: string): Map<string, OwnLevel> {
  const levels = new Map<string, OwnLevel>();
  const level = (side: "buy" | "sell", price: unknown) => {
    const key = `${side}|${price}`;
    let entry = levels.get(key);
    if (!entry) {
      entry = { side, price, remaining: 0, filled: 0, count: 0, pending: 0, fade: 0 };
      levels.set(key, entry);
    }
    return entry;
  };
  const t = now();
  for (const strategy of state.strategies.values()) {
    for (const order of strategy.active_orders ?? []) {
      if (order.instrument !== instrument) continue;
      const entry = level(order.side, order.price);
      entry.remaining += Number(order.remaining_quantity) || 0;
      entry.filled += Number(order.filled_quantity) || 0;
      entry.count += 1;
      if (order.status === "pending_cancel" || order.status === "submitted") entry.pending += 1;
    }
    for (const order of strategy.recently_filled_orders ?? []) {
      if (order.instrument !== instrument) continue;
      const ageMs = t - Number(order.updated_timestamp) / 1e6;
      if (!(ageMs >= 0 && ageMs < FILL_FADE_MS)) continue;
      const entry = level(order.side, order.price);
      entry.filled += Number(order.filled_quantity) || 0;
      entry.fade = Math.max(entry.fade, 1 - ageMs / FILL_FADE_MS);
    }
  }
  return levels;
}

/** Fair values the strategies hold for an instrument. */
export function fairValuesFor(instrument: string) {
  const values: { value: number; actor: string; strategy: string }[] = [];
  for (const strategy of state.strategies.values()) {
    for (const actor of strategy.actors ?? []) {
      if (actor.instrument !== instrument || !actor.fair_value_is_valid) continue;
      const value = Number(actor.fair_value_number ?? actor.fair_value);
      if (Number.isFinite(value)) values.push({ value, actor: actor.actor_id, strategy: strategy.strategy_id });
    }
  }
  return values;
}

// ---------- session-only view state ----------

/** Choices that last for the session only. */
export const ui = {
  healthFilter: null as Severity | null,
};

export function setHealthFilter(filter: Severity | null) {
  ui.healthFilter = filter;
  invalidate("prefs");
}
