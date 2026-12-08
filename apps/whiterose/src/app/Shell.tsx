// The frame around every page. By default one top bar holds navigation,
// fleet health and connection; the left sidebar remains as an alternative
// layout (see the design debug panel).

import { useState, type ReactNode } from "react";
import { Button, cx, Icon, IconButton, Kbd, Popover, StatusDot, type IconName } from "../ds/index.ts";
import * as f from "../lib/format.ts";
import { backendLabel, controlsEnabled } from "../lib/api.ts";
import { dataFrozen, setHealthFilter, setInstrumentFilter, setPref, severityOf, state, tradedInstruments, useTopics } from "../lib/store.ts";
import type { Severity } from "../lib/types.ts";
import { sortedStrategies } from "../features/strategies/model.tsx";
import { SEVERITY_LABEL } from "../features/strategies/bits.tsx";
import { MarketStack } from "../features/assets/MarketIdentity.tsx";
import { navigate, routeHref, type Route } from "./router.ts";
import { BrandGlyph, BrandMark } from "./BrandMark.tsx";
import { design } from "./design.ts";
import { connectionActions } from "./connection.ts";
import "./shell.css";

function NavLink({ href, icon, label, active, collapsed, trailing, children }: {
  href: string;
  icon?: IconName;
  label: string;
  active: boolean;
  collapsed: boolean;
  trailing?: ReactNode;
  children?: ReactNode;
}) {
  return (
    <a className={cx("nav-link", active && "nav-link--active")} href={href} aria-current={active ? "page" : undefined} data-tip={collapsed ? label : undefined}>
      {icon ? <Icon name={icon} size={18} /> : children}
      <span className="nav-link__label">{label}</span>
      {trailing ? <span className="nav-link__trailing">{trailing}</span> : null}
    </a>
  );
}

function Connection({ collapsed }: { collapsed: boolean }) {
  useTopics("status", "tick");
  const { connection } = state;
  const label = { live: "Live", degraded: "Degraded", down: "Disconnected", connecting: "Connecting" }[connection.state];
  const tone = connection.state === "live" ? "ok" : connection.state === "connecting" ? "accent" : connection.state === "degraded" ? "warning" : "critical";
  const since = connection.lastEventMs ? Date.now() - connection.lastEventMs : null;
  return (
    <div className="connection" role="status" aria-live="polite" data-tip={`${connection.message}\nBackend: ${backendLabel}`}>
      <StatusDot tone={tone} pulse={connection.state === "live"} />
      {collapsed ? null : (
        <div className="connection__text">
          <b>{label}</b>
          <span>{since == null ? connection.message : `Updated ${f.age(since)}`}</span>
        </div>
      )}
    </div>
  );
}

export function Sidebar({ route }: { route: Route }) {
  useTopics("strategies", "alerts", "prefs");
  const collapsed = state.prefs.sidebarCollapsed;
  const strategies = sortedStrategies(null);
  return (
    <aside className={cx("sidebar", collapsed && "sidebar--collapsed")} aria-label="Navigation">
      <div className="sidebar__brand">
        <a href="#/overview" className="brand" aria-label="monte overview">
          {collapsed ? <BrandGlyph size={20} /> : <BrandMark />}
        </a>
        <IconButton
          icon="sidebar"
          variant="ghost"
          size="sm"
          label={collapsed ? "Expand sidebar" : "Collapse sidebar"}
          className="sidebar__toggle"
          onClick={() => setPref("sidebarCollapsed", !collapsed)}
        />
      </div>
      <nav className="sidebar__nav">
        <div className="sidebar__section">Monitor</div>
        <NavLink href={routeHref({ page: "overview" })} icon="overview" label="Overview" active={route.page === "overview"} collapsed={collapsed} />
        <NavLink
          href={routeHref({ page: "markets" })}
          icon="markets"
          label="Instruments"
          active={route.page === "markets"}
          collapsed={collapsed}
          trailing={state.prefs.workspace.length ? <span className="subtle">{state.prefs.workspace.length}</span> : null}
        />
        <div className="sidebar__section">Strategies</div>
        <div className="sidebar__strategies">
          {strategies.map(s => (
            <NavLink
              key={s.strategy_id}
              href={routeHref({ page: "strategy", id: s.strategy_id })}
              label={f.strategyName(s.strategy_id)}
              active={route.page === "strategy" && route.id === s.strategy_id}
              collapsed={collapsed}
              trailing={<span className={cx("nav-link__pnl", f.tone(s.pnl))}>{f.signed(s.pnl, 0)}</span>}
            >
              <span className="nav-link__dot"><StatusDot tone={severityOf(s.strategy_id)} /></span>
            </NavLink>
          ))}
          {strategies.length === 0 && !collapsed ? <div className="sidebar__none">None reporting yet</div> : null}
        </div>
      </nav>
      <div className="sidebar__footer">
        <Connection collapsed={collapsed} />
        <div className={cx("mode-flag", controlsEnabled ? "mode-flag--armed" : "mode-flag--safe")} data-tip={controlsEnabled ? "This console can change strategy modes and limits" : "This console cannot send controls to strategies"}>
          <Icon name={controlsEnabled ? "bolt" : "shield"} size={14} />
          {collapsed ? null : <span>{controlsEnabled ? "Controls on" : "Read-only"}</span>}
        </div>
      </div>
    </aside>
  );
}

