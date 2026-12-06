// The side panel: what an operator glances at while reading the books.
// Alerts, risk against the limits, position by market, mode, our latest fills.

import { useEffect, useRef, useState, type ReactNode } from "react";
import { Button, FeedList, HoldButton, Icon, IconButton, Meter, ResizeHandle, Segmented, StatusDot, Tag, cx, type IconName } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { drawdownLevel } from "../../lib/health.ts";
import { controlsEnabled } from "../../lib/api.ts";
import { RAIL_WIDTH, now, setPref, state, totalPosition } from "../../lib/store.ts";
import type { Strategy } from "../../lib/types.ts";
import { design } from "../../app/design.ts";
import { MODE_CHOICES, settableMode, useStrategyControl } from "../../app/controls.tsx";
import { MarketName } from "../assets/MarketIdentity.tsx";
import { ThemeToggle } from "../../app/Shell.tsx";
import { parseMarket } from "../../lib/market.ts";
import { StatsList } from "./StrategyStats.tsx";
import { AlertSlot } from "./AlertSlot.tsx";
import "./rail.css";

function Section({ id, title, aside, children }: { id?: string; title: string; aside?: ReactNode; children: ReactNode }) {
  return (
    <section className="rail__section" aria-label={title} id={id}>
      <header className="rail__head"><h3>{title}</h3>{aside}</header>
      {children}
    </section>
  );
}

function Risk({ strategy }: { strategy: Strategy }) {
  const drawdown = Math.max(0, Number(strategy.drawdown) || 0);
  const reduce = f.finite(strategy.drawdown_reduce);
  const shutdown = f.finite(strategy.drawdown_shutdown);
  const level = drawdownLevel(strategy);
  const tone = level === "ok" ? "" : level;
  const room = shutdown != null ? shutdown - drawdown : null;
  return (
    <Section id="rail-risk" title="Risk" aside={strategy.pnl_mark_valid === false ? <Tag tone="warning">Mark invalid</Tag> : null}>
      <div className="rail__risk">
        <div className="rail__big">
          <span className={tone === "critical" ? "critical-text" : tone === "warning" ? "warning-text" : ""}>{f.fixed(drawdown, 2)}</span>
          <span className="muted"> drawdown</span>
        </div>
        <Meter value={shutdown ? drawdown / shutdown : null} mark={shutdown && reduce != null ? reduce / shutdown : null} tone={tone} label="Drawdown against the limits" />
        <div className="rail__scale">
          <span>0</span>
          <span>Reduce {f.fixed(reduce, 0)}</span>
          <span>Shutdown {f.fixed(shutdown, 0)}</span>
        </div>
        <div className="rail__kv"><span>High water</span><b>{f.fixed(strategy.high_water_mark, 2)}</b></div>
        <div className="rail__kv"><span>Room to shutdown</span><b>{f.fixed(room, 2)}</b></div>
      </div>
    </Section>
  );
}

function Positions({ strategy }: { strategy: Strategy }) {
  const positions = strategy.positions ?? [];
  return (
    <Section id="rail-position" title="Position" aside={<span className="muted">{f.compact(totalPosition(strategy))}</span>}>
      {positions.length === 0 ? <p className="rail__none">No positions</p> : null}
      <ul className="rail__list">
        {positions.map(p => {
          const change = (Number(p.position) || 0) - (Number(p.starting_position) || 0);
          return (
            <li key={p.instrument} className="rail__position">
              <MarketName instrument={p.instrument} size="sm" />
              <span className="rail__position-value">
                <b>{f.compact(p.position)} {parseMarket(p.instrument).base}</b>
                <span className={f.tone(change)}>{f.signed(change, 0)} this run</span>
              </span>
            </li>
          );
        })}
      </ul>
    </Section>
  );
}

function Mode({ strategy }: { strategy: Strategy }) {
  const control = useStrategyControl();
  const current = settableMode(strategy.mode);
  if (design.quietControls && !controlsEnabled) {
    const tone = strategy.mode === "Stopped" ? "critical" : strategy.mode === "Normal" ? "ok" : "warning";
    return (
      <Section id="rail-mode" title="Mode" aside={<Button size="sm" variant="ghost" iconRight="chevronRight" onClick={() => setPref("strategyTab", "controls")}>Limits</Button>}>
        <div className="rail__mode-text"><StatusDot tone={tone} /> {f.modeLabel(strategy.mode)}</div>
        <p className="rail__note"><Icon name="shield" size={12} /> Read-only console</p>
      </Section>
    );
  }
  return (
    <Section id="rail-mode" title="Mode" aside={<Button size="sm" variant="ghost" iconRight="chevronRight" onClick={() => setPref("strategyTab", "controls")}>Limits</Button>}>
      <Segmented
        pills
        label="Mode"
        value={current}
        options={MODE_CHOICES.map(choice => ({ value: choice.mode, label: choice.label, title: controlsEnabled ? choice.text : "Read-only console" }))}
        onChange={mode => {
          if (controlsEnabled && mode !== current) control.setMode(strategy, mode);
        }}
      />
      {controlsEnabled ? (
        <div className="rail__stop">
          {strategy.mode === "Stopped" ? null : (
            <HoldButton
              icon="stop"
              doneLabel="Stopping"
              onConfirm={() => control.setMode(strategy, "Stopped", true)}
              onKeyboard={() => control.setMode(strategy, "Stopped")}
            >
              Hold to stop
            </HoldButton>
          )}
          <p className="rail__note">Other changes ask for confirmation.</p>
        </div>
      ) : <p className="rail__note"><Icon name="shield" size={12} /> Read-only console</p>}
    </Section>
  );
}

