use super::*;
use crate::perpl::abi::OrderDescType;
use crate::perpl::events::{PerplEvent, decode};
use algo_mm_execution::{FillLiquidity, RejectReason, Replacement};

/// What reconciling a receipt needs from the venue besides its state.
pub(in crate::perpl) struct Context<'a> {
    pub(super) params: &'a PerplMarketParams,
    pub(super) exchange: &'a str,
    pub(super) account_id: u64,
    /// Requests are forwarded: they land in the forwarder's transactions,
    /// several of ours to one at times, and are found by `orderDescId`.
    pub(super) forwarded: bool,
    /// Requests startup sent before the venue tracked any: their logs are
    /// ignored.
    pub(super) startup_desc_ids: &'a std::collections::HashSet<u64>,
}

/// What this account's own request in the receipt did.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    None,
    Placed,
    Changed,
    Cancelled,
}

/// One of this account's requests in a receipt: the logs from its request
/// log up to the next request or the batch's end.
struct Scope {
    pending: Pending,
    /// For a replace, the parent and the new order that shares its order ID.
    replacement: Option<Replacement>,
    /// A forwarded request the API reported failed, already rejected: it may
    /// only have failed on chain too.
    refused: bool,
    outcome: Outcome,
    errors: Vec<&'static str>,
    /// Other makers' fills against an IOC, until its taker fill.
    takes: Vec<(u64, u128, u128)>,
}

/// A forwarded request from this account that the venue is not waiting on.
/// Someone else trading the account stops the venue, but Perpl's forwarder
/// puts our own requests on chain when the venue no longer waits on them:
///
/// - a second time, in another transaction: the exchange refuses the copy as
///   `OrderDescIdTooLow`;
/// - after their last block, once the venue has rejected them as not sent:
///   the exchange refuses them as `ExceedsLastExecutionBlock`.
///
/// Either refusal changes nothing, so the request passes only if one of them
/// is all its logs hold, and the second only for a request the venue expired.
struct Unrecognized {
    desc_id: u64,
    /// The venue rejected this request as past its last block.
    expired: bool,
    /// The refusal that shows it changed nothing, once logged.
    refused_as: Option<&'static str>,
}

/// The name of the request error the exchange logs for a request ID at or
/// below the account's last.
const DESC_ID_TOO_LOW: &str = "OrderDescIdTooLow";
/// The name of the request error the exchange logs for a request executed
/// after its last execution block.
const EXCEEDS_LAST_BLOCK: &str = "ExceedsLastExecutionBlock";

fn not_forwarded(desc_id: u64) -> ExecutionError {
    error(format!(
        "Perpl request {desc_id} from this account was not forwarded by this venue"
    ))
}

/// Pass a request the venue is not waiting on only if the exchange refused it
/// as a replay, or as past the last block of a request the venue expired;
/// anything else is someone else trading the account.
fn settle_unrecognized(unrecognized: &mut Option<Unrecognized>) -> Result<()> {
    let Some(request) = unrecognized.take() else {
        return Ok(());
    };
    match request.refused_as {
        Some(DESC_ID_TOO_LOW) => eprintln!(
            "Perpl request {} from this account landed on chain again; the exchange refused \
             the copy ({DESC_ID_TOO_LOW}), so it changed nothing",
            request.desc_id
        ),
        Some(EXCEEDS_LAST_BLOCK) => eprintln!(
            "Perpl request {} from this account landed on chain after its last block; the \
             exchange refused it ({EXCEEDS_LAST_BLOCK}), so it changed nothing",
            request.desc_id
        ),
        _ => return Err(not_forwarded(request.desc_id)),
    }
    Ok(())
}

fn replacement_of(pending: &Pending) -> Option<Replacement> {
    match pending {
        Pending {
            id,
            action: Action::Replace { parent },
            ..
        } => Some(Replacement {
            parent: parent.clone(),
            child: id.clone(),
        }),
        _ => None,
    }
}

