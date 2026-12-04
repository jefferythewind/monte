//! Reading the replies to the posts the order state sent: each placement's
//! and cancel's status, or one error for the whole post.

use super::{
    Batch, CancelState, Cloid, EndKind, Ending, HyperliquidOrders, IOC_MISSED, ORDER_GONE, fatal,
    is_rate_limited, text,
};
use crate::worker::{Stamp, VenueEvent};
use algo_mm_core::Timestamp;
use algo_mm_execution::{ExecutionError, OrderEvent, RejectReason};
use serde_json::Value;

impl HyperliquidOrders {
    pub(super) fn on_post(
        &mut self,
        data: &Value,
        now: Timestamp,
        events: &mut Vec<VenueEvent>,
    ) -> Result<(), ExecutionError> {
        let Some(batch) = data["id"]
            .as_u64()
            .and_then(|id| self.in_flight.remove(&id))
        else {
            // A reply to a post this state no longer tracks, such as one
            // sent before a lost connection.
            return Ok(());
        };
        let response = &data["response"];
        let outcome = match response["type"].as_str() {
            Some("action") if response["payload"]["status"] == "ok" => {
                Ok(&response["payload"]["response"]["data"]["statuses"])
            }
            Some("action") => Err(text(&response["payload"]["response"])),
            Some("error") => Err(text(&response["payload"])),
            _ => {
                return Err(fatal(format!(
                    "Hyperliquid post reply not understood: {data}"
                )));
            }
        };
        let requests = batch.len();
        let statuses = match outcome {
            Ok(statuses) => {
                let statuses = statuses.as_array().ok_or_else(|| {
                    fatal(format!("Hyperliquid post reply without statuses: {data}"))
                })?;
                // An error found before the batch ran comes once for all.
                if statuses.len() == 1 && requests > 1 {
                    vec![statuses[0].clone(); requests]
                } else if statuses.len() == requests {
                    statuses.clone()
                } else {
                    return Err(fatal(format!(
                        "Hyperliquid replied with {} statuses for {} requests: {data}",
                        statuses.len(),
                        requests
                    )));
                }
            }
            Err(reason) => {
                vec![serde_json::json!({ "error": reason }); requests]
            }
        };
        let timestamp = now;
        match &batch {
            Batch::Place(cloids) => {
                for (cloid, status) in cloids.iter().zip(&statuses) {
                    self.on_place_status(*cloid, status, timestamp, events)?;
                }
            }
            Batch::Cancel(cloids) => {
                for (cloid, status) in cloids.iter().zip(&statuses) {
                    self.on_cancel_status(*cloid, status, timestamp, events);
                }
            }
            Batch::Modify(pairs) => {
                for ((parent, child), status) in pairs.iter().zip(&statuses) {
                    self.on_modify_status(*parent, *child, status, timestamp, events)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn on_place_status(
        &mut self,
        cloid: Cloid,
        status: &Value,
        now: Timestamp,
        events: &mut Vec<VenueEvent>,
    ) -> Result<(), ExecutionError> {
        if let Some(error) = status.get("error") {
            let reason = text(error);
            // An IOC that found nothing to match filled nothing, and expires.
            if reason.starts_with(IOC_MISSED)
                && let Some(order) = self.orders.get_mut(&cloid)
                && order.tif == "Ioc"
            {
                order.ending.get_or_insert(Ending {
                    kind: EndKind::Cancelled,
                    venue_filled: 0,
                    at: Stamp::Local(now),
                });
                return self.try_finish(cloid, events);
            }
            return self.reject(cloid, &reason, Stamp::Local(now), events);
        }
        let (oid, filled) = match (status.get("resting"), status.get("filled")) {
            (Some(resting), _) => (resting["oid"].as_u64(), None),
            (None, Some(filled)) => (filled["oid"].as_u64(), Some(filled)),
            (None, None) => (None, None),
        };
        let Some(oid) = oid else {
            return Err(fatal(format!(
                "Hyperliquid placement status not understood: {status}"
            )));
        };
        self.acknowledge(cloid, oid, Stamp::Local(now), now, events)?;
        // An order filled on arrival ends once its fills arrive; an IOC that
        // filled only in part ends there too, its remainder dropped.
        if let (Some(filled), Some(order)) = (filled, self.orders.get_mut(&cloid)) {
            let total = filled["totalSz"]
                .as_str()
                .ok_or_else(|| fatal(format!("Hyperliquid fill status without totalSz: {status}")))
                .and_then(|text| self.units.reported_quantity(text).map_err(fatal))?;
            let kind = if total >= order.quantity {
                EndKind::Filled
            } else if order.tif == "Ioc" {
                EndKind::Cancelled
            } else {
                return Ok(());
            };
            order.ending.get_or_insert(Ending {
                kind,
                venue_filled: total,
                at: Stamp::Local(now),
            });
            self.try_finish(cloid, events)?;
        }
        Ok(())
    }

    fn on_cancel_status(
        &mut self,
        cloid: Cloid,
        status: &Value,
        now: Timestamp,
        events: &mut Vec<VenueEvent>,
    ) {
        let Some(order) = self.orders.get_mut(&cloid) else {
            return;
        };
        let Some(error) = status.get("error") else {
            // "success": the order's update ends it.
            order.cancel_early = false;
            return;
        };
        let reason = text(error);
        if reason.contains(ORDER_GONE) {
            if order.cancel_early && order.ending.is_none() {
                // Sent before the placement was acknowledged, the cancel may
                // have reached the venue ahead of it: send it once more, now
                // if the order is acknowledged, else when it is. A cancel
                // that raced a fill is refused again, and the fill ends it.
                order.cancel_early = false;
                if order.placing {
                    order.cancel = CancelState::Deferred;
                } else {
                    order.cancel = CancelState::Queued;
                    self.queued_cancels.push(cloid);
                }
            }
            // Otherwise the cancel raced a fill or another cancel; that ends
            // the order.
            return;
        }
        order.cancel_early = false;
        order.cancel = CancelState::None;
        events.push(VenueEvent::local(OrderEvent::CancelRejected {
            timestamp: now,
            internal_order_id: order.internal_order_id.clone(),
            reason: if is_rate_limited(&reason) {
                RejectReason::RateLimited(format!("Hyperliquid: {reason}"))
            } else {
                RejectReason::VenueError(format!("Hyperliquid: {reason}"))
            },
            transaction_hash: None,
        }));
    }
}