function Fills({ strategy }: { strategy: Strategy }) {
  const fills = (state.fillTape.get(strategy.strategy_id) ?? []).slice(-11).reverse();
  const t = now();
  return (
    <Section id="rail-fills" title="Our fills" aside={<span className="muted">{(Number(strategy.fills) || 0).toLocaleString("en-US")} total</span>}>
      <FeedList
        label="Our latest fills"
        items={fills}
        rows={10}
        rowHeight={30}
        scope={strategy.strategy_id}
        keyOf={order => `${order.side}|${order.price}|${order.created_timestamp}|${order.updated_timestamp}|${order.filled_quantity}`}
        empty="No recent fills"
        render={order => (
          <div className="rail__fill">
            <Tag tone={order.side === "buy" ? "bid" : "ask"}>{order.side === "buy" ? "Buy" : "Sell"}</Tag>
            <span className="rail__fill-main">
              {f.quantity(order.filled_quantity)} <span className="muted">@</span> {f.price(order.price)}
            </span>
            <span className="subtle">{f.age(t - Number(order.updated_timestamp) / 1e6).replace(" ago", "")}</span>
          </div>
        )}
      />
    </Section>
  );
}

function StrategyRail({ strategy }: { strategy: Strategy }) {
  return (
    <div className="rail">
      <div className="rail__alerts" id="rail-alerts"><AlertSlot strategyId={strategy.strategy_id} /></div>
      {design.stats === "rail" ? <Section id="rail-stats" title="Key figures"><StatsList strategy={strategy} /></Section> : null}
      <Risk strategy={strategy} />
      <Mode strategy={strategy} />
      <Positions strategy={strategy} />
      <Fills strategy={strategy} />
    </div>
  );
}

/** What a section of the folded strip says when the pointer rests on it. */
function peekBody(strategy: Strategy, id: string): ReactNode {
  const alerts = state.alertsByStrategy.get(strategy.strategy_id) ?? [];
  if (id === "rail-alerts") {
    if (!alerts.length) return <span className="muted">Nothing needs attention</span>;
    return (
      <ul className="rail-peek__list">
        {alerts.slice(0, 3).map(alert => (
          <li key={alert.key}><StatusDot tone={alert.severity === "critical" ? "critical" : "warning"} /> {alert.title}</li>
        ))}
        {alerts.length > 3 ? <li className="muted">{alerts.length - 3} more</li> : null}
      </ul>
    );
  }
  if (id === "rail-risk") {
    const shutdown = f.finite(strategy.drawdown_shutdown);
    const reduce = f.finite(strategy.drawdown_reduce);
    const drawdown = Math.max(0, Number(strategy.drawdown) || 0);
    const level = drawdownLevel(strategy);
    return (
      <>
        <div className="rail-peek__value">{f.fixed(drawdown, 2)} <span className="muted">of {f.fixed(shutdown, 0)}</span></div>
        <Meter value={shutdown ? drawdown / shutdown : null} mark={shutdown && reduce != null ? reduce / shutdown : null} tone={level === "ok" ? "" : level} label="Drawdown against the limits" />
      </>
    );
  }
  if (id === "rail-mode") return <div className="rail-peek__value">{f.modeLabel(strategy.mode)}</div>;
  if (id === "rail-position") {
    const positions = strategy.positions ?? [];
    if (!positions.length) return <span className="muted">No positions</span>;
    return (
      <ul className="rail-peek__list">
        {positions.slice(0, 4).map(p => (
          <li key={p.instrument}><span className="muted">{parseMarket(p.instrument).pair}</span> <b>{f.compact(p.position)}</b></li>
        ))}
      </ul>
    );
  }
  const fills = (state.fillTape.get(strategy.strategy_id) ?? []).slice(-3).reverse();
  if (!fills.length) return <span className="muted">No recent fills</span>;
  return (
    <ul className="rail-peek__list">
      {fills.map((order, i) => (
        <li key={`${order.updated_timestamp}|${i}`}>
          <span className={order.side === "buy" ? "bid-text" : "ask-text"}>{order.side === "buy" ? "Buy" : "Sell"}</span>{" "}
          {f.quantity(order.filled_quantity)} <span className="muted">@</span> {f.price(order.price)}
        </li>
      ))}
    </ul>
  );
}

