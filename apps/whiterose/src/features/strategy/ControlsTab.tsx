import { useEffect, useState, type FormEvent } from "react";
import { Button, Card, CardHeader, HoldButton, Notice, TextField, cx, useToast } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { controlsEnabled } from "../../lib/api.ts";
import type { Strategy } from "../../lib/types.ts";
import { MODE_CHOICES, controlState, pendingLabel, settableMode, useStrategyControl } from "../../app/controls.tsx";
import { state, type ControlAction } from "../../lib/store.ts";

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
  const toast = useToast();
  const current = settableMode(strategy.mode);
  const pending = state.pending.get(strategy.strategy_id);
  const { busy, stale, reason, allows } = controlState(strategy);
  const actions = state.actions.get(strategy.strategy_id) ?? [];
  // Stopping is always allowed; anything else needs a current status and no change on its way.
  const locked = !controlsEnabled || busy || stale;
  const [reduce, setReduce] = useState(String(strategy.drawdown_reduce ?? ""));
  const [shutdown, setShutdown] = useState(String(strategy.drawdown_shutdown ?? ""));

  // A new strategy, or limits changed elsewhere, refill the form.
  useEffect(() => {
    setReduce(String(strategy.drawdown_reduce ?? ""));
    setShutdown(String(strategy.drawdown_shutdown ?? ""));
  }, [strategy.strategy_id, strategy.drawdown_reduce, strategy.drawdown_shutdown]);

  const submit = (event: FormEvent) => {
    event.preventDefault();
    const r = Number(reduce);
    const s = Number(shutdown);
    // As the bot checks them: 0 turns a limit off, and the order only matters when both are on.
    if (!(Number.isFinite(r) && r >= 0) || !(Number.isFinite(s) && s >= 0) || reduce.trim() === "" || shutdown.trim() === "") {
      return toast("Limits must be numbers of 0 or more; 0 turns a limit off", "error");
    }
    if (r > 0 && s > 0 && r > s) return toast("Reduce must not be above shutdown", "error");
    control.setLimits(strategy, r, s);
  };

  return (
    <div className="controls">
      {controlsEnabled
        ? <Notice tone="warning">Changes here go to the live strategy. Each one asks for confirmation first; a reset is confirmed by holding its button.</Notice>
        : <Notice>This console is read-only. Start it with <code>WHITEROSE_CONTROLS=1</code>, against a backend that accepts controls, to change modes and limits.</Notice>}
      {controlsEnabled && reason ? <Notice tone={busy ? "info" : "warning"}>{reason}.</Notice> : null}
      <Card flush>
        <CardHeader title="Mode" subtitle={pending ? `Now ${f.modeLabel(strategy.mode)} · ${pendingLabel(pending)}` : `Now ${f.modeLabel(strategy.mode)}`} />
        <div className="mode-options" role="radiogroup" aria-label="Mode">
          {MODE_CHOICES.map(choice => (
            <button
              key={choice.mode}
              type="button"
              role="radio"
              aria-checked={current === choice.mode}
              className={cx("mode-option", choice.mode === "Stopped" && "mode-option--danger")}
              disabled={current === choice.mode || !allows(choice.mode)}
              onClick={() => control.setMode(strategy, choice.mode)}
            >
              <span className="mode-option__label">{choice.label}</span>
              <span className="mode-option__text">{choice.text}</span>
            </button>
          ))}
        </div>
      </Card>
      <div className="controls__pair">
        <Card flush>
          <CardHeader title="Drawdown limits" subtitle={`Drawdown now ${strategy.drawdown == null ? "unknown (mark invalid)" : f.fixed(strategy.drawdown, 2)} · 0 turns a limit off`} />
          <form className="limits" onSubmit={submit}>
            <TextField label="Reduce at" type="number" step="any" min="0" value={reduce} onChange={e => setReduce(e.target.value)} disabled={locked} />
            <TextField label="Shutdown at" type="number" step="any" min="0" value={shutdown} onChange={e => setShutdown(e.target.value)} disabled={locked} />
            <Button type="submit" variant="primary" disabled={locked}>{pending?.kind === "limits" ? "Applying…" : "Apply limits"}</Button>
          </form>
        </Card>
        <Card flush>
          <CardHeader title="High water mark" subtitle={f.fixed(strategy.high_water_mark, 2)} />
          <div className="hwm">
            <p className="muted">Resetting sets the high water mark to the current PnL, so drawdown starts again from zero.</p>
            <HoldButton
              disabled={locked}
              doneLabel="Reset sent"
              onConfirm={() => control.resetHighWaterMark(strategy, true)}
              onKeyboard={() => control.resetHighWaterMark(strategy)}
            >
              Hold to reset high water mark
            </HoldButton>
          </div>
        </Card>
      </div>
      {actions.length ? (
        <Card flush>
          <CardHeader title="Sent from this console" subtitle="This session only" />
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
      ) : null}
    </div>
  );
}
