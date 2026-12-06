import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { CommandMenu, ConfirmProvider, ToastProvider, TooltipLayer, cx, type Command } from "../ds/index.ts";
import * as api from "../lib/api.ts";
import * as f from "../lib/format.ts";
import * as store from "../lib/store.ts";
import { setPref, state, strategyInstruments, ui, useTopics } from "../lib/store.ts";
import { OverviewPage } from "../features/overview/OverviewPage.tsx";
import { StrategyPage, STRATEGY_TABS, neighbour } from "../features/strategy/StrategyPage.tsx";
import { MarketsPage, addPanels } from "../features/markets/MarketsPage.tsx";
import { VIEWS, VIEW_KEYS, sortedStrategies } from "../features/strategies/model.tsx";
import { Sidebar, Topbar, TopNav } from "./Shell.tsx";
import { RightPanel } from "../features/strategy/StrategyRail.tsx";
import { DebugPanel } from "./DebugPanel.tsx";
import { design, setDesign } from "./design.ts";
import "./review.css";
import { navigate, useRoute, type Route } from "./router.ts";

const HISTORY_REFRESH_MS = 15_000;

/** Keeps the event stream, history and log in step with what is on screen. */
function useBackend(route: Route) {
  const focused = route.page === "strategy" ? route.id : state.prefs.selected;
  const focusedRef = useRef(focused);
  focusedRef.current = focused;

  const stream = useMemo(() => {
    const sync = () => stream.open(store.wantedInstruments(focusedRef.current));
    const stream = Object.assign(
      api.createStream({
        snapshot: data => {
          store.applySnapshot(data);
          sync();
        },
        log: store.applyLog,
        instruments: store.applyInstruments,
        open: () => focusedRef.current && load(focusedRef.current),
        error: () => store.setDisconnected("Reconnecting to the event stream…"),
      }),
      { sync },
    );
    return stream;
  }, []);

  useEffect(() => {
    stream.sync();
    return () => stream.close();
  }, [stream]);

  // A new focus or workspace changes which books the stream must carry.
  useTopics("prefs");
  const workspaceKey = state.prefs.workspace.map(panel => panel.instrument).join("|");
  useEffect(() => {
    stream.sync();
    if (focused) load(focused);
  }, [stream, focused, workspaceKey]);

  useEffect(() => {
    const timer = setInterval(() => {
      store.sample();
      const id = focusedRef.current;
      const loaded = id ? state.history.get(id)?.loadedAt ?? 0 : 0;
      if (id && Date.now() - loaded > HISTORY_REFRESH_MS) loadHistory(id);
    }, 1000);
    return () => clearInterval(timer);
  }, []);
}

async function loadHistory(id: string) {
  try {
    store.setHistory(id, await api.fetchHistory(id));
  } catch (error) {
    console.warn(error);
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

function typing(target: EventTarget | null) {
  return (target as HTMLElement | null)?.closest?.("input, textarea, select, [contenteditable='true']");
}

function moveOverviewSelection(step: number) {
  const list = sortedStrategies(ui.healthFilter);
  if (!list.length) return;
  const index = list.findIndex(s => s.strategy_id === state.prefs.selected);
  const next = list[Math.min(list.length - 1, Math.max(0, index < 0 ? 0 : index + step))];
  setPref("selected", next.strategy_id);
  requestAnimationFrame(() => {
    document.querySelector(`.strategies-table tr[data-key="${CSS.escape(next.strategy_id)}"]`)?.scrollIntoView?.({ block: "nearest" });
  });
}

function commands(): Command[] {
  const list: Command[] = [
    { id: "go-overview", group: "Go to", label: "Overview", icon: "overview", run: () => navigate({ page: "overview" }) },
    { id: "go-markets", group: "Go to", label: "Markets", icon: "markets", run: () => navigate({ page: "markets" }) },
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
      group: "Add to markets",
      label: instrument,
      icon: "book",
      run: () => {
        addPanels([instrument]);
        navigate({ page: "markets" });
      },
    });
  }
  list.push({
    id: "debug",
    group: "Preferences",
    label: design.panel ? "Hide design debug panel" : "Show design debug panel",
    hint: "Shift+D",
    icon: "sliders",
    run: () => setDesign({ panel: !design.panel }),
  });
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
  useBackend(route);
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
      const key = event.key;
      if (key === "D" && event.shiftKey) {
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
          setPref("strategyTab", next.value);
        } else if (key === "p") {
          setPref("railCollapsed", !state.prefs.railCollapsed);
        } else if (key === "Escape") {
          navigate({ page: "overview" });
        }
      }
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [menuOpen, route]);

  useTopics("strategies");
  const railStrategy = route.page === "strategy" && design.rail ? state.strategies.get(route.id) ?? null : null;
  const side = design.nav === "side";
  return (
    <div
      className={cx(
        "shell",
        side ? "shell--side" : "shell--top",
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
        <main>
          {route.page === "overview" ? <OverviewPage /> : null}
          {route.page === "strategy" ? <StrategyPage key={route.id} id={route.id} /> : null}
          {route.page === "markets" ? <MarketsPage /> : null}
        </main>
      </div>
      {railStrategy ? <RightPanel strategy={railStrategy} /> : null}
      <DebugPanel />
      <TooltipLayer />
      {menuOpen ? <CommandMenu commands={commands()} onClose={() => setMenuOpen(false)} /> : null}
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