/**
 * The folded panel: one icon per section, still showing whether it needs a
 * look. Resting on an icon opens one preview card beside the strip; moving
 * along the strip slides that same card to the next icon instead of opening
 * a new one.
 */
function RailStrip({ strategy, onOpen }: { strategy: Strategy; onOpen: (section: string) => void }) {
  const alerts = state.alertsByStrategy.get(strategy.strategy_id) ?? [];
  const level = drawdownLevel(strategy);
  const worst = alerts.some(a => a.severity === "critical") ? "critical" : alerts.length ? "warning" : null;
  const [peek, setPeek] = useState<{ index: number; top: number } | null>(null);
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const items: { id: string; icon: IconName; title: string; label: string; mark?: ReactNode }[] = [
    { id: "rail-alerts", title: "Alerts", icon: "bell", label: `${alerts.length} alert${alerts.length === 1 ? "" : "s"}`, mark: alerts.length ? <span className={cx("rail-strip__badge", worst && `rail-strip__badge--${worst}`)}>{alerts.length}</span> : null },
    { id: "rail-risk", title: "Risk", icon: "shield", label: "Drawdown", mark: level !== "ok" ? <span className="rail-strip__dot"><StatusDot tone={level} /></span> : null },
    { id: "rail-mode", title: "Mode", icon: "sliders", label: "Mode", mark: strategy.mode !== "Normal" ? <span className="rail-strip__dot"><StatusDot tone={strategy.mode === "Stopped" ? "critical" : "warning"} /></span> : null },
    { id: "rail-position", title: "Position", icon: "layers", label: `Position ${f.compact(totalPosition(strategy))}` },
    { id: "rail-fills", title: "Our fills", icon: "orders", label: "Our fills" },
  ];
  const show = (index: number, el: HTMLElement, wait: boolean) => {
    window.clearTimeout(timer.current);
    const top = el.offsetTop;
    if (peek || !wait) setPeek({ index, top });
    else timer.current = window.setTimeout(() => setPeek({ index, top }), 200);
  };
  const hide = () => {
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setPeek(null), 120);
  };
  const shown = peek ? items[peek.index] : null;
  return (
    <div className="rail-strip" onPointerLeave={hide}>
      {items.map((item, index) => (
        <button
          key={item.id}
          type="button"
          className="rail-strip__item"
          aria-label={item.label}
          aria-describedby={peek?.index === index ? "rail-peek" : undefined}
          onPointerEnter={event => { if (event.pointerType === "mouse") show(index, event.currentTarget, true); }}
          onFocus={event => { if (event.currentTarget.matches(":focus-visible")) show(index, event.currentTarget, false); }}
          onBlur={hide}
          onClick={() => onOpen(item.id)}
        >
          <Icon name={item.icon} size={18} />
          {item.mark}
        </button>
      ))}
      {shown && peek ? (
        <div id="rail-peek" className="rail-peek" role="tooltip" style={{ transform: `translateY(${peek.top}px)` }}>
          <div className="rail-peek__title">{shown.title}</div>
          <div key={shown.id} className="rail-peek__body">{peekBody(strategy, shown.id)}</div>
        </div>
      ) : null}
    </div>
  );
}

/** The right-hand panel for the strategy on screen, full height, foldable. */
export function RightPanel({ strategy }: { strategy: Strategy }) {
  const collapsed = state.prefs.railCollapsed;
  const open = (section: string) => {
    setPref("railCollapsed", false);
    requestAnimationFrame(() => document.getElementById(section)?.scrollIntoView?.({ block: "start", behavior: "smooth" }));
  };
  const shell = () => document.querySelector<HTMLElement>(".shell");
  return (
    <aside className={cx("right-panel", collapsed && "right-panel--collapsed")} aria-label="Strategy at a glance">
      {collapsed ? null : (
        <ResizeHandle
          label="Resize side panel"
          value={state.prefs.railWidth}
          min={RAIL_WIDTH.min}
          max={RAIL_WIDTH.max}
          initial={RAIL_WIDTH.initial}
          onLive={width => shell()?.style.setProperty("--rail-width", `${width}px`)}
          onCommit={width => setPref("railWidth", Math.round(width))}
          onFold={() => setPref("railCollapsed", true)}
        />
      )}
      <header className="right-panel__head">
        {collapsed ? null : (
          <div className="right-panel__title">
            <span className="ds-section-label">At a glance</span>
            <b>{f.strategyName(strategy.strategy_id)}</b>
          </div>
        )}
        <div className="right-panel__actions">
          {collapsed ? null : <ThemeToggle />}
          <IconButton
            icon="panelRight"
            size="sm"
            variant="ghost"
            label={collapsed ? "Open side panel (P)" : "Fold side panel (P)"}
            aria-pressed={!collapsed}
            onClick={() => setPref("railCollapsed", !collapsed)}
          />
        </div>
      </header>
      {collapsed ? <RailStrip strategy={strategy} onOpen={open} /> : <StrategyRail strategy={strategy} />}
      {collapsed ? <div className="right-panel__foot"><ThemeToggle /></div> : null}
    </aside>
  );
}
