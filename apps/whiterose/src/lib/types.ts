// Shapes the LiveViewer backend sends (crates/live_viewer). Fields are
// optional where the backend may leave them out; numbers may arrive as
// strings, so readers go through `finite` in format.ts.

export type Num = number | string | null | undefined;

export interface Level { price: Num; quantity: Num }

export interface Trade {
  side: "buy" | "sell";
  price: Num;
  quantity: Num;
  count?: number;
  last_trade_unix_ms?: Num;
}

export interface Book {
  instrument: string;
  bids?: Level[];
  asks?: Level[];
  best_bid?: Level | null;
  best_ask?: Level | null;
  mid?: number | null;
  spread_bps?: Num;
  publisher_sequence?: Num;
  trades?: Trade[];
  /** The backend's total of trades strictly inside the spread, which have no level of their own. */
  spread_trades?: Omit<Trade, "price"> | null;
  valid?: boolean;
  /** Set by the store: the mid of the previous update, for tick direction. */
  previousMid?: number | null;
}

export interface Feed {
  instrument: string;
  feed_id?: string;
  /** Market data channel; "default" when the venue has one. */
  channel?: string;
  valid?: boolean;
  stale?: boolean;
  crossed?: boolean;
  gapped?: boolean;
  event_ts_ns?: Num;
  received_ts_ns?: Num;
}

export interface Position { instrument: string; position: Num; starting_position?: Num }

export interface Markout { horizon_seconds: number; markout_quote: Num; fee_quote?: Num }

export interface Actor {
  actor_id: string;
  actor_type?: string;
  instrument?: string;
  valuation?: string;
  fair_value?: Num;
  fair_value_number?: Num;
  fair_value_is_valid?: boolean;
}

export interface Order {
  internal_order_id?: string;
  venue_order_id?: string | null;
  side: "buy" | "sell";
  instrument: string;
  price: Num;
  quantity?: Num;
  remaining_quantity?: Num;
  filled_quantity?: Num;
  status?: string;
  actor_id?: string;
  time_in_force?: string;
  fee_quote?: Num;
  created_timestamp?: Num;
  updated_timestamp?: Num;
}

export interface Balance { asset: string; kind?: string; amount: Num }
export interface Wallet {
  address: string;
  /** The market the wallet trades, when the strategy has several venues. */
  instrument?: string;
  balances?: Balance[];
  /** Spot: base deposits at the PnL mark plus quote deposits. Perps: collateral. */
  deposit_value?: { currency: string; amount: Num } | null;
  /** Native MON for gas; absent on venues that send no transactions. */
  native_balance?: Num;
  /** When the strategy last read the balances (it reads every 30 s). */
  updated_unix_ms?: Num;
  /** Why the last read failed. */
  error?: string | null;
}

export interface Strategy {
  strategy_id: string;
  mode?: string;
  positions?: Position[];
  pnl?: Num;
  high_water_mark?: Num;
  drawdown?: Num;
  drawdown_reduce?: Num;
  drawdown_shutdown?: Num;
  pnl_mark_valid?: boolean;
  fair_value?: Num;
  submit_actions_sent?: Num;
  cancel_actions_sent?: Num;
  fills?: Num;
  rejects?: Num;
  cancel_rejects?: Num;
  fill_volume_quote?: Num;
  gas_spent_mon?: Num;
  markouts?: Markout[];
  feeds_valid?: boolean;
  feeds?: Feed[];
  actors?: Actor[];
  active_orders?: Order[];
  recently_filled_orders?: Order[];
  wallet?: Wallet | null;
  wallets?: Wallet[];
  received_unix_ms?: Num;
  /** The bot's own clock when it published this status. */
  timestamp_ns?: Num;
  /** A new one means the strategy process restarted. */
  session_id?: string;
}

export interface LogLine {
  id?: number;
  timestamp_ns?: Num;
  level?: "info" | "warn" | "error" | string;
  kind?: string;
  text?: string;
  reject_reason?: string;
  transaction_hash?: string;
  side?: "buy" | "sell" | null;
  internal_order_id?: string | null;
}

export interface HistoryPoint {
  timestamp_ns: Num;
  pnl: Num;
  drawdown: Num;
  markouts?: Num[];
}

export interface History {
  points?: HistoryPoint[];
  horizons_seconds?: number[];
  /** The run the points belong to; a new session starts them over. */
  session_id?: string;
  sample_interval_ms?: number;
  capacity?: number;
}

export interface Snapshot {
  now_unix_ms?: number;
  book_depth?: number;
  status?: { connection?: string; message?: string };
  available_instruments?: string[];
  feeds?: Feed[];
  books?: Book[];
  strategies?: Strategy[];
}

export type Severity = "critical" | "warning" | "ok";

export interface Alert {
  key: string;
  strategyId: string;
  severity: Severity;
  title: string;
  detail: string;
  since?: number;
  /** The operator has seen it; it no longer counts until it changes. */
  acked?: boolean;
  /** Worth a desktop notification although not critical: something the strategy did by itself. */
  notify?: boolean;
}

export type ControlPayload =
  | { command: "set_mode"; mode: string }
  | { command: "set_drawdown_params"; drawdown_reduce: number; drawdown_shutdown: number }
  | { command: "reset_high_water_mark" };
