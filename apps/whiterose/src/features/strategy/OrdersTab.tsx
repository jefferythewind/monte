import { Card, CardHeader, DataTable, EmptyState, Tag, type Column } from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { botAgeMs, state } from "../../lib/store.ts";
import type { Actor, Order, Strategy } from "../../lib/types.ts";
import { MarketName } from "../assets/MarketIdentity.tsx";
import { FundsCard } from "./Funds.tsx";

const side = (order: Order) => <Tag tone={order.side === "buy" ? "bid" : "ask"}>{order.side === "buy" ? "Buy" : "Sell"}</Tag>;

// The bot's order states (`order_status_text`).
const STATUS_TONE: Record<string, "neutral" | "accent" | "warning" | "ok"> = {
  resting: "accent", pending_submit: "neutral", pending_fill: "ok",
  pending_cancel: "warning", pending_submit_and_cancel: "warning",
};

const openColumns = (strategy: Strategy): Column<Order>[] => [
  { key: "side", header: "Side", render: side },
  { key: "instrument", header: "Market", render: o => <MarketName instrument={o.instrument} size="sm" /> },
  { key: "price", header: "Price", align: "right", render: o => f.price(o.price) },
  { key: "remaining", header: "Remaining", align: "right", render: o => <>{f.quantity(o.remaining_quantity)}<span className="subtle"> / {f.quantity(o.quantity)}</span></> },
  { key: "status", header: "Status", render: o => <Tag tone={STATUS_TONE[o.status ?? ""] ?? "neutral"}>{String(o.status ?? "").replace(/_/g, " ")}</Tag> },
  { key: "actor", header: "Actor", render: o => <span className="muted">{o.actor_id}</span> },
  { key: "tif", header: "TIF", render: o => <span className="muted mono">{o.time_in_force}</span> },
  { key: "age", header: "Age", align: "right", render: o => <span className="muted">{f.age(botAgeMs(strategy, o.created_timestamp))}</span> },
];

const fillColumns: Column<Order>[] = [
  { key: "side", header: "Side", render: side },
  { key: "instrument", header: "Market", render: o => <MarketName instrument={o.instrument} size="sm" /> },
  { key: "price", header: "Price", align: "right", render: o => f.price(o.price) },
  { key: "filled", header: "Filled", align: "right", render: o => f.quantity(o.filled_quantity) },
  { key: "fee", header: "Fee", align: "right", render: o => <span className="muted">{f.fixed(o.fee_quote, 4)}</span> },
  { key: "actor", header: "Actor", render: o => <span className="muted">{o.actor_id}</span> },
  { key: "time", header: "Time (UTC)", align: "right", render: o => <span className="muted">{f.clock(Number(o.updated_timestamp) / 1e6)}</span> },
];

const actorColumns: Column<Actor>[] = [
  { key: "actor", header: "Actor", render: a => a.actor_id },
  { key: "type", header: "Type", render: a => <span className="muted">{a.actor_type}</span> },
  { key: "instrument", header: "Market", render: a => (a.instrument ? <MarketName instrument={a.instrument} size="sm" /> : null) },
  { key: "valuation", header: "Valuation", render: a => <span className="muted mono">{a.valuation}</span> },
  { key: "fv", header: "Fair value", align: "right", render: a => (a.fair_value_is_valid ? f.price(a.fair_value_number ?? a.fair_value) : <span className="warning-text">invalid</span>) },
];

export function OrdersTab({ strategy }: { strategy: Strategy }) {
  const active = (strategy.active_orders ?? []).slice().sort((a, b) =>
    (a.side === b.side ? 0 : a.side === "sell" ? -1 : 1) || Number(b.price) - Number(a.price));
  // What this console saw fill, partial fills included; the bot itself only lists the last few seconds.
  const filled = (state.fillTape.get(strategy.strategy_id) ?? []).slice().reverse();
  const orderKey = (o: Order) => `${o.side}|${o.instrument}|${o.price}|${o.created_timestamp}|${o.actor_id}`;
  return (
    <div className="orders">
      <Card flush>
        <CardHeader title="Open orders" subtitle={String(active.length)} />
        <DataTable label="Open orders" dense height={40 + 6 * 40} scope={strategy.strategy_id} columns={openColumns(strategy)} rows={active} rowKey={orderKey} empty={<EmptyState title="No open orders" />} />
      </Card>
      <Card flush>
        <CardHeader title="Recent fills" subtitle={filled.length ? `Last ${filled.length} seen by this console` : "Since this console opened"} />
        <DataTable label="Recent fills" dense height={40 + 8 * 40} scope={strategy.strategy_id} columns={fillColumns} rows={filled} rowKey={o => `${orderKey(o)}|${o.updated_timestamp}|${o.filled_quantity}`} empty={<EmptyState title="No fills since this console opened" />} />
      </Card>
      <div className="orders__pair">
        <Card flush>
          <CardHeader title="Actors" subtitle="Where each part of the strategy values its market" />
          <DataTable label="Actors" dense columns={actorColumns} rows={strategy.actors ?? []} rowKey={a => a.actor_id} empty={<EmptyState title="No actors reported" />} />
        </Card>
        <Card flush>
          <CardHeader title="Funds" subtitle="Deposit value, gas and balances per wallet" />
          <FundsCard strategy={strategy} />
        </Card>
      </div>
    </div>
  );
}
