// A strategy's alerts in a slot of fixed height. Alerts come and go with the
// market; the slot does not, so nothing under it moves when one fires. It
// shows the worst alert, with the others a step away.

import { useEffect, useState } from "react";
import { Icon, IconButton, cx } from "../../ds/index.ts";
import { setAcked, state } from "../../lib/store.ts";
import "./alertslot.css";

export function AlertSlot({ strategyId, className }: { strategyId: string; className?: string }) {
  const all = state.alertsByStrategy.get(strategyId) ?? [];
  // Acknowledged alerts step aside; the slot shows what still needs a look.
  const alerts = all.filter(a => !a.acked);
  const acked = all.length - alerts.length;
  const [at, setAt] = useState(0);
  // Alerts are sorted worst first; when the list changes, show the worst again.
  const signature = alerts.map(a => a.key).join("|");
  useEffect(() => setAt(0), [signature]);
  const index = Math.min(at, Math.max(0, alerts.length - 1));
  const alert = alerts[index];
  const tone = !alert ? "ok" : alert.severity === "critical" ? "critical" : "warning";

  return (
    <div className={cx("alert-slot", `alert-slot--${tone}`, className)} role="group" aria-label="Alerts">
      {/* Only what the alert is gets announced; its detail holds numbers that change every second. */}
      <span className="sr-only" role="status" aria-live="polite">{alert ? `${alert.severity}: ${alert.title}` : "All clear"}</span>
      <span className="alert-slot__icon">
        <Icon name={tone === "ok" ? "check" : tone === "critical" ? "critical" : "alert"} size={16} />
      </span>
      {/* Keyed by alert, so a change cross-fades instead of snapping. */}
      {/* Focusable when there is an alert, so its full text (cut to one line here) can be read from the keyboard. */}
      <div key={alert?.key ?? "clear"} className="alert-slot__text" data-tip={alert ? `${alert.title}\n${alert.detail}` : undefined} tabIndex={alert ? 0 : undefined}>
        <b>{alert ? alert.title : "All clear"}</b>
        <span>{alert ? alert.detail : acked ? `Nothing new; ${acked} acknowledged` : "Nothing needs attention"}</span>
      </div>
      {alert ? (
        <IconButton icon="check" size="sm" variant="ghost" label="Acknowledge: stop counting it until it changes" onClick={() => setAcked(alert, true)} />
      ) : null}
      {alerts.length > 1 ? (
        <div className="alert-slot__pager">
          <span className="alert-slot__count">{index + 1}/{alerts.length}</span>
          <IconButton icon="chevronLeft" size="sm" variant="ghost" label="Previous alert" onClick={() => setAt((index - 1 + alerts.length) % alerts.length)} />
          <IconButton icon="chevronRight" size="sm" variant="ghost" label="Next alert" onClick={() => setAt((index + 1) % alerts.length)} />
        </div>
      ) : null}
    </div>
  );
}
