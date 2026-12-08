import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { CommandMenu, ConfirmProvider, ToastProvider, TooltipLayer, cx, useToast, type Command, type ToastFn } from "../ds/index.ts";
import * as api from "../lib/api.ts";
import * as f from "../lib/format.ts";
import * as store from "../lib/store.ts";
import { dataFrozen, onAlerts, setPref, state, strategyInstruments, ui, useTopics } from "../lib/store.ts";
import { OverviewPage } from "../features/overview/OverviewPage.tsx";
import { StrategyPage, STRATEGY_TABS, neighbour } from "../features/strategy/StrategyPage.tsx";
import { MarketsPage, addPanels } from "../features/markets/MarketsPage.tsx";
import { VIEWS, VIEW_KEYS, sortedStrategies } from "../features/strategies/model.tsx";
import { ConnectionBanner, Sidebar, Topbar, TopNav } from "./Shell.tsx";
import { RightPanel } from "../features/strategy/StrategyRail.tsx";
import { DebugPanel } from "./DebugPanel.tsx";
import { debugAvailable, design, setDesign } from "./design.ts";
import "./review.css";
import { navigate, useRoute, type Route } from "./router.ts";
import { PendingWatcher } from "./controls.tsx";
import { connectionActions } from "./connection.ts";
import { enableNotifications, updateTabSignal } from "./tabSignal.ts";
import { useUrlState } from "./urlState.ts";
import { openSection } from "../features/strategy/openSection.ts";

/** Where the open side panel floats over the books (shell.css). */
const NARROW_RAIL = "(max-width: 1100px)";


/** Keeps the event stream, history and log in step with what is on screen. */
function useBackend(route: Route) {
  const focused = route.page === "strategy" ? route.id : state.prefs.selected;
  const focusedRef = useRef(focused);
  focusedRef.current = focused;
  // The risk columns compare each strategy's fair value with its book, so they need every traded book.
  const everyTraded = route.page === "overview" && state.prefs.tableView === "risk";
  const everyTradedRef = useRef(everyTraded);
  everyTradedRef.current = everyTraded;

  const stream = useMemo(() => {
    const sync = () => stream.open(store.wantedInstruments(focusedRef.current, everyTradedRef.current));
    const stream = Object.assign(
      api.createStream({
        snapshot: data => {
          store.applySnapshot(data);
          explainModes();
          sync();
        },
        log: store.applyLog,
        instruments: store.applyInstruments,
        open: () => focusedRef.current && load(focusedRef.current),
        alive: store.backendAlive,
        error: ({ retryAt, silent }) => store.setDisconnected(
          retryAt == null ? "Lost the event stream; reconnecting…" : silent ? "No updates from the backend" : "Cannot reach the backend",
          retryAt,
        ),
      }),
      { sync },
    );
    return stream;
  }, []);

  useEffect(() => {
    void api.backendRefusesControls().then(refused => { if (refused) store.setControlsRefused(true); });
  }, []);

  useEffect(() => {
    stream.sync();
    connectionActions.retryNow = stream.retryNow;
    return () => stream.close();
  }, [stream]);

  // The tab title and notifications follow every recount, even in the background.
  useEffect(() => onAlerts(updateTabSignal), []);

  // A new focus or workspace changes which books the stream must carry.
  useTopics("prefs");
  const workspaceKey = state.prefs.workspace.map(panel => panel.instrument).join("|");
  useEffect(() => {
    void api.backendRefusesControls().then(refused => { if (refused) store.setControlsRefused(true); });
  }, []);

  useEffect(() => {
    stream.sync();
    if (focused) load(focused);
  }, [stream, focused, workspaceKey]);

  useEffect(() => {
    void api.backendRefusesControls().then(refused => { if (refused) store.setControlsRefused(true); });
  }, []);

  useEffect(() => {
    stream.sync();
  }, [stream, everyTraded]);

  useEffect(() => {
    const timer = setInterval(() => {
      store.sample();
      // History is fetched once per strategy and run, then kept current from the stream.
      const id = focusedRef.current;
      if (id && !state.history.has(id) && !historyLoading.has(id)) loadHistory(id);
    }, 1000);
    return () => clearInterval(timer);
  }, []);
}

const historyLoading = new Set<string>();
async function loadHistory(id: string) {
  if (historyLoading.has(id)) return;
  historyLoading.add(id);
  try {
    store.setHistory(id, await api.fetchHistory(id));
  } catch (error) {
    console.warn(error);
  } finally {
    // A failed fetch is retried after a pause, not every second.
    setTimeout(() => historyLoading.delete(id), state.history.has(id) ? 0 : 10_000);
  }
}

async function loadLog(id: string) {
  try {
    store.replaceLog(id, (await api.fetchLog(id)).lines ?? []);
  } catch (error) {
    console.warn(error);
  }
}

function load(id: string) {
  loadHistory(id);
  loadLog(id);
}