export function Topbar({ onSearch }: { onSearch: () => void }) {
  useTopics("prefs");
  const theme = state.prefs.theme;
  return (
    <header className="topbar">
      <button type="button" className="search-pill" onClick={onSearch} aria-label="Search or jump to (⌘K)">
        <Icon name="search" size={16} />
        <span>Search strategies, instruments, actions…</span>
        <Kbd>/</Kbd>
      </button>
      <div className="topbar__spacer" />
      <IconButton
        icon={theme === "dark" ? "sun" : "moon"}
        label={theme === "dark" ? "Light theme" : "Dark theme"}
        onClick={() => setPref("theme", theme === "dark" ? "light" : "dark")}
      />
    </header>
  );
}

/** Light or dark. Sits in the top right corner: in the side panel when there is one, else in the top bar. */
export function ThemeToggle() {
  useTopics("prefs");
  const theme = state.prefs.theme;
  return (
    <IconButton
      icon={theme === "dark" ? "sun" : "moon"}
      variant="ghost"
      size="sm"
      label={theme === "dark" ? "Light theme" : "Dark theme"}
      onClick={() => setPref("theme", theme === "dark" ? "light" : "dark")}
    />
  );
}

// ---------- Top navigation: everything the sidebar held, in one bar ----------

function StrategySwitcher({ route }: { route: Route }) {
  const [open, setOpen] = useState(false);
  const current = route.page === "strategy" ? state.strategies.get(route.id) : null;
  const strategies = sortedStrategies(null);
  const label = current ? f.strategyName(current.strategy_id) : "Strategies";
  return (
    <Popover
      open={open}
      onClose={() => setOpen(false)}
      align="start"
      label="Strategies"
      trigger={
        <button
          type="button"
          className={cx("topnav__link", "topnav__switcher", current && "topnav__link--active")}
          aria-haspopup="menu"
          aria-expanded={open}
          onClick={() => setOpen(!open)}
        >
          {current ? <StatusDot tone={severityOf(current.strategy_id)} /> : <Icon name="strategy" size={16} />}
          <span className="topnav__switcher-label">{label}</span>
          <Icon name="chevronDown" size={14} />
        </button>
      }
    >
      {/* Plain links in a nav: Tab moves through them, as it does through any links. */}
      <nav className="switcher" aria-label="Strategies">
        <div className="ds-menu__label">Strategies · {strategies.length}</div>
        {strategies.map(s => (
          <a
            key={s.strategy_id}
            href={routeHref({ page: "strategy", id: s.strategy_id })}
            className={cx("ds-menu__item", "switcher__item")}
            aria-current={current?.strategy_id === s.strategy_id ? "page" : undefined}
            onClick={() => setOpen(false)}
          >
            <StatusDot tone={severityOf(s.strategy_id)} />
            <span className="ds-menu__item-text">
              {f.strategyName(s.strategy_id)}
              <span className="ds-menu__item-hint">{f.modeLabel(s.mode)}</span>
            </span>
            <MarketStack instruments={tradedInstruments(s)} max={3} />
            <span className={cx("switcher__pnl", f.tone(s.pnl))}>{f.signed(s.pnl, 2)}</span>
          </a>
        ))}
        {strategies.length === 0 ? <div className="sidebar__none">None reporting yet</div> : null}
      </nav>
    </Popover>
  );
}

/** Strategies by worst alert. Always in view, so trouble elsewhere is never missed. */
const PULSE_LABEL: Record<Severity, string> = { critical: "critical", warning: "warning", ok: "ok" };
const PULSE_ICON = { critical: "critical", warning: "alert", ok: "check" } as const;

function FleetPulse() {
  const counts: Record<Severity, number> = { critical: 0, warning: 0, ok: 0 };
  for (const s of state.strategies.values()) counts[severityOf(s.strategy_id)] += 1;
  // The counts are the whole fleet, so the table they open must be too: no
  // market filter, and every strategy (an ok one may be offline).
  const go = (severity: Severity) => {
    setInstrumentFilter(null);
    setPref("strategyView", "all");
    setHealthFilter(severity);
    navigate({ page: "overview" });
  };
  return (
    <div className="pulse" role="group" aria-label="Fleet health">
      {(["critical", "warning", "ok"] as Severity[]).map(severity => (
        <button
          key={severity}
          type="button"
          className={cx("pulse__item", `pulse__item--${severity}`, counts[severity] === 0 && "pulse__item--zero")}
          data-tip={`${counts[severity]} ${SEVERITY_LABEL[severity].toLowerCase()}: show them`}
          aria-label={`${counts[severity]} ${PULSE_LABEL[severity]}: show them`}
          onClick={() => go(severity)}
        >
          {/* A shape as well as a colour, so the three read apart without colour. */}
          <Icon name={PULSE_ICON[severity]} size={13} className={`pulse__icon pulse__icon--${severity}`} />
          <span>{counts[severity]}</span>
          {design.pulseLabels ? <span className="pulse__label">{PULSE_LABEL[severity]}</span> : null}
        </button>
      ))}
    </div>
  );
}