pub(super) fn apply(
    state: &mut State,
    cx: &Context<'_>,
    receipt: ChainReceipt,
) -> Result<Vec<OrderEvent>> {
    // A transaction this venue sent itself; forwarded requests are found by
    // their request log instead.
    let mut sent = if cx.forwarded {
        None
    } else {
        state.pending.remove(&receipt.transaction_hash)
    };
    let timestamp = receipt.timestamp;
    let tx = Some(receipt.transaction_hash.clone());
    let mut events = Vec::new();
    if !receipt.success {
        let reverted = || RejectReason::Reverted("Perpl transaction reverted".to_owned());
        match sent
            .as_ref()
            .map(|pending| (pending, replacement_of(pending)))
        {
            Some((_, Some(replacement))) if !state.orders[&replacement.parent].live => {
                events.push(replacement.parent_gone(timestamp, tx));
            }
            Some((_, Some(replacement))) => {
                events.extend(replacement.rejected(timestamp, reverted(), tx))
            }
            Some((pending, None)) => events.push(rejected(pending, timestamp, tx, reverted())),
            None => {}
        }
        return Ok(events);
    }

    let mut decoded = Vec::new();
    let mut last_index = None;
    for log in &receipt.logs {
        let index = crate::evm::hex::parse_hex_u64(&log.log_index)?;
        if last_index.is_some_and(|prev| index <= prev) {
            return Err(error("Perpl logs duplicate or out of order"));
        }
        last_index = Some(index);
        if let Some(event) = decode(log, cx.exchange)? {
            decoded.push((index, event));
        }
    }

    let mut scopes: Vec<Scope> = Vec::new();
    // The scope of the request whose logs these are, if it is ours.
    let mut current: Option<usize> = None;
    // Orders a removal named. They still take fills logged later in the
    // transaction, and leave the book at its end.
    let mut removed: Vec<InternalOrderId> = Vec::new();
    // A request from this account the venue is not waiting on, until the
    // next request or the batch's end shows what it did.
    let mut unrecognized: Option<Unrecognized> = None;
    for (index, event) in decoded {
        if let Some(request) = &mut unrecognized {
            match &event {
                PerplEvent::Request { .. }
                | PerplEvent::UnreadableRequest { .. }
                | PerplEvent::BatchCompleted => {}
                PerplEvent::RequestError {
                    name: name @ DESC_ID_TOO_LOW,
                } if request.refused_as.is_none() => request.refused_as = Some(name),
                PerplEvent::RequestError {
                    name: name @ EXCEEDS_LAST_BLOCK,
                } if request.expired && request.refused_as.is_none() => {
                    request.refused_as = Some(name)
                }
                // Anything it did, or any other reason it failed.
                _ => return Err(not_forwarded(request.desc_id)),
            }
        }
        if matches!(
            event,
            PerplEvent::Request { .. }
                | PerplEvent::UnreadableRequest { .. }
                | PerplEvent::BatchCompleted
        ) {
            settle_unrecognized(&mut unrecognized)?;
        }
        match event {
            PerplEvent::Request {
                perp_id,
                account_id,
                desc_id,
                order_id,
                order_type,
                price,
                lot,
            } => {
                current = None;
                if account_id != cx.account_id {
                    continue;
                }
                let mut refused = false;
                let pending = if cx.forwarded {
                    if cx.startup_desc_ids.contains(&desc_id) {
                        continue;
                    }
                    match state.pending.remove(&forwarded_key(desc_id)) {
                        Some(pending) => pending,
                        None => match state.refused.remove(&desc_id) {
                            Some(pending) => {
                                refused = true;
                                pending
                            }
                            None => {
                                unrecognized = Some(Unrecognized {
                                    desc_id,
                                    expired: state.expired.contains(&desc_id),
                                    refused_as: None,
                                });
                                continue;
                            }
                        },
                    }
                } else {
                    match sent.take() {
                        Some(pending) if pending.desc_id == desc_id => pending,
                        None if scopes.is_empty() => {
                            return Err(error(
                                "Perpl request from this account in a transaction this venue did \
                                 not send",
                            ));
                        }
                        _ => {
                            return Err(error("Perpl request log differs from the request sent"));
                        }
                    }
                };
                if perp_id != cx.params.perp_id {
                    return Err(error("Perpl request log differs from the request sent"));
                }
                check_request(state, &pending, order_id, order_type, price, lot)?;
                if !refused && let Action::Submit = pending.action {
                    let order = state.orders.get_mut(&pending.id).unwrap();
                    if order.ioc {
                        order.live = true;
                        events.push(OrderEvent::Accepted {
                            timestamp,
                            internal_order_id: pending.id.clone(),
                            venue_order_id: VenueOrderId::from(receipt.transaction_hash.clone()),
                            transaction_hash: tx.clone(),
                        });
                    }
                }
                scopes.push(Scope {
                    replacement: replacement_of(&pending),
                    refused,
                    pending,
                    outcome: Outcome::None,
                    errors: Vec::new(),
                    takes: Vec::new(),
                });
                current = Some(scopes.len() - 1);
            }
            PerplEvent::UnreadableRequest { account_id } => {
                current = None;
                if account_id == Some(cx.account_id) {
                    return Err(error(
                        "Perpl request from this account with values this venue never sends",
                    ));
                }
            }
            PerplEvent::BatchCompleted => current = None,
            PerplEvent::Placed { order_id, lot } if current.is_some() => {
                let scope = &mut scopes[current.unwrap()];
                took_effect_though_refused(scope)?;
                let order = &state.orders[&scope.pending.id];
                if !matches!(scope.pending.action, Action::Submit)
                    || order.ioc
                    || scope.outcome != Outcome::None
                    || lot != order.raw_lot
                {
                    return Err(error("Perpl placement differs from the request"));
                }
                if owner(state, order_id)?.is_some() {
                    return Err(error(
                        "Perpl placed an order under a number this venue holds",
                    ));
                }
                let order = state.orders.get_mut(&scope.pending.id).unwrap();
                order.order_id = Some(order_id);
                order.live = true;
                scope.outcome = Outcome::Placed;
                events.push(OrderEvent::Accepted {
                    timestamp,
                    internal_order_id: scope.pending.id.clone(),
                    venue_order_id: VenueOrderId::from(order_id.to_string()),
                    transaction_hash: tx.clone(),
                });
            }
            PerplEvent::Changed {
                order_id,
                price,
                lot,
            } if current.is_some() => {
                let scope = &mut scopes[current.unwrap()];
                took_effect_though_refused(scope)?;
                let replacement = scope
                    .replacement
                    .as_ref()
                    .filter(|_| scope.outcome == Outcome::None)
                    .ok_or_else(|| error("unexpected Perpl order change"))?;
                // The order number can only have moved to another of this
                // account's orders if the parent left the book first, and then
                // the change moved that order instead.
                if owner(state, order_id)? != Some(replacement.parent.clone()) {
                    return Err(error(
                        "Perpl change landed on an order other than the one replaced",
                    ));
                }
                let child = &state.orders[&replacement.child];
                if price != child.raw_price || lot != child.raw_lot {
                    return Err(error("Perpl change differs from the request"));
                }
                state.orders.get_mut(&replacement.parent).unwrap().live = false;
                state.orders.get_mut(&replacement.child).unwrap().live = true;
                let accepted = replacement.accepted(
                    timestamp,
                    VenueOrderId::from(order_id.to_string()),
                    tx.clone(),
                );
                scope.outcome = Outcome::Changed;
                events.extend(accepted);
            }
            PerplEvent::Cancelled if current.is_some() => {
                let scope = &mut scopes[current.unwrap()];
                took_effect_though_refused(scope)?;
                if !matches!(scope.pending.action, Action::Cancel) || scope.outcome != Outcome::None
                {
                    return Err(error("unexpected Perpl cancel"));
                }
                let order_id = state.orders[&scope.pending.id]
                    .order_id
                    .ok_or_else(|| error("Perpl cancel of an order with no number"))?;
                let gone = owner(state, order_id)?
                    .ok_or_else(|| error("Perpl cancelled an order this venue does not hold"))?;
                state.orders.get_mut(&gone).unwrap().live = false;
                scope.outcome = Outcome::Cancelled;
                if gone == scope.pending.id {
                    events.push(OrderEvent::CancelAccepted {
                        timestamp,
                        internal_order_id: gone,
                        transaction_hash: tx.clone(),
                    });
                } else {
                    // The order cancelled had left the book and its number
                    // gone to a later one, which the cancel took instead.
                    events.push(OrderEvent::Expired {
                        timestamp,
                        internal_order_id: gone,
                        transaction_hash: tx.clone(),
                    });
                }
            }
            PerplEvent::MakerFilled {
                perp_id,
                account_id,
                order_id,
                price,
                lot,
                fee,
            } => {
                if perp_id == cx.params.perp_id && account_id == cx.account_id {
                    let id = owner(state, order_id)?
                        .ok_or_else(|| error("Perpl fill of an order this venue does not hold"))?;
                    events.push(maker_fill(
                        state,
                        cx,
                        &id,
                        Trade { price, lot, fee },
                        At {
                            timestamp,
                            hash: &receipt.transaction_hash,
                            index,
                        },
                    )?);
                }
                if let Some(current) = current {
                    scopes[current].takes.push((index, price, lot));
                }
            }
            PerplEvent::TakerFilled { lot, fee } if current.is_some() => {
                let scope = &mut scopes[current.unwrap()];
                took_effect_though_refused(scope)?;
                let pending = &scope.pending;
                let takes = &mut scope.takes;
                let order = &state.orders[&pending.id];
                if !order.ioc
                    || takes.is_empty()
                    || takes.iter().map(|(_, _, lot)| lot).sum::<u128>() != lot
                {
                    return Err(error("unexpected Perpl taker fill"));
                }
                // The taker fill's fee covers every maker it matched; split it
                // by size.
                let mut fee_left = fee;
                let count = takes.len();
                for (position, (index, price, part)) in takes.drain(..).enumerate() {
                    let fee_part = if position + 1 == count {
                        fee_left
                    } else {
                        fee * part / lot
                    };
                    fee_left -= fee_part;
                    events.push(taker_fill(
                        state,
                        cx,
                        &pending.id,
                        Trade {
                            price,
                            lot: part,
                            fee: fee_part,
                        },
                        At {
                            timestamp,
                            hash: &receipt.transaction_hash,
                            index,
                        },
                    )?);
                }
            }
            PerplEvent::Removed {
                perp_id,
                account_id,
                order_id,
            } => {
                if perp_id == cx.params.perp_id
                    && account_id == cx.account_id
                    && let Some(id) = owner(state, order_id)?
                    && !removed.contains(&id)
                {
                    removed.push(id);
                }
            }
            PerplEvent::RequestError { name } if current.is_some() => {
                scopes[current.unwrap()].errors.push(name);
            }
            // Another account's request, or a log this venue does not track.
            _ => {}
        }
    }
    settle_unrecognized(&mut unrecognized)?;
    for id in removed {
        let order = state.orders.get_mut(&id).unwrap();
        if order.live {
            order.live = false;
            events.push(OrderEvent::Expired {
                timestamp,
                internal_order_id: id,
                transaction_hash: tx.clone(),
            });
        }
    }

    if sent.is_some() {
        return Err(error(
            "successful Perpl transaction has no request from this account",
        ));
    }
    for scope in scopes {
        finish(state, scope, timestamp, &tx, &mut events);
    }
    Ok(events)
}