/**
 * Why a strategy is stopped or reducing is only in its log. Live changes
 * arrive on the stream; for one that was already out of Normal when the
 * console opened, its stored log is read once, so "stopped by itself" is
 * not reported as a plain stop after a reload.
 */
const explained = new Set<string>();
function explainModes() {
  for (const strategy of store.state.strategies.values()) {
    const id = strategy.strategy_id;
    if (strategy.mode === "Normal" || explained.has(id) || store.state.modeChanges.has(id)) continue;
    explained.add(id);
    void loadLog(id);
  }
}

function typing(target: EventTarget | null) {
  return (target as HTMLElement | null)?.closest?.("input, textarea, select, [contenteditable='true']");
}

function moveOverviewSelection(step: number) {
  const list = sortedStrategies(ui.healthFilter, state.prefs.strategyView);
  if (!list.length) return;
  const index = list.findIndex(s => s.strategy_id === state.prefs.selected);
  const next = list[Math.min(list.length - 1, Math.max(0, index < 0 ? 0 : index + step))];
  setPref("selected", next.strategy_id);
  requestAnimationFrame(() => {
    document.querySelector(`.strategies-table tr[data-key="${CSS.escape(next.strategy_id)}"]`)?.scrollIntoView?.({ block: "nearest" });
  });
}

async function toggleNotifications(toast: ToastFn) {
  if (state.prefs.notify) {
    setPref("notify", false);
    toast("Notifications off", "info");
    return;
  }
  const granted = await enableNotifications();
  setPref("notify", granted);
  toast(granted
    ? "Notifications on: new critical alerts and a lost connection, while this tab is not in front"
    : "The browser blocked notifications for this page; allow them in its site settings", granted ? "ok" : "error");
}

function commands(toast: ToastFn): Command[] {
  const list: Command[] = [
    { id: "go-overview", group: "Go to", label: "Overview", icon: "overview", run: () => navigate({ page: "overview" }) },
    { id: "go-markets", group: "Go to", label: "Instruments", icon: "markets", run: () => navigate({ page: "markets" }) },
  ];
  for (const s of sortedStrategies(null)) {
    list.push({
      id: `s-${s.strategy_id}`,
      group: "Strategies",
      label: f.strategyName(s.strategy_id),
      hint: f.modeLabel(s.mode),
      icon: "strategy",
      keywords: strategyInstruments(s).join(" "),
      run: () => navigate({ page: "strategy", id: s.strategy_id }),
    });
  }
  const current = state.prefs.selected;
  if (current) {
    for (const tab of STRATEGY_TABS) {
      list.push({
        id: `t-${tab.value}`,
        group: `${f.strategyName(current)}`,
        label: tab.label,
        icon: tab.value === "log" ? "log" : tab.value === "controls" ? "sliders" : tab.value === "orders" ? "orders" : "chart",
        run: () => {
          setPref("strategyTab", tab.value);
          navigate({ page: "strategy", id: current });
        },
      });
    }
  }
  VIEW_KEYS.forEach(key => list.push({
    id: `v-${key}`,
    group: "Table columns",
    label: `${VIEWS[key].label} columns`,
    hint: VIEWS[key].hint,
    icon: "layers",
    run: () => {
      setPref("tableView", key);
      navigate({ page: "overview" });
    },
  }));
  for (const instrument of Array.from(state.instruments).sort()) {
    list.push({
      id: `m-${instrument}`,
      group: "Add to instruments",
      label: instrument,
      icon: "book",
      run: () => {
        addPanels([instrument]);
        navigate({ page: "markets" });
      },
    });
  }
  list.push({
    id: "notify",
    group: "Preferences",
    label: state.prefs.notify ? "Turn off desktop notifications" : "Turn on desktop notifications",
    hint: "Critical alerts while in the background",
    icon: "bell",
    run: () => void toggleNotifications(toast),
  });
  if (debugAvailable) {
    list.push({
      id: "debug",
      group: "Preferences",
      label: design.panel ? "Hide design debug panel" : "Show design debug panel",
      hint: "Shift+D",
      icon: "sliders",
      run: () => setDesign({ panel: !design.panel }),
    });
  }
  list.push({
    id: "theme",
    group: "Preferences",
    label: state.prefs.theme === "dark" ? "Switch to light theme" : "Switch to dark theme",
    icon: state.prefs.theme === "dark" ? "sun" : "moon",
    run: () => setPref("theme", state.prefs.theme === "dark" ? "light" : "dark"),
  });
  return list;
}

