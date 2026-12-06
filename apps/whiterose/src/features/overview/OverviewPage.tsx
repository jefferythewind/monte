// The fleet at a glance: totals, what needs attention, and every strategy.
// Triage happens here; operating one strategy happens on its own page.

import { useArrivals,
  Card, CardHeader, DataTable, EmptyState, FilterPill, Icon, PageHeader, Select, Stat, StatGroup, Tag,
  type Column,
} from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { feedProblems } from "../../lib/health.ts";
import {
  setHealthFilter, setPref, severityOf, state, strategyInstruments, tradedInstruments, ui, useTopics, type TableView,
} from "../../lib/store.ts";
import type { Severity, Strategy } from "../../lib/types.ts";
import { backendLabel } from "../../lib/api.ts";
import { navigate } from "../../app/router.ts";
import { COLUMNS, VIEWS, VIEW_KEYS, firstDirection, sortedStrategies } from "../strategies/model.tsx";
import { ModeTag, SEVERITY_LABEL, SeverityDot, StrategyTitle, TelemetryLabel } from "../strategies/bits.tsx";
import "./overview.css";

function fleetTotals() {
  const counts: Record<Severity, number> = { critical: 0, warning: 0, ok: 0 };
  let pnl = 0, pnlKnown = false, fills = 0, volume = 0;
  const feeds = new Map<string, boolean>();
  for (const s of state.strategies.values()) {
    counts[severityOf(s.strategy_id)] += 1;
    const value = f.finite(s.pnl);
    if (value != null) { pnl += value; pnlKnown = true; }
    fills += Number(s.fills) || 0;
    volume += Number(s.fill_volume_quote) || 0;
    for (const feed of s.feeds ?? []) feeds.set(feed.instrument, (feeds.get(feed.instrument) ?? false) || feedProblems(feed).length > 0);
  }
  const badFeeds = Array.from(feeds.values()).filter(Boolean).length;
  return { counts, pnl: pnlKnown ? pnl : null, fills, volume, feeds: feeds.size, badFeeds };
}

function FleetStats() {
  const t = fleetTotals();
  const attention = t.counts.critical + t.counts.warning;
  return (
    <Card className="fleet-stats">
      <StatGroup label="Fleet totals" min={160}>
        <Stat label="Net PnL" info="Sum of every strategy's PnL, net of fees, in quote currency" value={t.pnl == null ? "—" : f.signed(t.pnl, 2)} tone={f.tone(t.pnl)} sub={`${state.strategies.size} strategies`} />
        <Stat
          label="Needs attention"
          info="Strategies with at least one critical or warning alert"
          value={attention}
          tone={t.counts.critical ? "critical" : attention ? "warning" : ""}
          sub={<>{t.counts.critical} critical · {t.counts.warning} warning</>}
        />
        <Stat label="Feeds valid" info="Market data feeds the strategies read, counted once each" value={<>{t.feeds - t.badFeeds}<span className="muted fleet-stats__of"> / {t.feeds}</span></>} tone={t.badFeeds ? "critical" : ""} sub={t.badFeeds ? `${t.badFeeds} invalid` : "All books trusted"} />
        <Stat label="Fills" value={t.fills.toLocaleString("en-US")} sub="This run" />
        <Stat label="Volume" info="Quote amount filled this run" value={f.usd(t.volume)} sub="Quote filled" />
      </StatGroup>
    </Card>
  );
}

function AlertsCard() {
  useTopics("alerts");
  const fresh = useArrivals(state.alerts.map(a => a.key));
  const alerts = state.alerts;
  // Always on screen and always the same height: the table below never moves.
  const critical = alerts.filter(a => a.severity === "critical").length;
  return (
    <Card flush className="alerts-card" aria-labelledby="alerts-title">
      <CardHeader
        id="alerts-title"
        title="Needs attention"
        subtitle={alerts.length ? `${alerts.length} alert${alerts.length === 1 ? "" : "s"}${critical ? `, ${critical} critical` : ""}` : "All clear"}
      />
      <ul className="alert-list">
        {alerts.length === 0 ? <li className="alert-list__clear"><Icon name="check" size={16} /> Nothing needs attention</li> : null}
        {alerts.map(alert => (
          <li key={alert.key} className={fresh.has(alert.key) ? "is-new" : undefined}>
            <button type="button" className={`alert-row alert-row--${alert.severity}`} onClick={() => navigate({ page: "strategy", id: alert.strategyId })}>
              <span className="alert-row__icon"><Icon name={alert.severity === "critical" ? "critical" : "alert"} size={16} /></span>
              <span className="alert-row__title">{alert.title}</span>
              <span className="alert-row__source">{f.strategyName(alert.strategyId)}</span>
              <span className="alert-row__detail">{alert.detail}</span>
              <span className="alert-row__age">{alert.since ? `for ${f.duration(Date.now() - alert.since)}` : ""}</span>
              <Icon name="chevronRight" size={14} className="alert-row__go" />
            </button>
          </li>
        ))}
      </ul>
    </Card>
  );
}

