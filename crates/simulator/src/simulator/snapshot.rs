//! A recorder's periodic snapshot of a book the simulator already holds.
//!
//! An order-by-order recorder publishes its book every minute, in order with
//! its deltas, so the snapshot normally matches the real orders the simulator
//! built from those deltas, and then nothing changes. If it differs, an update
//! was missed or misread: the real orders are rebuilt from the snapshot, which
//! lists each level in queue order, and each simulated order goes back behind
//! the real order it was behind. If that order is gone from the level, it goes
//! behind the nearest order that was ahead of it, as when a real order ahead of
//! it cancels; if none of those remain, to the front.

use super::*;

impl OrderBookExchangeSimulator {
    pub fn on_recorder_book_snapshot(&mut self, snapshot: &BookSnapshot) {
        if snapshot.instrument != self.instrument {
            return;
        }
        self.advance_to(snapshot.timestamp);
        if self.real_orders_match(snapshot) {
            return;
        }
        let attachments = self.attachment_candidates();
        self.rebuild_real_orders(snapshot);
        self.reattach(attachments);
    }

    /// Whether the real orders, other than those kept only for the simulation,
    /// are the snapshot's: the same IDs at the same levels with the same
    /// remaining size once our own aggression is taken out.
    fn real_orders_match(&self, snapshot: &BookSnapshot) -> bool {
        let mut expected = BTreeMap::new();
        for (side, levels) in [(Side::Buy, &snapshot.bids), (Side::Sell, &snapshot.asks)] {
            for level in levels {
                let key = LevelKey::new(side, level.price);
                for order in &level.orders {
                    let Some(order_id) = &order.order_id else {
                        continue;
                    };
                    let remaining = self.snapshot_remaining_size(order_id, order.quantity);
                    if remaining > QTY_EPSILON {
                        expected.insert(order_id, (key, remaining));
                    }
                }
            }
        }
        let mut actual = self
            .real_orders
            .iter()
            .filter(|(order_id, _)| !self.simulated_only_real_orders.contains(*order_id));
        actual.clone().count() == expected.len()
            && actual.all(|(order_id, state)| {
                expected.get(order_id).is_some_and(|(key, remaining)| {
                    *key == state.key && (remaining - state.remaining_size).abs() <= QTY_EPSILON
                })
            })
    }

    /// For each simulated order, the real order it is behind and then those
    /// ahead of that one, nearest first.
    fn attachment_candidates(&self) -> Vec<(ClientOrderId, Vec<OrderId>)> {
        self.live_orders
            .iter()
            .map(|(local_order_id, order)| {
                let key = LevelKey::new(order.side, order.price);
                let candidates = match &order.attached_behind_order_id {
                    None => Vec::new(),
                    Some(anchor) => match self.real_queues.get(&key).and_then(|queue| {
                        let index = queue.iter().position(|order_id| order_id == anchor)?;
                        Some(queue.iter().take(index + 1).rev().cloned().collect())
                    }) {
                        Some(candidates) => candidates,
                        None => vec![anchor.clone()],
                    },
                };
                (local_order_id.clone(), candidates)
            })
            .collect()
    }

    fn reattach(&mut self, attachments: Vec<(ClientOrderId, Vec<OrderId>)>) {
        for (local_order_id, candidates) in attachments {
            let Some(order) = self.live_orders.get(&local_order_id) else {
                continue;
            };
            let queue = self
                .real_queues
                .get(&LevelKey::new(order.side, order.price));
            let attachment = candidates
                .into_iter()
                .find(|candidate| queue.is_some_and(|queue| queue.contains(candidate)));
            if let Some(order) = self.live_orders.get_mut(&local_order_id) {
                order.attached_behind_order_id = attachment;
            }
        }
    }
}
