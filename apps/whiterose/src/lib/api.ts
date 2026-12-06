// The only module that talks to the backend. Everything else receives plain
// data through the handlers given to `createStream`, so a desktop shell can
// swap this transport without touching the views.

import type { ControlPayload, History, LogLine, Snapshot, Strategy } from "./types.ts";

declare const __WHITEROSE__: { controlsEnabled: boolean; backendLabel: string; backendUrl: string };

const config = typeof __WHITEROSE__ === "undefined"
  ? { controlsEnabled: false, backendLabel: "", backendUrl: "" }
  : __WHITEROSE__;
const base = String(config.backendUrl || "").replace(/\/+$/, "");

export const controlsEnabled = config.controlsEnabled === true;
export const backendLabel = config.backendLabel || window.location.host;

const url = (path: string) => `${base}${path}`;

export interface StreamHandlers {
  snapshot: (data: Snapshot) => void;
  log: (data: { strategy_id: string; lines?: LogLine[] }) => void;
  instruments: (data: { available_instruments?: string[] }) => void;
  open?: () => void;
  error?: () => void;
}

/**
 * Opens the event stream for the given ladder instruments. Calling `open`
 * again with a different set replaces the stream, as the backend sends books
 * only for the instruments a stream asks for.
 */
export function createStream(handlers: StreamHandlers) {
  let source: EventSource | null = null;
  let key: string | null = null;

  function open(instruments: Iterable<string>) {
    const next = Array.from(new Set(instruments)).sort().join(",");
    if (next === key && source) return;
    key = next;
    source?.close();
    source = new EventSource(url(`/events?instruments=${encodeURIComponent(next)}`));
    const json = <T,>(handler: (data: T) => void) => (event: MessageEvent) => {
      try {
        handler(JSON.parse(event.data) as T);
      } catch (error) {
        console.error("bad event", error);
      }
    };
    for (const name of ["snapshot", "books", "status", "strategies"]) {
      source.addEventListener(name, json(handlers.snapshot) as EventListener);
    }
    source.addEventListener("strategy_log", json(handlers.log) as EventListener);
    source.addEventListener("instruments", json(handlers.instruments) as EventListener);
    source.addEventListener("open", () => handlers.open?.());
    source.onerror = () => handlers.error?.();
  }

  return {
    open,
    close: () => {
      source?.close();
      source = null;
      key = null;
    },
  };
}

async function getJson<T>(path: string): Promise<T> {
  const response = await fetch(url(path));
  if (!response.ok) throw new Error(`${path}: HTTP ${response.status}`);
  return response.json() as Promise<T>;
}

export function fetchHistory(strategyId: string): Promise<History> {
  return getJson(`/strategy-history?strategy_id=${encodeURIComponent(strategyId)}`);
}

export function fetchLog(strategyId: string): Promise<{ lines?: LogLine[] }> {
  return getJson(`/strategy-log?strategy_id=${encodeURIComponent(strategyId)}`);
}

export interface ControlResult { accepted: boolean; message: string; status: Strategy | null }

/** Sends one control command. */
export async function sendControl(strategyId: string, payload: ControlPayload): Promise<ControlResult> {
  if (!controlsEnabled) {
    return { accepted: false, message: "Controls are disabled in this console", status: null };
  }
  const response = await fetch(url("/strategy-control"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ strategy_id: strategyId, ...payload }),
  });
  const text = await response.text();
  let body: { accepted?: boolean; message?: string; status?: Strategy } = {};
  try {
    body = text.trim() ? JSON.parse(text) : {};
  } catch {
    body = { message: text.trim() };
  }
  return {
    accepted: response.ok && body.accepted !== false,
    message: body.message || (response.ok ? "" : `HTTP ${response.status}`),
    status: body.status || null,
  };
}