function StrategiesCard() {
  const { prefs } = state;
  const filter = ui.healthFilter;
  const view = VIEWS[prefs.tableView] ?? VIEWS.overview;
  const rows = sortedStrategies(filter);
  const counts: Record<Severity, number> = { critical: 0, warning: 0, ok: 0 };
  for (const s of state.strategies.values()) counts[severityOf(s.strategy_id)] += 1;

  const columns: Column<Strategy>[] = [
    { key: "severity", header: <span className="sr-only">Severity</span>, sortable: true, title: "Sort by severity", width: 20, render: s => <SeverityDot severity={severityOf(s.strategy_id)} /> },
    { key: "name", header: "Strategy", sortable: true, render: s => <StrategyTitle strategy={s} markets={tradedInstruments(s)} /> },
    { key: "telemetry", header: "Status", sortable: true, render: s => <TelemetryLabel strategy={s} /> },
    { key: "mode", header: "Mode", sortable: true, render: s => <ModeTag mode={s.mode} /> },
    { key: "pnl", header: "PnL", sortable: true, align: "right", render: s => <span className={`pnl-cell ${f.tone(s.pnl)}`}>{f.signed(s.pnl, 2)}</span> },
    ...view.columns.map(key => {
      const column = COLUMNS[key];
      return { key, header: column.label, title: column.title, sortable: true, align: column.align ?? "left", render: column.render } satisfies Column<Strategy>;
    }),
  ];

  const onSort = (key: string) => {
    const sort = prefs.sort;
    setPref("sort", { key, dir: sort.key === key ? (sort.dir === 1 ? -1 : 1) : firstDirection(key) });
  };

  const filters: (Severity | null)[] = [null, "critical", "warning", "ok"];
  return (
    <Card flush aria-labelledby="strategies-title">
      <CardHeader
        id="strategies-title"
        title="Strategies"
        actions={
          <>
            <div className="filter-row" role="group" aria-label="Filter by health">
              {filters.map(key => (
                <FilterPill
                  key={key ?? "all"}
                  pressed={filter === key}
                  onClick={() => setHealthFilter(filter === key ? null : key)}
                  count={key ? counts[key] : state.strategies.size}
                >
                  {key ? <span className={`filter-dot filter-dot--${key}`} /> : null}
                  {key ? SEVERITY_LABEL[key] : "All"}
                </FilterPill>
              ))}
            </div>
            <Select<TableView>
              label="Columns"
              value={prefs.tableView}
              onChange={value => setPref("tableView", value)}
              options={VIEW_KEYS.map((key, i) => ({ value: key, label: VIEWS[key].label, hint: VIEWS[key].hint, shortcut: String(i + 1) }))}
            />
          </>
        }
      />
      <DataTable
        label="Strategies"
        columns={columns}
        rows={rows}
        rowKey={s => s.strategy_id}
        sort={prefs.sort}
        onSort={onSort}
        selectedKey={prefs.selected}
        onRowClick={s => navigate({ page: "strategy", id: s.strategy_id })}
        className="strategies-table"
        empty={
          state.strategies.size === 0
            ? <EmptyState icon="pulse" title="No strategies reporting">Strategies appear here as soon as they publish their status.</EmptyState>
            : <EmptyState icon="check" title={`No ${filter ? SEVERITY_LABEL[filter].toLowerCase() : ""} strategies`} />
        }
      />
    </Card>
  );
}

export function OverviewPage() {
  useTopics("strategies", "alerts", "tick", "prefs");
  const instruments = new Set(Array.from(state.strategies.values()).flatMap(s => strategyInstruments(s)));
  return (
    <div className="page">
      <PageHeader
        title="Overview"
        subtitle={
          <>
            <span>{state.strategies.size} strategies</span>
            <span className="dot-sep" />
            <span>{instruments.size} markets</span>
            <span className="dot-sep" />
            <Tag outline>{backendLabel}</Tag>
          </>
        }
      />
      <div className="overview">
        <FleetStats />
        <AlertsCard />
        <StrategiesCard />
      </div>
    </div>
  );
}
