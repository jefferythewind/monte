//! When a strategy in `ReducePosition` has nothing left to reduce, which
//! moves it to `Stopped`.

use crate::StrategyRuntime;
use algo_mm_actors::{OrderSizeRules, StrategyMode};
use algo_mm_core::InstrumentId;
use std::collections::BTreeMap;

impl StrategyRuntime {
    /// Move `ReducePosition` to `Stopped` once it is flat and no order can
    /// still fill, so a late fill never moves a strategy in `Stopped` mode
    /// off flat. `marks` are the PnL marks, which value a leftover position
    /// against the venue's minimum order value.
    pub(crate) fn stop_reduce_position_when_flat(
        &mut self,
        has_open_orders: bool,
        marks: Option<&BTreeMap<InstrumentId, f64>>,
    ) {
        if self.state.mode != StrategyMode::ReducePosition || has_open_orders {
            return;
        }
        let Some(marks) = marks else {
            return;
        };
        if self.is_flat(marks) {
            self.state
                .set_mode(StrategyMode::Stopped, "flat in ReducePosition");
        }
    }

    /// Whether no instrument has a position a reducing order could trade:
    /// each is 0, or less than one step of the venue's size grid, or worth
    /// less than its minimum order at its PnL mark. A position on an
    /// instrument with no mark is never flat.
    pub(crate) fn is_flat(&self, marks: &BTreeMap<InstrumentId, f64>) -> bool {
        self.positions_by_instrument()
            .iter()
            .all(|(instrument, &position)| {
                if position == 0.0 {
                    return true;
                }
                let rules = self.order_rules_for_instrument(instrument);
                let quantity = rules.on_grid(position.abs());
                quantity <= 0.0
                    || marks
                        .get(instrument)
                        .is_some_and(|&mark| !rules.meets_minimum(quantity, mark))
            })
    }

    fn order_rules_for_instrument(&self, instrument: &InstrumentId) -> OrderSizeRules {
        self.actors()
            .iter()
            .find(|slot| &slot.instrument == instrument)
            .map(|slot| slot.order_rules)
            .unwrap_or_default()
    }
}
