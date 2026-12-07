// Layout and motion choices under evaluation. The debug panel switches them
// live, so options can be compared on real data before one is kept.

import { invalidate } from "../lib/store.ts";

// Only choices that differ from the defaults are stored, so a new default
// reaches everyone who has not chosen otherwise.
const KEY = "whiterose.design.v2";
const OLD_KEY = "whiterose.design.v1";
/** Defaults when v1 stored every option, to tell real choices from defaults. */
const V1_DEFAULTS: Record<string, unknown> = {
  nav: "top", stats: "header", rail: true, depth: "cumulative", motion: true, markouts: "split", density: "comfortable",
  quietBooks: false, focusTraded: false, compactHeader: false, flatBooks: false, quietControls: false, priceChart: false,
  pulseLabels: false, slimAlerts: false, pager: false, panel: false,
};

export interface Design {
  /** Navigation in the top bar, or in a left sidebar. */
  nav: "top" | "side";
  /** Where a strategy's key figures sit: a compact strip in the header, their own card, or the side panel. */
  stats: "header" | "card" | "rail";
  /** The side panel on the strategy page. */
  rail: boolean;
  /** Depth bars by level size or by size accumulated from the touch. */
  depth: "cumulative" | "level";
  /** Animate depth bars and flash sizes that change. */
  motion: boolean;
  /** Performance: PnL beside the two markout charts, the markouts side by side under PnL, or everything stacked. */
  markouts: "mosaic" | "split" | "stacked";
  density: "comfortable" | "compact";

  // ---- Layout review: each point can be compared on and off ----
  /** 1. Books: faint bars and neutral prices. */
  quietBooks: boolean;
  /** 3. A shorter header: no breadcrumb, smaller title, no name repeated in the side panel. */
  compactHeader: boolean;
  /** 4. Books without the outer card; key figures without what the side panel shows. */
  flatBooks: boolean;
  /** 5. Controls button quiet; read-only mode shown as text, not a control. */
  quietControls: boolean;
  /** 6. Mid price over time with our fills and fair value. */
  priceChart: boolean;
  /** Fleet health counts with short labels. */
  pulseLabels: boolean;
  /** Alerts slot in one 40 px line. */
  slimAlerts: boolean;
  /** Previous / next strategy as a pager beside the name. */
  pager: boolean;
  /** Debug panel open. */
  panel: boolean;
}

export const DEFAULT_DESIGN: Design = {
  nav: "top",
  stats: "header",
  rail: true,
  depth: "level",
  motion: true,
  markouts: "mosaic",
  density: "comfortable",
  quietBooks: true,
  compactHeader: true,
  flatBooks: false,
  quietControls: true,
  priceChart: true,
  pulseLabels: false,
  slimAlerts: true,
  pager: false,
  panel: false,
};

function overrides(stored: Record<string, unknown>, defaults: Record<string, unknown>): Partial<Design> {
  const out: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(stored)) {
    if (key in DEFAULT_DESIGN && value !== defaults[key]) out[key] = value;
  }
  return out as Partial<Design>;
}

function load(): Design {
  try {
    const current = localStorage.getItem(KEY);
    if (current != null) return { ...DEFAULT_DESIGN, ...overrides(JSON.parse(current), DEFAULT_DESIGN as unknown as Record<string, unknown>) };
    // Carry over what was chosen under v1, not what was v1's default.
    const old = JSON.parse(localStorage.getItem(OLD_KEY) || "{}");
    return { ...DEFAULT_DESIGN, ...overrides(old, V1_DEFAULTS) };
  } catch {
    return { ...DEFAULT_DESIGN };
  }
}

/**
 * The debug panel is for choosing a layout, not for operating: it exists in
 * the dev server only. A built console runs on the defaults and whatever was
 * chosen before.
 */
export const debugAvailable = import.meta.env.DEV;

export let design: Design = load();
if (!debugAvailable) design = { ...design, panel: false };
else if (new URLSearchParams(window.location.search).has("debug")) design = { ...design, panel: true };

export function setDesign(patch: Partial<Design>) {
  design = { ...design, ...patch };
  try {
    localStorage.setItem(KEY, JSON.stringify(overrides(design as unknown as Record<string, unknown>, DEFAULT_DESIGN as unknown as Record<string, unknown>)));
    localStorage.removeItem(OLD_KEY);
  } catch {
    // Storage can be unavailable; choices then last for the session.
  }
  invalidate("prefs");
}

/** The layout review switches, for turning them all on or off at once. */
export const REVIEW_KEYS = [
  "quietBooks", "compactHeader", "flatBooks", "quietControls", "priceChart", "pulseLabels", "slimAlerts", "pager",
] as const;

export function setReview(on: boolean) {
  setDesign(Object.fromEntries(REVIEW_KEYS.map(key => [key, on])) as Partial<Design>);
}

export function resetDesign() {
  setDesign({ ...DEFAULT_DESIGN, panel: true });
}