function Console() {
  const route = useRoute();
  const [menuOpen, setMenuOpen] = useState(false);
  const toast = useToast();
  useBackend(route);
  useUrlState();
  useTopics("prefs");

  useEffect(() => {
    document.documentElement.dataset.theme = state.prefs.theme;
  }, [state.prefs.theme]);

  // The strategy on screen is the one other views follow.
  const routeId = route.page === "strategy" ? route.id : null;
  useEffect(() => {
    if (routeId && state.prefs.selected !== routeId) setPref("selected", routeId);
  }, [routeId]);

  const openMenu = useCallback(() => setMenuOpen(true), []);

  // Narrowing the window under the breakpoint folds the panel, as a narrow start does.
  useEffect(() => {
    const query = window.matchMedia?.(NARROW_RAIL);
    if (!query) return;
    const onChange = (event: MediaQueryListEvent) => { if (event.matches) setPref("railCollapsed", true); };
    query.addEventListener?.("change", onChange);
    return () => query.removeEventListener?.("change", onChange);
  }, []);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        setMenuOpen(open => !open);
        return;
      }
      if (menuOpen || document.querySelector(".ds-scrim") || typing(event.target) || event.metaKey || event.ctrlKey || event.altKey) {
        if (event.key === "Escape" && typing(event.target)) (event.target as HTMLElement).blur();
        return;
      }
      if (event.defaultPrevented) return;
      const key = event.key;
      // Enter and the arrows belong to a focused control (a button, a link, a
      // menu), not to the table behind it.
      const onControl = event.target instanceof Element && event.target.closest("button, a, [role^='menu'], [role='option'], [role='radio'], [role='tab']") != null;
      if (onControl && (key === "Enter" || key === " " || key.startsWith("Arrow"))) return;
      if (key === "D" && event.shiftKey && debugAvailable) {
        setDesign({ panel: !design.panel });
      } else if (key === "/") {
        event.preventDefault();
        setMenuOpen(true);
      } else if (key === "g") {
        navigate({ page: route.page === "markets" ? "overview" : "markets" });
      } else if (route.page === "overview") {
        if (key === "j" || key === "ArrowDown") { event.preventDefault(); moveOverviewSelection(1); }
        else if (key === "k" || key === "ArrowUp") { event.preventDefault(); moveOverviewSelection(-1); }
        else if (key === "Enter" && state.prefs.selected) navigate({ page: "strategy", id: state.prefs.selected });
        else if (/^[1-4]$/.test(key)) setPref("tableView", VIEW_KEYS[Number(key) - 1]);
      } else if (route.page === "strategy") {
        if (key === "j" || key === "k") {
          const next = neighbour(route.id, key === "j" ? 1 : -1);
          if (next && next !== route.id) navigate({ page: "strategy", id: next });
        } else if (key === "[" || key === "]") {
          const index = STRATEGY_TABS.findIndex(tab => tab.value === state.prefs.strategyTab);
          const next = STRATEGY_TABS[(index + (key === "]" ? 1 : -1) + STRATEGY_TABS.length) % STRATEGY_TABS.length];
          openSection(next.value);
        } else if (key === "p") {
          setPref("railCollapsed", !state.prefs.railCollapsed);
        } else if (key === "Escape" && !document.querySelector('[data-phase="holding"]')
          && (document.activeElement === document.body || document.activeElement == null)) {
          // Only when nothing has focus: Esc on a control or menu is for that, not for leaving the page.
          // Where the open panel floats over the books, Esc folds it first.
          if (!state.prefs.railCollapsed && window.matchMedia?.(NARROW_RAIL).matches) setPref("railCollapsed", true);
          else navigate({ page: "overview" });
        }
      }
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [menuOpen, route]);

  useTopics("strategies", "status", "tick");
  const frozen = dataFrozen();
  const railStrategy = route.page === "strategy" && design.rail ? state.strategies.get(route.id) ?? null : null;
  const side = design.nav === "side";
  return (
    <div
      className={cx(
        "shell",
        side ? "shell--side" : "shell--top",
        frozen && "shell--frozen",
        side && state.prefs.sidebarCollapsed && "shell--collapsed",
        railStrategy && (state.prefs.railCollapsed ? "shell--rail-folded" : "shell--rail-open"),
        design.quietBooks && "dz-quiet-books",
        design.compactHeader && "dz-compact-header",
        design.flatBooks && "dz-flat-books",
        design.slimAlerts && "dz-slim-alerts",
      )}
      style={{ ["--rail-width" as string]: `${state.prefs.railWidth}px` }}
    >
      {side ? <Sidebar route={route} /> : null}
      <div className="main">
        {side ? <Topbar onSearch={openMenu} /> : <TopNav route={route} onSearch={openMenu} railAvailable={railStrategy != null} />}
        <div className="frame">
          <main className="frame__page">
            {route.page === "overview" ? <OverviewPage /> : null}
            {route.page === "strategy" ? <StrategyPage key={route.id} id={route.id} /> : null}
            {route.page === "markets" ? <MarketsPage /> : null}
          </main>
          {railStrategy ? <RightPanel strategy={railStrategy} /> : null}
        </div>
      </div>
      <ConnectionBanner />
      <PendingWatcher />
      <DebugPanel />
      <TooltipLayer />
      {menuOpen ? <CommandMenu commands={commands(toast)} onClose={() => setMenuOpen(false)} /> : null}
    </div>
  );
}

export function App() {
  return (
    <ToastProvider>
      <ConfirmProvider>
        <Console />
      </ConfirmProvider>
    </ToastProvider>
  );
}