/** Shown only when something is wrong: a live connection needs no badge. */
function ConnectionPill() {
  useTopics("status", "tick");
  const { connection } = state;
  // Screen readers still hear when the connection comes back.
  if (connection.state === "live") return <span className="sr-only" role="status" aria-live="polite">Live</span>;
  const label = { degraded: "Degraded", down: "Disconnected", connecting: "Connecting" }[connection.state];
  const tone = connection.state === "connecting" ? "accent" : connection.state === "degraded" ? "warning" : "critical";
  const since = connection.lastEventMs ? Date.now() - connection.lastEventMs : null;
  return (
    <span
      className={cx("status-pill", `status-pill--${connection.state}`)}
      role="status"
      aria-live="polite"
      data-tip={`${connection.message}${since != null ? `\nUpdated ${f.age(since)}` : ""}\nBackend: ${backendLabel}`}
    >
      <StatusDot tone={tone} pulse={connection.state === "connecting"} />
      <span className="status-pill__text">{label}</span>
    </span>
  );
}

export function TopNav({ route, onSearch, railAvailable }: { route: Route; onSearch: () => void; railAvailable: boolean }) {
  useTopics("strategies", "alerts", "prefs");
  return (
    <header className="topbar topbar--nav">
      <a href="#/overview" className="brand" aria-label="monte overview">
        <span className="brand__word"><BrandMark /></span>
        <span className="brand__glyph"><BrandGlyph size={20} /></span>
      </a>
      <nav className="topnav" aria-label="Pages">
        <a className={cx("topnav__link", route.page === "overview" && "topnav__link--active")} href={routeHref({ page: "overview" })} aria-current={route.page === "overview" ? "page" : undefined}>
          <Icon name="overview" size={16} /><span className="topnav__label">Overview</span>
        </a>
        <StrategySwitcher route={route} />
        <a className={cx("topnav__link", route.page === "markets" && "topnav__link--active")} href={routeHref({ page: "markets" })} aria-current={route.page === "markets" ? "page" : undefined}>
          <Icon name="markets" size={16} /><span className="topnav__label">Instruments</span>
          {state.prefs.workspace.length ? <span className="subtle">{state.prefs.workspace.length}</span> : null}
        </a>
      </nav>
      <button type="button" className="search-pill search-pill--compact" onClick={onSearch} aria-label="Search or jump to (⌘K)" data-tip="Search or jump to (/ or ⌘K)">
        <Icon name="search" size={16} />
        <span className="search-pill__label">Search…</span>
        <Kbd>/</Kbd>
      </button>
      <div className="topbar__spacer" />
      <FleetPulse />
      <ConnectionPill />
      {controlsEnabled ? (
        <span className="status-pill status-pill--armed" data-tip="This console can change strategy modes and limits">
          <Icon name="bolt" size={14} />
          <span className="status-pill__text">Controls on</span>
        </span>
      ) : null}
      {railAvailable ? null : <ThemeToggle />}
    </header>
  );
}

/**
 * Says, over the page and without moving it, that what is on screen has
 * stopped updating: since when, why, and when the console tries again. The
 * page under it is dimmed by `shell--frozen`.
 */
export function ConnectionBanner() {
  useTopics("status", "tick");
  const { connection } = state;
  const neverConnected = connection.state === "down" && connection.lastEventMs == null;
  if (!dataFrozen() && !neverConnected) return null;
  const last = connection.lastEventMs;
  const wait = connection.retryAt != null ? Math.max(0, Math.ceil((connection.retryAt - Date.now()) / 1000)) : null;
  return (
    <div className="connection-banner">
      <Icon name="critical" size={16} />
      <span className="connection-banner__text">
        {/* Announced once; the countdown under it changes every second and is not. */}
        <b role="alert">{connection.message || "No updates from the backend"}</b>
        <span aria-live="off">
          {last == null
            ? "Nothing received yet."
            : <>Data frozen at {f.clock(last)} UTC, {f.age(Date.now() - last)}.</>}
          {wait != null ? ` Retrying in ${wait} s.` : connection.state === "down" ? " Retrying…" : ""}
        </span>
      </span>
      {connection.state === "down" ? <Button size="sm" variant="ghost" onClick={() => connectionActions.retryNow()}>Retry now</Button> : null}
    </div>
  );
}
