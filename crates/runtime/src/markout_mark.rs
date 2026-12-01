//! The mark a live strategy's markouts score fills against: each traded
//! instrument's microprice without this strategy's own resting orders.
//!
//! Not the PnL mark signal: that is often a midpoint, which a one-sided
//! book drags toward the thin side, so a fill on the thin side looks like
//! a loss before the market moves. And with our orders left in, the mark
//! would lean toward whichever side we were just filled on, scoring our own
//! quotes rather than the market's move. So the strategy process adds one
//! `Microprice` signal with `exclude_own_orders` per instrument its Actors
//! trade, whatever its configured signals are.

use algo_mm_config::{SignalConfig, StrategyConfig};
use algo_mm_core::{InstrumentId, SignalId};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

/// The markout mark signal for `instrument`.
pub fn signal_id(instrument: &InstrumentId) -> SignalId {
    SignalId::from(format!("Microprice:markout_mark_{instrument}"))
}

/// `strategy` with a markout mark signal added for every instrument its
/// Actors trade, which is every instrument a fill can be on.
pub fn with_markout_mark_signals(strategy: &StrategyConfig) -> StrategyConfig {
    let instruments: BTreeSet<&InstrumentId> = strategy
        .actors
        .iter()
        .map(|actor| actor.instrument())
        .collect();
    let mut strategy = strategy.clone();
    strategy
        .signals
        .extend(instruments.into_iter().map(signal_config));
    strategy
}

fn signal_config(instrument: &InstrumentId) -> SignalConfig {
    SignalConfig {
        id: Some(signal_id(instrument)),
        signal_type: Some("Microprice".to_owned()),
        params: Map::from_iter([
            ("instrument".to_owned(), Value::from(instrument.as_str())),
            ("exclude_own_orders".to_owned(), Value::Bool(true)),
        ]),
    }
}
