import { useEffect, useState, type FormEvent } from "react";
import { Button, Card, CardHeader, HoldButton, Notice, TextField, cx, useToast } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { controlsEnabled } from "../../lib/api.ts";
import type { Strategy } from "../../lib/types.ts";
import { MODE_CHOICES, settableMode, useStrategyControl } from "../../app/controls.tsx";

export function ControlsTab({ strategy }: { strategy: Strategy }) {
  const control = useStrategyControl();
  const toast = useToast();
  const current = settableMode(strategy.mode);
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
    if (!(r > 0) || !(s > 0)) return toast("Limits must be positive numbers", "error");
    if (r > s) return toast("Reduce must not be above shutdown", "error");
    control.setLimits(strategy, r, s);
  };

  return (
    <div className="controls">
      {controlsEnabled
        ? <Notice tone="warning">Changes here go to the live strategy. Each one asks for confirmation first; a reset is confirmed by holding its button.</Notice>
        : <Notice>This console is read-only. Start it with <code>WHITEROSE_CONTROLS=1</code>, against a backend that accepts controls, to change modes and limits.</Notice>}
      <Card flush>
        <CardHeader title="Mode" subtitle={`Now ${f.modeLabel(strategy.mode)}`} />
        <div className="mode-options" role="radiogroup" aria-label="Mode">
          {MODE_CHOICES.map(choice => (
            <button
              key={choice.mode}
              type="button"
              role="radio"
              aria-checked={current === choice.mode}
              className={cx("mode-option", choice.mode === "Stopped" && "mode-option--danger")}
              disabled={!controlsEnabled || current === choice.mode}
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
          <CardHeader title="Drawdown limits" subtitle={`Drawdown now ${f.fixed(strategy.drawdown, 2)}`} />
          <form className="limits" onSubmit={submit}>
            <TextField label="Reduce at" type="number" step="any" min="0" value={reduce} onChange={e => setReduce(e.target.value)} disabled={!controlsEnabled} />
            <TextField label="Shutdown at" type="number" step="any" min="0" value={shutdown} onChange={e => setShutdown(e.target.value)} disabled={!controlsEnabled} />
            <Button type="submit" variant="primary" disabled={!controlsEnabled}>Apply limits</Button>
          </form>
        </Card>
        <Card flush>
          <CardHeader title="High water mark" subtitle={f.fixed(strategy.high_water_mark, 2)} />
          <div className="hwm">
            <p className="muted">Resetting sets the high water mark to the current PnL, so drawdown starts again from zero.</p>
            <HoldButton
              disabled={!controlsEnabled}
              doneLabel="Reset sent"
              onConfirm={() => control.resetHighWaterMark(strategy, true)}
              onKeyboard={() => control.resetHighWaterMark(strategy)}
            >
              Hold to reset high water mark
            </HoldButton>
          </div>
        </Card>
      </div>
    </div>
  );
}
