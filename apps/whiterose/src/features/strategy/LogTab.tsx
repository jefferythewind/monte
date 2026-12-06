import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useArrivals, Card, CardHeader, Icon, SearchField, Segmented, Switch, cx, useToast } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { countsAsError } from "../../lib/health.ts";
import { setReadingLog, state, useTopics } from "../../lib/store.ts";
import type { LogLine } from "../../lib/types.ts";

type Filter = "all" | "errors" | "fills" | "orders";

const FILTERS: { value: Filter; label: string }[] = [
  { value: "all", label: "All" },
  { value: "errors", label: "Errors" },
  { value: "fills", label: "Fills" },
  { value: "orders", label: "Orders" },
];

function visible(line: LogLine, filter: Filter, query: string) {
  if (filter === "errors" && line.level !== "error") return false;
  if (filter === "fills" && !/fill/.test(line.kind ?? "")) return false;
  if (filter === "orders" && !/submit|cancel|modify|ack/.test(line.kind ?? "")) return false;
  if (query && !String(line.text ?? "").toLowerCase().includes(query.toLowerCase())) return false;
  return true;
}

export function LogTab({ strategyId }: { strategyId: string }) {
  useTopics("log");
  const toast = useToast();
  const [filter, setFilter] = useState<Filter>("all");
  const [query, setQuery] = useState("");
  const [follow, setFollow] = useState(true);
  const list = useRef<HTMLDivElement>(null);

  // Errors count as read while this log is open.
  useEffect(() => {
    setReadingLog(strategyId);
    return () => setReadingLog(null);
  }, [strategyId]);

  const lines = (state.logs.get(strategyId) ?? []).filter(line => visible(line, filter, query)).slice(-600);
  // New lines tint briefly; changing strategy or filter is a new list, not news.
  const fresh = useArrivals(lines.map((line, i) => String(line.id ?? i)), `${strategyId}|${filter}|${query}`);

  useLayoutEffect(() => {
    if (follow && list.current) list.current.scrollTop = list.current.scrollHeight;
  });

  const onScroll = () => {
    const el = list.current;
    if (!el) return;
    const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
    if (atBottom !== follow) setFollow(atBottom);
  };

  const copy = (hash: string) => {
    navigator.clipboard?.writeText(hash).then(
      () => toast("Transaction hash copied", "ok", 1800),
      () => toast("Could not copy", "error"),
    );
  };

  return (
    <Card flush>
      <CardHeader
        title="Log"
        subtitle={`${lines.length} line${lines.length === 1 ? "" : "s"}`}
        actions={
          <>
            <Segmented label="Log filter" value={filter} onChange={setFilter} options={FILTERS} />
            <SearchField value={query} onChange={setQuery} placeholder="Filter lines" aria-label="Filter log lines" className="log-search" />
            <Switch checked={follow} onChange={setFollow}>Follow</Switch>
          </>
        }
      />
      <div className="log" ref={list} onScroll={onScroll} role="log" aria-label="Strategy log">
        {lines.length === 0 ? <div className="log__empty">No matching lines</div> : null}
        {lines.map((line, index) => {
          const level = line.level === "error" ? (countsAsError(line) ? "error" : "race") : line.level ?? "info";
          return (
            <div key={line.id ?? index} className={cx("log__line", `log__line--${level}`, fresh.has(String(line.id ?? index)) && "is-new")}>
              <span className="log__time">{f.clock(Number(line.timestamp_ns) / 1e6)}</span>
              <span className="log__text">
                {line.text}
                {line.reject_reason ? <em> {line.reject_reason}</em> : null}
              </span>
              {line.transaction_hash ? (
                <button type="button" className="log__hash" data-tip="Copy transaction hash" onClick={() => copy(line.transaction_hash!)}>
                  {f.shortHash(line.transaction_hash)}
                  <Icon name="copy" size={12} />
                </button>
              ) : null}
            </div>
          );
        })}
      </div>
    </Card>
  );
}
