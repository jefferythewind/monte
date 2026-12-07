// Keeps the view choices of the page on screen in its URL, both ways: a
// link with parameters opens that view, and a choice made on the page is
// written back, so the address bar can always be shared as it is.

import { useEffect, useRef } from "react";
import { setHealthFilter, setPref, state, ui, useTopics, STRATEGY_VIEWS, type StrategyTab, type StrategyView, type TableView } from "../lib/store.ts";
import type { Severity } from "../lib/types.ts";
import { hashParams, parseRoute, replaceParams, useHash } from "./router.ts";

const TABLE_VIEWS: TableView[] = ["overview", "risk", "execution", "markouts"];
const TABS: StrategyTab[] = ["performance", "orders", "log", "controls"];
const SEVERITIES: Severity[] = ["critical", "warning", "ok"];

const pick = <T extends string>(value: string | null, allowed: readonly T[]): T | null =>
  value != null && (allowed as readonly string[]).includes(value) ? (value as T) : null;

/** Takes the view choices a URL names; leaves the rest as they are. */
function applyFromUrl(hash: string) {
  const route = parseRoute(hash);
  const params = hashParams(hash);
  if (route.page === "overview") {
    const columns = pick(params.get("columns"), TABLE_VIEWS);
    if (columns && columns !== state.prefs.tableView) setPref("tableView", columns);
    const show = pick<StrategyView>(params.get("show"), STRATEGY_VIEWS);
    if (show && show !== state.prefs.strategyView) setPref("strategyView", show);
    if (params.has("health")) {
      const health = pick(params.get("health"), SEVERITIES);
      if (health !== ui.healthFilter) setHealthFilter(health);
    }
  } else if (route.page === "strategy") {
    const tab = pick(params.get("tab"), TABS);
    if (tab && tab !== state.prefs.strategyTab) setPref("strategyTab", tab);
  }
}

/** The parameters that describe the page as it is shown now. */
function currentParams(hash: string): URLSearchParams {
  const route = parseRoute(hash);
  const params = new URLSearchParams();
  if (route.page === "overview") {
    if (state.prefs.tableView !== "overview") params.set("columns", state.prefs.tableView);
    if (state.prefs.strategyView !== "online") params.set("show", state.prefs.strategyView);
    if (ui.healthFilter) params.set("health", ui.healthFilter);
  } else if (route.page === "strategy") {
    params.set("tab", state.prefs.strategyTab);
  }
  return params;
}

export function useUrlState() {
  const hash = useHash();
  useTopics("prefs");
  const seen = useRef<string | null>(null);
  useEffect(() => {
    if (hash !== seen.current) applyFromUrl(hash);
    replaceParams(currentParams(hash));
    seen.current = window.location.hash;
  });
}
