//! Telling an operator when an Actor's configured order is worth less than its
//! venue's minimum.
//!
//! An Actor drops an order worth less than the venue's minimum value
//! ([`OrderSizeRules::meets_minimum`]) rather than send one the venue would
//! refuse. That is right per order, but a configured size can fall under the
//! minimum for good when the price drops, and then the Actor quotes nothing
//! with no error. These notices say so once when it happens and once when it
//! ends.

use crate::ActorSlot;
use algo_mm_actors::OrderSizeRules;
use algo_mm_core::{ActorId, InstrumentId, SignalId};
use algo_mm_signals::{SignalSnapshot, SignalValue};
use std::collections::BTreeMap;

/// An Actor's configured order crossed its venue's minimum order value.
#[derive(Clone, Debug, PartialEq)]
pub struct OrderMinimumNotice {
    pub actor_id: ActorId,
    pub instrument: InstrumentId,
    /// The Actor's configured order quantity.
    pub quantity: f64,
    /// The Actor's fair value, the price the order was valued at.
    pub price: f64,
    /// The venue's minimum order value, in quote.
    pub min_notional: f64,
    /// Whether the order is now worth less than the minimum.
    pub below: bool,
}

impl OrderMinimumNotice {
    pub fn message(&self) -> String {
        let value = self.quantity * self.price;
        if self.below {
            format!(
                "{}: an order of {} {} at {} is worth {:.4}, under the venue's minimum of {}; \
                 the Actor sends no order until the price rises or its quantity is raised",
                self.actor_id, self.quantity, self.instrument, self.price, value, self.min_notional
            )
        } else {
            format!(
                "{}: an order of {} {} at {} is worth {:.4}, at least the venue's minimum of {} again",
                self.actor_id, self.quantity, self.instrument, self.price, value, self.min_notional
            )
        }
    }
}

/// Whether an order of `quantity` at `price` is worth less than `rules`'
/// minimum. `None` when there is no minimum or nothing to value.
fn below_minimum(rules: &OrderSizeRules, quantity: f64, price: f64) -> Option<bool> {
    (rules.min_notional > 0.0 && quantity > 0.0 && price.is_finite() && price > 0.0)
        .then(|| !rules.meets_minimum(quantity, price))
}

/// A notice for each Actor whose configured order crossed its venue's minimum
/// since the last call, valued at its fair value in `fair_values`. An Actor
/// with no valid fair value keeps its last state.
pub(crate) fn order_minimum_notices(
    actors: &mut [ActorSlot],
    fair_values: &BTreeMap<SignalId, SignalSnapshot>,
) -> Vec<OrderMinimumNotice> {
    let mut notices = Vec::new();
    for slot in actors {
        let Some(SignalSnapshot {
            value: SignalValue::Number(price),
            is_valid: true,
        }) = fair_values.get(&slot.valuation)
        else {
            continue;
        };
        let Some(below) = below_minimum(&slot.order_rules, slot.order_quantity, *price) else {
            continue;
        };
        if below != slot.below_minimum {
            slot.below_minimum = below;
            notices.push(OrderMinimumNotice {
                actor_id: slot.actor.id().clone(),
                instrument: slot.instrument.clone(),
                quantity: slot.order_quantity,
                price: *price,
                min_notional: slot.order_rules.min_notional,
                below,
            });
        }
    }
    notices
}

#[cfg(test)]
mod tests {
    use super::*;

    const KURU2_MON: OrderSizeRules = OrderSizeRules {
        size_units: None,
        min_notional: 10.0,
        min_quantity: 0.0,
    };

    #[test]
    fn a_minimum_is_crossed_only_by_the_order_value() {
        // 800 MON was worth $10.72 at $0.0134 and $8.24 at $0.0103.
        assert_eq!(below_minimum(&KURU2_MON, 800.0, 0.0134), Some(false));
        assert_eq!(below_minimum(&KURU2_MON, 800.0, 0.0103), Some(true));
        assert_eq!(below_minimum(&KURU2_MON, 1_200.0, 0.0103), Some(false));
        assert_eq!(below_minimum(&OrderSizeRules::default(), 800.0, 0.0103), None);
        assert_eq!(below_minimum(&KURU2_MON, 800.0, f64::NAN), None);
    }

    struct Idle(ActorId);

    impl algo_mm_actors::Actor for Idle {
        fn id(&self) -> &ActorId {
            &self.0
        }
        fn on_signal_update(
            &self,
            _ctx: &algo_mm_actors::ActorContext,
        ) -> Vec<algo_mm_actors::OrderIntent> {
            Vec::new()
        }
        fn on_signal_valid_update(
            &self,
            _ctx: &algo_mm_actors::ActorContext,
        ) -> Vec<algo_mm_actors::OrderIntent> {
            Vec::new()
        }
    }

    #[test]
    fn an_actor_is_reported_once_when_its_order_falls_under_the_minimum_and_once_when_it_recovers()
    {
        let fair_value = SignalId::from("PriceForNotional:fv");
        let mut actors = vec![
            ActorSlot::new(
                Box::new(Idle(ActorId::from("Quoter:q1"))),
                fair_value.clone(),
                "KURU2.MONUSDC",
                0.000_001,
            )
            .with_order_rules(KURU2_MON)
            .with_order_quantity(800.0),
        ];
        let at = |price: f64, is_valid: bool| {
            BTreeMap::from([(
                fair_value.clone(),
                SignalSnapshot {
                    value: SignalValue::Number(price),
                    is_valid,
                },
            )])
        };

        assert!(order_minimum_notices(&mut actors, &at(0.0134, true)).is_empty());
        let notices = order_minimum_notices(&mut actors, &at(0.0103, true));
        assert_eq!(notices.len(), 1);
        assert!(notices[0].below);
        assert!(order_minimum_notices(&mut actors, &at(0.0102, true)).is_empty());
        // An invalid fair value says nothing either way.
        assert!(order_minimum_notices(&mut actors, &at(0.0200, false)).is_empty());
        let notices = order_minimum_notices(&mut actors, &at(0.0130, true));
        assert_eq!(notices.len(), 1);
        assert!(!notices[0].below);
        // An Actor with no configured quantity, or a venue with no minimum, is
        // never reported.
        let mut no_quantity = vec![
            ActorSlot::new(
                Box::new(Idle(ActorId::from("Quoter:q2"))),
                fair_value.clone(),
                "KURU2.MONUSDC",
                0.000_001,
            )
            .with_order_rules(KURU2_MON),
        ];
        assert!(order_minimum_notices(&mut no_quantity, &at(0.0001, true)).is_empty());
    }

    #[test]
    fn the_message_names_the_order_value_and_the_minimum() {
        let notice = OrderMinimumNotice {
            actor_id: ActorId::from("Quoter:q1"),
            instrument: InstrumentId::from("KURU2.MONUSDC"),
            quantity: 800.0,
            price: 0.0103,
            min_notional: 10.0,
            below: true,
        };
        assert_eq!(
            notice.message(),
            "Quoter:q1: an order of 800 KURU2.MONUSDC at 0.0103 is worth 8.2400, under the venue's \
             minimum of 10; the Actor sends no order until the price rises or its quantity is raised"
        );
        let back = OrderMinimumNotice { below: false, price: 0.0134, ..notice };
        assert_eq!(
            back.message(),
            "Quoter:q1: an order of 800 KURU2.MONUSDC at 0.0134 is worth 10.7200, at least the \
             venue's minimum of 10 again"
        );
    }
}
