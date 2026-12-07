import { useEffect, useRef, useState, type FormEvent, type KeyboardEvent, type ReactNode } from "react";
import { Button, Card, CardHeader, HoldButton, Notice, TextField, cx } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { controlsEnabled } from "../../lib/api.ts";
import type { Strategy } from "../../lib/types.ts";
import { MODE_CHOICES, controlState, pendingLabel, settableMode, useStrategyControl } from "../../app/controls.tsx";
import { state, tradedInstruments, type ControlAction } from "../../lib/store.ts";
import { quoteOf } from "../../lib/market.ts";
import { useSortable } from "../../app/sortable.tsx";

const CONTROL_CARDS = ["mode", "limits", "hwm", "sent"];
const CONTROL_LABEL: Record<string, string> = { mode: "Mode", limits: "Drawdown limits", hwm: "High water mark", sent: "Sent from this console" };

const OUTCOME_LABEL: Record<ControlAction["outcome"], string> = {
  sending: "Sending…",
  waiting: "Waiting for the strategy",
  applied: "Applied",
  refused: "Refused",
  unconfirmed: "Not confirmed",
  "no reply": "No reply",
};
const OUTCOME_TONE: Partial<Record<ControlAction["outcome"], string>> = {
  applied: "ok", refused: "critical", unconfirmed: "critical", "no reply": "warning",
};