/// A request the API reported failed must only have failed on chain too:
/// its rejection has gone out, so one that took effect leaves the strategy
/// wrong about the book.
fn took_effect_though_refused(scope: &Scope) -> Result<()> {
    if scope.refused {
        return Err(error(format!(
            "Perpl request {} took effect on chain after the API reported it failed",
            scope.pending.desc_id
        )));
    }
    Ok(())
}

/// The key a forwarded request is pending under: its request ID.
pub(in crate::perpl) fn forwarded_key(desc_id: u64) -> String {
    format!("rq:{desc_id}")
}

/// What a request that ran did to the order it named, once its logs have
/// all been read.
fn finish(
    state: &mut State,
    scope: Scope,
    timestamp: u64,
    tx: &Option<String>,
    events: &mut Vec<OrderEvent>,
) {
    let Scope {
        pending,
        replacement,
        outcome,
        errors,
        refused,
        ..
    } = scope;
    // Its rejection went out when the API reported it failed, and it changed
    // nothing on chain either.
    if refused {
        return;
    }
    let tx = tx.clone();
    let reason = request_failure(&errors);
    match &pending.action {
        Action::Submit => {
            let order = state.orders.get_mut(&pending.id).unwrap();
            if order.ioc {
                order.live = false;
                if order.raw_lot > 0 {
                    events.push(OrderEvent::Expired {
                        timestamp,
                        internal_order_id: pending.id,
                        transaction_hash: tx,
                    });
                }
            } else if outcome != Outcome::Placed {
                events.push(rejected(&pending, timestamp, tx, reason.clone()));
            }
        }
        Action::Cancel if outcome != Outcome::Cancelled => {
            if state.orders[&pending.id].live {
                events.push(rejected(&pending, timestamp, tx, reason.clone()));
            } else {
                // A fill or removal took the order off the book first.
                events.push(OrderEvent::CancelAccepted {
                    timestamp,
                    internal_order_id: pending.id,
                    transaction_hash: tx,
                });
            }
        }
        Action::Replace { .. } if outcome != Outcome::Changed => {
            let replacement = replacement.unwrap();
            if state.orders[&replacement.parent].live {
                events.extend(replacement.rejected(timestamp, reason, tx));
            } else {
                // A fill already made the parent terminal before this change.
                events.push(replacement.parent_gone(timestamp, tx));
            }
        }
        Action::Cancel | Action::Replace { .. } => {}
    }
}

