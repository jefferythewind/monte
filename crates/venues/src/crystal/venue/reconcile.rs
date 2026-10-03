use super::*;
use crate::crystal::events::decode;
use algo_mm_execution::CANCEL_BATCH_ROLLBACK_REASON;
use std::collections::HashSet;

pub(super) fn apply(
    state: &mut State,
    params: &CrystalMarketParams,
    router: &str,
    owner: &str,
    receipt: CrystalReceipt,
) -> Result<Vec<OrderEvent>> {
    let pending = state
        .pending
        .remove(&receipt.transaction_hash)
        .unwrap_or_default();
    let timestamp = receipt.timestamp;
    let tx = Some(receipt.transaction_hash.clone());
    let mut events = Vec::new();
    if !receipt.success {
        let batched = pending.len() > 1;
        for (id, action) in pending {
            if matches!(action, Action::Modify { .. }) && !state.orders[&id].live {
                continue;
            }
            let reason = if batched && matches!(action, Action::Cancel) {
                CANCEL_BATCH_ROLLBACK_REASON
            } else {
                "Crystal transaction reverted"
            };
            events.push(rejected(id, action, timestamp, tx.clone(), reason));
        }
        return Ok(events);
    }
    let mut decoded = Vec::new();
    let mut last_index = None;
    for log in receipt.logs {
        let index = u64::from_str_radix(log.log_index.trim_start_matches("0x"), 16)
            .map_err(|_| error("invalid log index"))?;
        if last_index.is_some_and(|prev| index <= prev) {
            return Err(error("Crystal logs duplicate or out of order"));
        }
        last_index = Some(index);
        for event in decode(&log, router, &params.market_address, owner)? {
            decoded.push((index, event));
        }
    }
    for (id, action) in &pending {
        if matches!(action, Action::Submit) {
            let order = state.orders.get_mut(id).unwrap();
            if order.ioc {
                order.live = true;
                events.push(OrderEvent::Accepted {
                    timestamp,
                    client_order_id: id.clone(),
                    venue_order_id: VenueOrderId::from(receipt.transaction_hash.clone()),
                    transaction_hash: tx.clone(),
                });
            }
        }
    }
    let mut matched = HashSet::new();
    let mut replacement_cancelled_old = HashSet::new();
    for (index, event) in decoded {
        match event {
            CrystalEvent::Order {
                kind,
                side,
                price,
                id: pointer,
                size,
            } => {
                let cloid = (pointer >> 41) as u16;
                let Some((id, order)) = state.orders.iter_mut().find(|(id, o)| {
                    o.cloid == cloid
                        && cloid != 0
                        && (o.live || pending.iter().any(|(p, _)| p == *id))
                }) else {
                    continue;
                };
                if order.side != side {
                    return Err(error("Crystal order side mismatch"));
                }
                let action = pending.iter().find(|(p, _)| p == id).map(|(_, a)| a);
                match action {
                    Some(Action::Submit) if kind == 2 || kind == 3 => {
                        if matched.contains(id)
                            || price != order.raw_price
                            || size != order.raw_size
                        {
                            return Err(error("Crystal placement differs from request"));
                        }
                        matched.insert(id.clone());
                        order.live = true;
                        events.push(OrderEvent::Accepted {
                            timestamp,
                            client_order_id: id.clone(),
                            venue_order_id: VenueOrderId::from(cloid.to_string()),
                            transaction_hash: tx.clone(),
                        });
                    }
                    Some(Action::Cancel) if kind <= 1 => {
                        if matched.contains(id)
                            || price != order.raw_price
                            || size != order.raw_size
                        {
                            return Err(error("Crystal cancel differs from tracked order"));
                        }
                        matched.insert(id.clone());
                        order.live = false;
                        events.push(OrderEvent::CancelAccepted {
                            timestamp,
                            client_order_id: id.clone(),
                            transaction_hash: tx.clone(),
                        });
                    }
                    Some(Action::Modify {
                        price: next_price,
                        size: next_size,
                        quantity,
                    }) => {
                        if kind <= 1 {
                            if replacement_cancelled_old.contains(id)
                                || price != order.raw_price
                                || size != order.raw_size
                            {
                                return Err(error(
                                    "Crystal replacement cancellation differs from tracked order",
                                ));
                            }
                            replacement_cancelled_old.insert(id.clone());
                            continue;
                        }
                        let valid = if kind <= 3 {
                            price == *next_price && size == *next_size
                        } else {
                            price == order.raw_price
                                && price == *next_price
                                && order.raw_size.checked_sub(size) == Some(*next_size)
                        };
                        if matched.contains(id) || !valid {
                            return Err(error("Crystal replacement differs from request"));
                        }
                        matched.insert(id.clone());
                        order.raw_price = *next_price;
                        order.raw_size = *next_size;
                        order.remaining = *quantity;
                        events.push(OrderEvent::ModifyAccepted {
                            timestamp,
                            client_order_id: id.clone(),
                            price: params.price(*next_price),
                            quantity: *quantity,
                            transaction_hash: tx.clone(),
                        });
                    }
                    None if kind <= 1 && order.live => {
                        order.live = false;
                        events.push(OrderEvent::Expired {
                            timestamp,
                            client_order_id: id.clone(),
                            transaction_hash: tx.clone(),
                        });
                    }
                    _ => return Err(error("unexpected Crystal order mutation")),
                }
            }
            CrystalEvent::Fill {
                side,
                price,
                id: pointer,
                remaining,
                received,
                paid,
            } => {
                let cloid = (pointer >> 41) as u16;
                let Some((id, order)) = state
                    .orders
                    .iter_mut()
                    .find(|(_, o)| o.cloid == cloid && cloid != 0 && o.live)
                else {
                    continue;
                };
                if !order.live
                    || order.side != side
                    || order.raw_price != price
                    || paid == 0
                    || received == 0
                    || order.raw_size.checked_sub(paid) != Some(remaining)
                {
                    return Err(error("Crystal fill differs from tracked order"));
                }
                let fill_price = params.price(price);
                let quantity = if remaining == 0 {
                    order.remaining
                } else if side == Side::Buy {
                    params.quote(paid) / fill_price
                } else {
                    params.base(paid)
                };
                let fee_quote = if side == Side::Buy {
                    params.quote(paid) - params.base(received) * fill_price
                } else {
                    params.base(paid) * fill_price - params.quote(received)
                };
                if quantity <= 0.0 || quantity > order.remaining {
                    return Err(error("Crystal fill exceeds remaining quantity"));
                }
                order.remaining -= quantity;
                order.raw_size = remaining;
                order.live = remaining != 0;
                events.push(OrderEvent::Filled {
                    timestamp,
                    client_order_id: id.clone(),
                    fill_id: format!("{}:{index}", receipt.transaction_hash),
                    liquidity: FillLiquidity::Passive,
                    side,
                    price: fill_price,
                    quantity,
                    fee_quote,
                });
            }
            CrystalEvent::Trade {
                side,
                amount_in,
                amount_out,
            } => {
                let Some((id, _)) = pending.iter().find(|(id, action)| {
                    matches!(action, Action::Submit)
                        && state.orders[id].ioc
                        && state.orders[id].side == side
                }) else {
                    continue;
                };
                let order = state.orders.get_mut(id).unwrap();
                if amount_in == 0 || amount_out == 0 {
                    return Err(error("unexpected Crystal taker trade"));
                }
                let (base, quote) = if side == Side::Buy {
                    (amount_out, amount_in)
                } else {
                    (amount_in, amount_out)
                };
                let quantity = params.base(base);
                if quantity > order.remaining {
                    return Err(error("Crystal IOC overfill"));
                }
                order.remaining -= quantity;
                events.push(OrderEvent::Filled {
                    timestamp,
                    client_order_id: id.clone(),
                    fill_id: format!("{}:{index}", receipt.transaction_hash),
                    liquidity: FillLiquidity::Aggressive,
                    side,
                    price: params.quote(quote) / quantity,
                    quantity,
                    fee_quote: 0.0,
                });
            }
        }
    }
    for (id, action) in pending {
        let order = state.orders.get_mut(&id).unwrap();
        if order.ioc {
            order.live = false;
            if order.remaining > 0.0 {
                events.push(OrderEvent::Expired {
                    timestamp,
                    client_order_id: id,
                    transaction_hash: tx.clone(),
                });
            }
        } else if !matched.contains(&id) {
            if matches!(action, Action::Submit) {
                return Err(error(
                    "successful Crystal submit has no matching placement event",
                ));
            }
            if matches!(action, Action::Cancel) && !order.live {
                events.push(OrderEvent::CancelAccepted {
                    timestamp,
                    client_order_id: id,
                    transaction_hash: tx.clone(),
                });
            } else if matches!(action, Action::Modify { .. })
                && replacement_cancelled_old.contains(&id)
            {
                // Crystal can cancel successfully but fail to rest a replacement
                // (for example when the new price crosses). The old order is gone.
                order.live = false;
                order.remaining = 0.0;
                order.raw_size = 0;
                events.push(OrderEvent::Expired {
                    timestamp,
                    client_order_id: id,
                    transaction_hash: tx.clone(),
                });
            } else if matches!(action, Action::Modify { .. }) && !order.live {
                // A fill already made the order terminal before this replace.
            } else {
                events.push(rejected(
                    id,
                    action,
                    timestamp,
                    tx.clone(),
                    "Crystal call made no matching order change",
                ));
            }
        }
    }
    Ok(events)
}

fn rejected(
    id: ClientOrderId,
    action: Action,
    timestamp: u64,
    transaction_hash: Option<String>,
    reason: &str,
) -> OrderEvent {
    let reason = reason.to_owned();
    match action {
        Action::Submit => OrderEvent::Rejected {
            timestamp,
            client_order_id: id,
            reason,
            transaction_hash,
        },
        Action::Cancel => OrderEvent::CancelRejected {
            timestamp,
            client_order_id: id,
            reason,
            transaction_hash,
        },
        Action::Modify { .. } => OrderEvent::ModifyRejected {
            timestamp,
            client_order_id: id,
            reason,
            transaction_hash,
        },
    }
}
