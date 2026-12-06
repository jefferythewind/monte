// Strategy controls with their confirmations. Every change to a live strategy
// goes through `useStrategyControl`, so none can skip the dialog.

import { useConfirm, useToast, type ConfirmOptions } from "../ds/index.ts";
import * as api from "../lib/api.ts";
import * as f from "../lib/format.ts";
import { putStrategy } from "../lib/store.ts";
import type { ControlPayload, Strategy } from "../lib/types.ts";

export const MODE_CHOICES = [
  { mode: "Normal", label: "Normal", text: "Quote both sides" },
  { mode: "ReducePosition", label: "Reduce", text: "Only place orders that reduce the position" },
  { mode: "Stopped", label: "Stopped", text: "Cancel orders and stop quoting" },
] as const;

/** The mode a control can set that matches the strategy's current mode. */
export function settableMode(mode: unknown): string {
  if (mode === "Stopped") return "Stopped";
  return String(mode ?? "").startsWith("ReducePosition") ? "ReducePosition" : "Normal";
}

export function useStrategyControl() {
  const confirm = useConfirm();
  const toast = useToast();

  // `held`: the operator already confirmed by holding a button down.
  async function send(strategy: Strategy, payload: ControlPayload, dialog: ConfirmOptions, held = false) {
    if (!held && !(await confirm(dialog))) return false;
    try {
      const result = await api.sendControl(strategy.strategy_id, payload);
      if (result.status) putStrategy(result.status);
      toast(result.accepted ? "Change sent" : `Refused: ${result.message || "unknown reason"}`, result.accepted ? "ok" : "error");
      return result.accepted;
    } catch (error) {
      toast(`Could not send: ${(error as Error).message}`, "error");
      return false;
    }
  }

  return {
    setMode(strategy: Strategy, mode: string, held = false) {
      const name = f.strategyName(strategy.strategy_id);
      const effect = mode === "Stopped"
        ? "Stopping cancels its orders and it stops quoting until set back to Normal."
        : mode === "ReducePosition" ? "It will only place orders that reduce its position."
          : "It will quote both sides again.";
      return send(strategy, { command: "set_mode", mode }, {
        title: `Switch ${name} to ${f.modeLabel(mode)}?`,
        body: <><b>{name}</b> is in <b>{f.modeLabel(strategy.mode)}</b>. {effect}</>,
        confirmLabel: `Switch to ${f.modeLabel(mode)}`,
        danger: mode === "Stopped",
      }, held);
    },
    setLimits(strategy: Strategy, reduce: number, shutdown: number) {
      return send(strategy, { command: "set_drawdown_params", drawdown_reduce: reduce, drawdown_shutdown: shutdown }, {
        title: "Change drawdown limits?",
        body: (
          <>
            <table className="ds-compare">
              <thead><tr><th /><th>Now</th><th>New</th></tr></thead>
              <tbody>
                <tr><td>Reduce at</td><td>{f.fixed(strategy.drawdown_reduce, 2)}</td><td><b>{f.fixed(reduce, 2)}</b></td></tr>
                <tr><td>Shutdown at</td><td>{f.fixed(strategy.drawdown_shutdown, 2)}</td><td><b>{f.fixed(shutdown, 2)}</b></td></tr>
              </tbody>
            </table>
            <p style={{ marginTop: 12 }}>Current drawdown is {f.fixed(strategy.drawdown, 2)}.</p>
          </>
        ),
        confirmLabel: "Apply limits",
      });
    },
    resetHighWaterMark(strategy: Strategy, held = false) {
      return send(strategy, { command: "reset_high_water_mark" }, {
        title: "Reset the high water mark?",
        body: (
          <>
            The high water mark of <b>{f.strategyName(strategy.strategy_id)}</b> moves
            from {f.fixed(strategy.high_water_mark, 2)} to its current PnL, {f.signed(strategy.pnl, 2)}.
            Drawdown restarts from zero, which loosens the limits in effect.
          </>
        ),
        confirmLabel: "Reset",
        danger: true,
      }, held);
    },
  };
}