/// The request log of this account's own transaction must say what was sent.
fn check_request(
    state: &State,
    pending: &Pending,
    order_id: u64,
    order_type: u8,
    price: u128,
    lot: u128,
) -> Result<()> {
    let order = &state.orders[&pending.id];
    let matches = match &pending.action {
        Action::Submit => {
            order_type == OrderDescType::open(order.side) as u8
                && order_id == 0
                && price == order.raw_price
                && lot == order.raw_lot
        }
        Action::Cancel => {
            order_type == OrderDescType::Cancel as u8 && Some(order_id) == order.order_id
        }
        Action::Replace { .. } => {
            order_type == OrderDescType::Change as u8
                && Some(order_id) == order.order_id
                && price == order.raw_price
                && lot == order.raw_lot
        }
    };
    if !matches {
        return Err(error("Perpl request log differs from the request sent"));
    }
    Ok(())
}

/// The order of this account that rests under exchange order ID `order_id`.
/// Only one can: a change leaves its parent or its replacement live, never
/// both.
fn owner(state: &State, order_id: u64) -> Result<Option<InternalOrderId>> {
    let mut owners = state
        .orders
        .iter()
        .filter(|(_, order)| order.live && !order.ioc && order.order_id == Some(order_id))
        .map(|(id, _)| id);
    let owner = owners.next().cloned();
    if owners.next().is_some() {
        return Err(error("two tracked Perpl orders share a live order ID"));
    }
    Ok(owner)
}