export function ControlsTab({ strategy }: { strategy: Strategy }) {
  const control = useStrategyControl();
  const current = settableMode(strategy.mode);
  const pending = state.pending.get(strategy.strategy_id);
  const { busy, stale, reason, allows } = controlState(strategy);
  const actions = state.actions.get(strategy.strategy_id) ?? [];
  // Stopping is always allowed; anything else needs a current status and no change on its way.
  const locked = !controlsEnabled || busy || stale;
  const [reduce, setReduce] = useState(String(strategy.drawdown_reduce ?? ""));
  const [shutdown, setShutdown] = useState(String(strategy.drawdown_shutdown ?? ""));
  const [errors, setErrors] = useState<{ reduce?: string; shutdown?: string }>({});
  const unit = quoteOf(tradedInstruments(strategy));
  const inUnit = (label: string) => (unit ? `${label} (${unit})` : label);
  const refused = controlsEnabled && state.controlsRefused;
  const options = useRef<(HTMLButtonElement | null)[]>([]);

  // A new strategy, or limits changed elsewhere, refill the form.
  useEffect(() => {
    setReduce(String(strategy.drawdown_reduce ?? ""));
    setShutdown(String(strategy.drawdown_shutdown ?? ""));
    setErrors({});
  }, [strategy.strategy_id, strategy.drawdown_reduce, strategy.drawdown_shutdown]);

  const submit = (event: FormEvent) => {
    event.preventDefault();
    const r = Number(reduce);
    const s = Number(shutdown);
    // As the bot checks them: 0 turns a limit off, and the order only matters when both are on.
    const bad = (text: string, value: number) => (text.trim() === "" || !(Number.isFinite(value) && value >= 0) ? "A number of 0 or more; 0 turns it off" : undefined);
    const found = { reduce: bad(reduce, r), shutdown: bad(shutdown, s) };
    if (!found.reduce && !found.shutdown && r > 0 && s > 0 && r > s) found.reduce = "Must not be above shutdown";
    setErrors(found);
    if (found.reduce || found.shutdown) return;
    control.setLimits(strategy, r, s);
  };
  const unchanged = Number(reduce) === Number(strategy.drawdown_reduce) && Number(shutdown) === Number(strategy.drawdown_shutdown)
    && reduce.trim() !== "" && shutdown.trim() !== "";

  // A radio group: one tab stop, arrows move between the modes.
  const onModeKey = (event: KeyboardEvent<HTMLDivElement>) => {
    const step = event.key === "ArrowRight" || event.key === "ArrowDown" ? 1 : event.key === "ArrowLeft" || event.key === "ArrowUp" ? -1 : 0;
    if (!step) return;
    event.preventDefault();
    const at = options.current.indexOf(document.activeElement as HTMLButtonElement);
    const next = (Math.max(0, at) + step + MODE_CHOICES.length) % MODE_CHOICES.length;
    options.current[next]?.focus();
  };
  const hwm = f.finite(strategy.high_water_mark);
  const drawdownNow = f.finite(strategy.drawdown);

  // Slots: one full width, two side by side, one full width. A card dropped
  // on another trades places with it and takes that slot's width.
  const sortable = useSortable("controls", actions.length ? CONTROL_CARDS : CONTROL_CARDS.filter(id => id !== "sent"), { label: id => CONTROL_LABEL[id], swap: true });
  const cards: Record<string, ReactNode> = {
    mode: (
      <Card flush>
        <CardHeader reorder={sortable.reorder("mode")} title="Mode" subtitle={pending ? `Now ${f.modeLabel(strategy.mode)} · ${pendingLabel(pending)}` : `Now ${f.modeLabel(strategy.mode)}`} />
        <div className="mode-options" role="radiogroup" aria-label="Mode" onKeyDown={onModeKey}>
          {MODE_CHOICES.map((choice, i) => {
            const checked = current === choice.mode;
            // The current mode stays focusable (it is the group's tab stop); it just does nothing.
            const blocked = !checked && !allows(choice.mode);
            return (
              <button
                key={choice.mode}
                ref={el => { options.current[i] = el; }}
                type="button"
                role="radio"
                aria-checked={checked}
                aria-disabled={checked || blocked}
                tabIndex={checked ? 0 : -1}
                className={cx("mode-option", choice.mode === "Stopped" && "mode-option--danger", blocked && "mode-option--blocked")}
                onClick={() => { if (!checked && !blocked) control.setMode(strategy, choice.mode); }}
              >
                <span className="mode-option__label">{choice.label}{checked ? <span className="mode-option__now">Now</span> : null}</span>
                <span className="mode-option__text">{choice.text}</span>
                {blocked && reason && controlsEnabled ? <span className="mode-option__reason">{reason}</span> : null}
              </button>
            );
          })}
        </div>
      </Card>
    ),
    limits: (
      <Card flush>
        <CardHeader reorder={sortable.reorder("limits")} title="Drawdown limits" subtitle={`Drawdown now ${strategy.drawdown == null ? "unknown (mark invalid)" : f.fixed(strategy.drawdown, 2)} · 0 turns a limit off`} />
        <form className="limits" onSubmit={submit}>
          <TextField label={inUnit("Reduce at")} type="number" step="any" min="0" value={reduce} error={errors.reduce} onChange={e => { setReduce(e.target.value); setErrors({}); }} disabled={locked} />
          <TextField label={inUnit("Shutdown at")} type="number" step="any" min="0" value={shutdown} error={errors.shutdown} onChange={e => { setShutdown(e.target.value); setErrors({}); }} disabled={locked} />
          <Button type="submit" variant="primary" disabled={locked || unchanged} title={unchanged ? "These are the limits in effect" : undefined}>
            {pending?.kind === "limits" ? "Applying…" : "Apply limits"}
          </Button>
        </form>
      </Card>
    ),
    hwm: (
      <Card flush>
        <CardHeader reorder={sortable.reorder("hwm")} title="High water mark" subtitle={inUnit(f.fixed(strategy.high_water_mark, 2))} />
        <div className="hwm">
          {/* Holding skips the dialog, so what the reset does is spelled out here. */}
          <p className="muted">
            Resetting moves it from {hwm == null ? "—" : f.fixed(hwm, 2)} to the current PnL, {f.signed(strategy.pnl, 2)},
            so drawdown goes from {drawdownNow == null ? "—" : f.fixed(drawdownNow, 2)} to 0. That loosens the limits in effect.
          </p>
          <HoldButton
            disabled={locked}
            doneLabel="Sent"
            onConfirm={() => control.resetHighWaterMark(strategy, true)}
            onKeyboard={() => control.resetHighWaterMark(strategy)}
          >
            Hold to reset high water mark
          </HoldButton>
        </div>
      </Card>
    ),
    sent: (
      <Card flush>
        <CardHeader reorder={sortable.reorder("sent")} title="Sent from this console" subtitle="This session only" />
        <ol className="actions-log">
          {actions.map(action => (
            <li key={`${action.at}-${action.what}`} className="actions-log__item">
              <span className="actions-log__time">{f.clock(action.at)}</span>
              <span className="actions-log__what">{action.what}</span>
              <span className={cx("actions-log__outcome", OUTCOME_TONE[action.outcome] && `actions-log__outcome--${OUTCOME_TONE[action.outcome]}`)}>
                {OUTCOME_LABEL[action.outcome]}{action.detail ? `: ${action.detail}` : ""}
              </span>
            </li>
          ))}
        </ol>
      </Card>
    ),
  };
  return (
    <div className="controls">
      {refused
        ? <Notice>The backend refuses controls: it was started read-only. Modes and limits can only be changed through a backend that accepts them.</Notice>
        : controlsEnabled
          ? <Notice tone="warning">Changes here go to the live strategy. Each one asks for confirmation first; a reset is confirmed by holding its button.</Notice>
          : <Notice>This console is read-only. Start it with <code>WHITEROSE_CONTROLS=1</code>, against a backend that accepts controls, to change modes and limits.</Notice>}
      {controlsEnabled && !refused && reason ? <Notice tone={busy ? "info" : "warning"}>{reason}.</Notice> : null}
      <div ref={sortable.container} className="card-slots">
        {sortable.order.map((id, index) => <div key={id} {...sortable.slot((index === 1 || index === 2) && "card-slots__half")}>{cards[id]}</div>)}
        {sortable.live}
      </div>
    </div>
  );
}
