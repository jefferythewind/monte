//! Reading what the venue says about our transactions and orders: each
//! transaction's outcome, each order's status, and each trade.

use super::{
    CancelState, Carried, ClientIndex, EndKind, Ending, FEE_RATE_SCALE, LighterOrders, fatal,
};
use crate::worker::{Stamp, VenueEvent};
use algo_mm_core::{Side, Timestamp};
use algo_mm_execution::{ExecutionError, FillLiquidity, OrderEvent, RejectReason};
use serde_json::Value;

impl LighterOrders {
    /// Apply one message from the websocket. An error is fatal: the venue did
    /// something this state cannot account for, such as filling an order this
    /// strategy did not place.
    pub(crate) fn on_message(
        &mut self,
        message: &Value,
        now: Timestamp,
    ) -> Result<Vec<VenueEvent>, ExecutionError> {
        let mut events = Vec::new();
        let kind = message["type"].as_str().unwrap_or_default();
        let channel = message["channel"].as_str().unwrap_or_default();
        if channel.starts_with("account_orders") {
            let market = self.units.market_index.to_string();
            for order in message["orders"][market.as_str()]
                .as_array()
                .into_iter()
                .flatten()
            {
                self.on_order(order, now, &mut events)?;
            }
        } else if channel.starts_with("account_all_trades") {
            // The snapshot on subscribing repeats trades from before this
            // session; recovery reads the ones it missed itself.
            if kind.starts_with("update/") {
                let market = self.units.market_index.to_string();
                for trade in message["trades"][market.as_str()]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    self.apply_trade(trade, now, &mut events)?;
                }
            }
        } else if channel.starts_with("account_tx") {
            for tx in message["txs"].as_array().into_iter().flatten() {
                self.on_tx(tx, now, &mut events);
            }
        }
        Ok(events)
    }

    /// One transaction's outcome from `account_tx`.
    pub(super) fn on_tx(&mut self, tx: &Value, now: Timestamp, events: &mut Vec<VenueEvent>) {
        let Some(hash) = tx["hash"].as_str() else {
            return;
        };
        let hash = hash.trim_start_matches("0x");
        let status = tx["status"].as_i64();
        match status {
            // Failed before it was applied: no nonce consumed, and every
            // later transaction already sent fails too.
            Some(0) => {
                let Some(entry) = self.executing.remove(hash) else {
                    return;
                };
                self.next_nonce = None;
                let reason =
                    RejectReason::VenueError(format!("Lighter dropped the transaction: {tx}"));
                self.refuse(entry, reason, now, events);
            }
            Some(2) => {
                let Some(entry) = self.executing.remove(hash) else {
                    return;
                };
                let error = tx["event_info"]
                    .as_str()
                    .and_then(|info| serde_json::from_str::<Value>(info).ok())
                    .and_then(|info| info["ae"].as_str().map(str::to_owned))
                    .unwrap_or_default();
                if error.is_empty() {
                    return;
                }
                match entry {
                    // The order is gone already: a fill or another cancel
                    // ended it, and its own update says how.
                    Carried::Cancel(_) if is_order_gone(&error) => {}
                    _ => self.refuse(entry, applied_error_reason(&error), now, events),
                }
            }
            // Pending: wait for the outcome.
            _ => {}
        }
    }

    /// One `Order` from `account_orders`, or an order read during recovery.
    pub(super) fn on_order(
        &mut self,
        update: &Value,
        now: Timestamp,
        events: &mut Vec<VenueEvent>,
    ) -> Result<(), ExecutionError> {
        let Some(index) = update["client_order_index"].as_i64() else {
            return Ok(());
        };
        if !self.orders.contains_key(&index) {
            // Another run's order, or one of ours that has ended.
            return Ok(());
        }
        let status = update["status"].as_str().unwrap_or_default();
        // The venue's time, in microseconds; an update without it is
        // stamped on our clock and carries no venue time.
        let at = Stamp::from_us(update["transaction_time"].as_u64(), now);
        let order_index = update["order_index"].as_i64();
        let kind = match status {
            "open" => return self.acknowledge(index, order_index, at, events),
            "filled" => EndKind::Filled,
            "canceled-liquidation" => {
                return Err(fatal(format!(
                    "Lighter cancelled an order in a liquidation: {update}"
                )));
            }
            "canceled-post-only"
            | "canceled-margin-not-allowed"
            | "canceled-invalid-balance"
            | "canceled-position-not-allowed"
            | "canceled-reduce-only"
                if !self.orders[&index].accepted && self.orders[&index].filled == 0 =>
            {
                return self.reject_order(index, status, at, events);
            }
            status if status == "canceled" || status.starts_with("canceled-") => EndKind::Cancelled,
            // In progress, pending, or a trigger state: nothing yet.
            _ => return Ok(()),
        };
        let filled = update["filled_base_amount"]
            .as_str()
            .ok_or_else(|| "no filled_base_amount".to_owned())
            .and_then(|text| self.units.reported_quantity(text))
            .map_err(|error| fatal(format!("Lighter order update {error}: {update}")))?;
        let initial = update["initial_base_amount"]
            .as_str()
            .and_then(|text| self.units.reported_quantity(text).ok());
        let quantity = self.orders[&index].quantity;
        if initial.is_some_and(|initial| initial != quantity) || filled > quantity {
            return Err(fatal(format!(
                "Lighter order update does not match the order's size {}: {update}",
                self.units.signed_quantity_text(i128::from(quantity))
            )));
        }
        self.acknowledge(index, order_index, at, events)?;
        if let Some(order) = self.orders.get_mut(&index) {
            order.ending = Some(Ending {
                kind,
                venue_filled: filled,
                at,
            });
        }
        self.try_finish(index, events)
    }

    /// The venue has the order: accept it once, and remember its order index.
    pub(super) fn acknowledge(
        &mut self,
        index: ClientIndex,
        order_index: Option<i64>,
        at: Stamp,
        events: &mut Vec<VenueEvent>,
    ) -> Result<(), ExecutionError> {
        let Some(order) = self.orders.get_mut(&index) else {
            return Ok(());
        };
        match (order.order_index, order_index) {
            (None, Some(venue)) => order.order_index = Some(venue),
            (Some(known), Some(venue)) if known != venue => {
                return Err(fatal(format!(
                    "Lighter reported order {} as order index {venue} after {known}",
                    order.internal_order_id
                )));
            }
            _ => {}
        }
        if !order.accepted {
            order.accepted = true;
            events.push(
                at.event(OrderEvent::Accepted {
                    timestamp: at.timestamp(),
                    internal_order_id: order.internal_order_id.clone(),
                    venue_order_id: order
                        .order_index
                        .map_or_else(|| index.to_string(), |venue| venue.to_string())
                        .into(),
                    transaction_hash: None,
                }),
            );
        }
        Ok(())
    }

    pub(super) fn reject_order(
        &mut self,
        index: ClientIndex,
        status: &str,
        at: Stamp,
        events: &mut Vec<VenueEvent>,
    ) -> Result<(), ExecutionError> {
        let order = self.remove(index);
        let reason = if status == "canceled-post-only" {
            RejectReason::PostOnlyWouldCross("post-only order would have crossed".to_owned())
        } else {
            // Margin, balance, or a position rule.
            RejectReason::VenueError(format!("Lighter: {status}"))
        };
        events.push(at.event(OrderEvent::Rejected {
            timestamp: at.timestamp(),
            internal_order_id: order.internal_order_id,
            reason,
            transaction_hash: None,
        }));
        Ok(())
    }

    /// End an order the venue has ended, once its trades add up to what the
    /// venue says it filled.
    pub(super) fn try_finish(
        &mut self,
        index: ClientIndex,
        events: &mut Vec<VenueEvent>,
    ) -> Result<(), ExecutionError> {
        let Some(order) = self.orders.get(&index) else {
            return Ok(());
        };
        let Some(ending) = order.ending else {
            return Ok(());
        };
        if order.filled < ending.venue_filled {
            return Ok(());
        }
        if order.filled > ending.venue_filled {
            return Err(fatal(format!(
                "Lighter says order {} filled {}, but its trades add up to {}",
                order.internal_order_id,
                self.units
                    .signed_quantity_text(i128::from(ending.venue_filled)),
                self.units.signed_quantity_text(i128::from(order.filled))
            )));
        }
        let requested = order.cancel != CancelState::None;
        let order = self.remove(index);
        match ending.kind {
            EndKind::Filled if order.filled == order.quantity => {}
            EndKind::Filled => {
                return Err(fatal(format!(
                    "Lighter says order {} filled, but only {} of {} did",
                    order.internal_order_id,
                    self.units.signed_quantity_text(i128::from(order.filled)),
                    self.units.signed_quantity_text(i128::from(order.quantity))
                )));
            }
            // Anything we did not ask for, such as an IOC's remainder or
            // self-trade prevention, left the book on the venue's own.
            EndKind::Cancelled => events.push(ending.at.event(if requested {
                OrderEvent::CancelAccepted {
                    timestamp: ending.at.timestamp(),
                    internal_order_id: order.internal_order_id,
                    transaction_hash: None,
                }
            } else {
                OrderEvent::Expired {
                    timestamp: ending.at.timestamp(),
                    internal_order_id: order.internal_order_id,
                    transaction_hash: None,
                }
            })),
        }
        Ok(())
    }

    /// Count one trade, from `account_all_trades` or the trade history.
    pub(super) fn apply_trade(
        &mut self,
        trade: &Value,
        now: Timestamp,
        events: &mut Vec<VenueEvent>,
    ) -> Result<(), ExecutionError> {
        if trade["market_id"].as_i64() != Some(self.units.market_index) {
            return Ok(());
        }
        let account = self.context.account_index;
        let bid = trade["bid_account_id"].as_i64() == Some(account);
        let ask = trade["ask_account_id"].as_i64() == Some(account);
        let side = match (bid, ask) {
            (false, false) => return Ok(()),
            (true, true) => {
                return Err(fatal(format!(
                    "Lighter matched the account with itself: {trade}"
                )));
            }
            (true, false) => Side::Buy,
            (false, true) => Side::Sell,
        };
        // Whether we were the maker; unknown when the venue leaves it out.
        let maker = trade["is_maker_ask"]
            .as_bool()
            .map(|maker_ask| maker_ask == ask);
        // A liquidation's orders are the liquidated account's, and they take.
        // One that fills our resting order liquidates someone else: it is an
        // ordinary fill, still checked below against the orders this run
        // placed. Taking in one, or any deleverage, is fatal.
        let kind = trade["type"].as_str().unwrap_or("trade");
        let ordinary = kind == "trade" || (kind == "liquidation" && maker == Some(true));
        if !ordinary {
            return Err(fatal(format!("Lighter {kind} of the account: {trade}")));
        }
        let Some(trade_id) = trade["trade_id"].as_i64() else {
            return Err(fatal(format!("Lighter trade without trade_id: {trade}")));
        };
        if self.seen_trades.contains(&trade_id) {
            return Ok(());
        }
        let (client_field, order_field) = match side {
            Side::Buy => ("bid_client_id", "bid_id"),
            Side::Sell => ("ask_client_id", "ask_id"),
        };
        let Some(index) = trade[client_field]
            .as_i64()
            .filter(|index| self.orders.contains_key(index))
        else {
            return Err(fatal(format!(
                "Lighter filled an order this strategy did not place: {trade}"
            )));
        };
        let at = Stamp::from_ms(trade["timestamp"].as_u64(), now);
        self.acknowledge(index, trade[order_field].as_i64(), at, events)?;
        let order = self
            .orders
            .get_mut(&index)
            .expect("indexed orders are open");
        if side != order.side {
            return Err(fatal(format!(
                "Lighter trade side does not match order {}: {trade}",
                order.internal_order_id
            )));
        }
        let size_text = trade["size"].as_str().unwrap_or_default();
        let lots = self
            .units
            .reported_quantity(size_text)
            .map_err(|error| fatal(format!("Lighter trade {error}: {trade}")))?;
        order.filled += lots;
        if order.filled > order.quantity {
            return Err(fatal(format!(
                "Lighter filled order {} past its size: {trade}",
                order.internal_order_id
            )));
        }
        self.seen_trades.insert(trade_id);
        self.position += match side {
            Side::Buy => i128::from(lots),
            Side::Sell => -i128::from(lots),
        };
        let price = decimal(trade, "price")?;
        let quantity = self.units.quantity_value(lots);
        let fee_rate = match maker {
            Some(true) => trade["maker_fee"].as_i64(),
            Some(false) => trade["taker_fee"].as_i64(),
            None => None,
        }
        .unwrap_or(0);
        events.push(at.event(OrderEvent::Filled {
            timestamp: at.timestamp(),
            internal_order_id: order.internal_order_id.clone(),
            fill_id: trade_id.to_string(),
            liquidity: match maker {
                Some(true) => FillLiquidity::Passive,
                Some(false) => FillLiquidity::Aggressive,
                None => FillLiquidity::Unknown,
            },
            side,
            price,
            quantity,
            fee_quote: fee_rate as f64 / FEE_RATE_SCALE * price * quantity,
            transaction_hash: None,
            left_book: false,
        }));
        if order.filled == order.quantity {
            self.remove(index);
            return Ok(());
        }
        self.try_finish(index, events)
    }
}

/// Why the sequencer applied a transaction as a no-op, by its error text.
fn applied_error_reason(error: &str) -> RejectReason {
    let text = format!("Lighter: {error}");
    let lower = error.to_ascii_lowercase();
    if lower.contains("invalid price") {
        RejectReason::InvalidPrice(text)
    } else if lower.contains("base amount") || lower.contains("order base or quote amount") {
        RejectReason::InvalidSize(text)
    } else if lower.contains("client order index") {
        RejectReason::InvalidOrder(text)
    } else {
        RejectReason::VenueError(text)
    }
}

/// Whether a cancel's error says its order already left the book.
fn is_order_gone(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("not an active") || lower.contains("order is inactive")
}

fn decimal(value: &Value, field: &str) -> Result<f64, ExecutionError> {
    value[field]
        .as_str()
        .and_then(|text| text.parse::<f64>().ok())
        .filter(|value| value.is_finite())
        .ok_or_else(|| fatal(format!("Lighter trade has no valid {field}: {value}")))
}
