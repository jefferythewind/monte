import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useArrivals, Card, CardHeader, Icon, SearchField, Segmented, Switch, cx, useToast } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { countsAsError } from "../../lib/health.ts";
import { setReadingLog, state, useTopics } from "../../lib/store.ts";
import type { LogLine } from "../../lib/types.ts";

type Filter = "all" | "errors" | "fills" | "orders";

/** Block explorer for transaction hashes. */
const TX_EXPLORER = "https://monadvision.com/tx/";

const FILTERS: { value: Filter; label: string; title?: string }[] = [
  { value: "all", label: "All" },
  { value: "errors", label: "Problems", title: "Errors and warnings: feed repairs and dropped log batches are warnings" },
  { value: "fills", label: "Fills" },
  { value: "orders", label: "Orders" },
];

function visible(line: LogLine, filter: Filter, query: string) {
  if (filter === "errors" && line.level !== "error" && line.level !== "warn") return false;
  if (filter === "fills" && !/fill/.test(line.kind ?? "")) return false;
  if (filter === "orders" && !/submit|cancel|modify|ack|reject/.test(line.kind ?? "")) return false;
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

  // Errors count as read only while this log is actually on screen: the tab
  // in front, and the log scrolled into view rather than below the books.
  useEffect(() => {
    let inView = typeof IntersectionObserver === "undefined";
    const sync = () => setReadingLog(document.visibilityState === "visible" && inView ? strategyId : null);
    const observer = typeof IntersectionObserver === "undefined" ? null : new IntersectionObserver(entries => {
      inView = entries.some(entry => entry.isIntersecting);
      sync();
    }, { threshold: 0.25 });
    if (observer && list.current) observer.observe(list.current);
    sync();
    document.addEventListener("visibilitychange", sync);
    return () => {
      observer?.disconnect();
      document.removeEventListener("visibilitychange", sync);
      setReadingLog(null);
    };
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
          // Order actions take the book's side colours; fills keep their own.
          const kind = line.kind ?? "";
          const tint = level !== "info" || !line.side ? null
            : kind === "fill" ? "fill" : /^(submit|cancel|modify|ack|cancel_ack|modify_ack)$/.test(kind) ? (line.side === "buy" ? "bid" : "ask") : null;
          const hash = line.transaction_hash && /^0x[0-9a-fA-F]{64}$/.test(line.transaction_hash) ? line.transaction_hash : null;
          return (
            <div
              key={line.id ?? index}
              className={cx("log__line", `log__line--${level}`, tint && `log__line--${tint}`, fresh.has(String(line.id ?? index)) && "is-new")}
              title={line.internal_order_id ? `order ${line.internal_order_id}` : undefined}
            >
              <span className="log__time">{f.clockMs(Number(line.timestamp_ns) / 1e6)}</span>
              <span className="log__text">
                {line.text}
                {line.reject_reason ? <em> {line.reject_reason}</em> : null}
              </span>
              {line.transaction_hash ? (
                <span className="log__tx">
                  {hash ? (
                    <a className="log__hash" href={`${TX_EXPLORER}${hash}`} target="_blank" rel="noopener noreferrer" data-tip="Open in the explorer">
                      {f.shortHash(hash)}
                    </a>
                  ) : <span className="log__hash">{f.shortHash(line.transaction_hash)}</span>}
                  <button type="button" className="log__hash log__hash--copy" aria-label="Copy transaction hash" data-tip="Copy transaction hash" onClick={() => copy(line.transaction_hash!)}>
                    <Icon name="copy" size={12} />
                  </button>
                </span>
              ) : null}
            </div>
          );
        })}
      </div>
    </Card>
  );
}