/// One trade, in raw units: `fee` is in collateral.
struct Trade {
    price: u128,
    lot: u128,
    fee: u128,
}

/// Where a fill was logged.
struct At<'a> {
    timestamp: u64,
    hash: &'a str,
    index: u64,
}

/// Another user's order traded against this account's resting order `id`.
fn maker_fill(
    state: &mut State,
    cx: &Context<'_>,
    id: &InternalOrderId,
    trade: Trade,
    at: At<'_>,
) -> Result<OrderEvent> {
    let order = state.orders.get_mut(id).unwrap();
    if trade.price != order.raw_price {
        return Err(error("Perpl fill differs from tracked order"));
    }
    fill(order, cx, id, trade, FillLiquidity::Passive, at)
}

/// This account's IOC `id` took a maker's order.
fn taker_fill(
    state: &mut State,
    cx: &Context<'_>,
    id: &InternalOrderId,
    trade: Trade,
    at: At<'_>,
) -> Result<OrderEvent> {
    let order = state.orders.get_mut(id).unwrap();
    let within_limit = match order.side {
        Side::Buy => trade.price <= order.raw_price,
        Side::Sell => trade.price >= order.raw_price,
    };
    if !within_limit {
        return Err(error("Perpl IOC fill is outside its limit"));
    }
    fill(order, cx, id, trade, FillLiquidity::Aggressive, at)
}

fn fill(
    order: &mut Order,
    cx: &Context<'_>,
    id: &InternalOrderId,
    trade: Trade,
    liquidity: FillLiquidity,
    at: At<'_>,
) -> Result<OrderEvent> {
    let left = order
        .raw_lot
        .checked_sub(trade.lot)
        .filter(|_| trade.lot > 0)
        .ok_or_else(|| error("Perpl fill exceeds remaining quantity"))?;
    // The last fill takes exactly what is left, so the order ends at zero.
    let quantity = if left == 0 {
        order.remaining
    } else {
        cx.params.lot(trade.lot)
    };
    if quantity <= 0.0 || quantity > order.remaining {
        return Err(error("Perpl fill exceeds remaining quantity"));
    }
    order.remaining -= quantity;
    order.raw_lot = left;
    if left == 0 {
        order.live = false;
    }
    Ok(OrderEvent::Filled {
        timestamp: at.timestamp,
        internal_order_id: id.clone(),
        fill_id: format!("{}:{}", at.hash, at.index),
        liquidity,
        side: order.side,
        price: cx.params.price(trade.price),
        quantity,
        fee_quote: cx.params.collateral(trade.fee),
        transaction_hash: Some(at.hash.to_owned()),
        left_book: false,
    })
}

/// Why a request that ran changed none of our orders, from the request
/// errors the exchange logged: a book that moved under it when every error
/// says so, else an error the exchange reported.
fn request_failure(errors: &[&str]) -> RejectReason {
    if errors.is_empty() {
        return RejectReason::VenueError("Perpl request made no matching order change".to_owned());
    }
    let message = format!("Perpl request failed: {}", errors.join(", "));
    let all = |names: &[&str]| errors.iter().all(|error| names.contains(error));
    if all(&["CrossesBook"]) {
        RejectReason::PostOnlyWouldCross(message)
    } else if all(&[
        "OrderDoesNotExist",
        "UnableToCancelOrder",
        "WrongAccountForOrder",
    ]) {
        RejectReason::OrderNotLive(message)
    } else {
        RejectReason::VenueError(message)
    }
}

pub(super) fn rejected(
    pending: &Pending,
    timestamp: u64,
    transaction_hash: Option<String>,
    reason: RejectReason,
) -> OrderEvent {
    let internal_order_id = pending.id.clone();
    match pending.action {
        Action::Submit | Action::Replace { .. } => OrderEvent::Rejected {
            timestamp,
            internal_order_id,
            reason,
            transaction_hash,
        },
        Action::Cancel => OrderEvent::CancelRejected {
            timestamp,
            internal_order_id,
            reason,
            transaction_hash,
        },
    }
}
