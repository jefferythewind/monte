//! The mark a live strategy's markouts score fills against: each traded
//! instrument's microprice without this strategy's own resting orders.
//!
//! Not the PnL mark signal: that is often a midpoint, which a one-sided
//! book drags toward the thin side, so a fill on the thin side looks like
//! a loss before the market moves. And with our orders left in, the mark
//! would lean toward whichever side we were just filled on, scoring our own
//! quotes rather than the market's move.
//!
//! The strategy's config need not ask for it. For each instrument its Actors
//! trade, a configured `Microprice` on that instrument with
//! `exclude_own_orders` is the mark; without one, the strategy process adds
//! `Microprice:markout_mark_<instrument>` (`.` as `_`). So a strategy that already prices
//! with that signal does not compute it twice.

use crate::RuntimeBuildError;
use algo_mm_config::{SignalConfig, StrategyConfig};
use algo_mm_core::{InstrumentId, SignalId};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const SIGNAL_TYPE: &str = "Microprice";

/// The markout mark signal of every instrument `strategy`'s Actors trade,
/// which is every instrument a fill can be on: the first configured signal
/// that is one, or else the one [`with_markout_mark_signals`] adds.
pub fn signal_ids(
    strategy: &StrategyConfig,
) -> Result<BTreeMap<InstrumentId, SignalId>, RuntimeBuildError> {
    Ok(resolve(strategy)?
        .into_iter()
        .map(|(instrument, mark)| (instrument, mark.id().clone()))
        .collect())
}

/// `strategy` with a markout mark signal added for every traded instrument
/// whose config has none.
pub fn with_markout_mark_signals(
    strategy: &StrategyConfig,
) -> Result<StrategyConfig, RuntimeBuildError> {
    let added: Vec<SignalConfig> = resolve(strategy)?
        .into_values()
        .filter_map(|mark| match mark {
            Mark::Added(config) => Some(config),
            Mark::Configured(_) => None,
        })
        .collect();
    let mut strategy = strategy.clone();
    strategy.signals.extend(added);
    Ok(strategy)
}

enum Mark {
    Configured(SignalId),
    Added(SignalConfig),
}

impl Mark {
    fn id(&self) -> &SignalId {
        match self {
            Self::Configured(id) => id,
            Self::Added(config) => config.id.as_ref().expect("added signals have ids"),
        }
    }
}

fn resolve(strategy: &StrategyConfig) -> Result<BTreeMap<InstrumentId, Mark>, RuntimeBuildError> {
    let instruments: BTreeSet<&InstrumentId> = strategy
        .actors
        .iter()
        .map(|actor| actor.instrument())
        .collect();
    instruments
        .into_iter()
        .map(|instrument| {
            if let Some(id) = strategy
                .signals
                .iter()
                .find(|signal| is_markout_mark(signal, instrument))
                .and_then(|signal| signal.id.clone())
            {
                return Ok((instrument.clone(), Mark::Configured(id)));
            }
            let added = added_signal_config(instrument);
            if strategy.signals.iter().any(|signal| signal.id == added.id) {
                return Err(RuntimeBuildError::InvalidField {
                    field: "strategy.signals",
                    message: format!(
                        "{} is the markout mark the strategy process adds for {instrument}; \
                         configure it as a Microprice on {instrument} with \
                         exclude_own_orders true, or rename it",
                        added.id.as_ref().expect("added signals have ids"),
                    ),
                });
            }
            Ok((instrument.clone(), Mark::Added(added)))
        })
        .collect()
}

fn is_markout_mark(signal: &SignalConfig, instrument: &InstrumentId) -> bool {
    signal.id.is_some()
        && signal.signal_type.as_deref() == Some(SIGNAL_TYPE)
        && signal
            .params
            .get("instrument")
            .and_then(Value::as_str)
            .is_some_and(|configured| &InstrumentId::from(configured) == instrument)
        && signal.params.get("exclude_own_orders") == Some(&Value::Bool(true))
}

/// `Microprice:markout_mark_<instrument>`, with each character a signal id
/// cannot hold, such as the instrument's `.`, as `_`.
fn added_signal_config(instrument: &InstrumentId) -> SignalConfig {
    let identifier: String = instrument
        .as_str()
        .chars()
        .map(|character| match character {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => character,
            _ => '_',
        })
        .collect();
    SignalConfig {
        id: Some(SignalId::from(format!(
            "{SIGNAL_TYPE}:markout_mark_{identifier}"
        ))),
        signal_type: Some(SIGNAL_TYPE.to_owned()),
        params: Map::from_iter([
            ("instrument".to_owned(), Value::from(instrument.as_str())),
            ("exclude_own_orders".to_owned(), Value::Bool(true)),
        ]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use algo_mm_config::RuntimeConfig;

    /// A Quoter on KURU2.XAUT0USDC, with `signals` beside the `Midpoint:fair`
    /// it values with.
    fn strategy(signals: &str) -> StrategyConfig {
        let json = format!(
            r#"{{
              "strategy_id": "Strategy:test",
              "venue": {{
                "type": "Kuru2",
                "instrument": "KURU2.XAUT0USDC",
                "tick_size": 0.000001,
                "market_address": "0xmarket",
                "order_entry": "direct"
              }},
              "strategy": {{
                "actors": [{{
                  "id": "Quoter:q",
                  "type": "Quoter",
                  "valuation": "Midpoint:fair",
                  "instrument": "KURU2.XAUT0USDC",
                  "quantity": 0.05,
                  "iterations_widen": 4,
                  "iterations_max": 8,
                  "baseline_edge_bps": 2,
                  "prop_skew_entry": 0.3,
                  "prop_skew_exit": 0.15,
                  "prop_maintain": 0.1
                }}],
                "signals": [
                  {{"id": "Midpoint:fair", "type": "Midpoint", "instrument": "KURU2.XAUT0USDC"}}
                  {signals}
                ],
                "feeds": [{{"instrument": "KURU2.XAUT0USDC"}}],
                "pnl_mark_signal": "Midpoint:fair",
                "pnl_monitor_params": {{"drawdown_reduce": 500, "drawdown_shutdown": 1000}}
              }}
            }}"#
        );
        RuntimeConfig::from_json(&json).unwrap().strategy
    }

    fn ids(signals: &[SignalConfig]) -> Vec<&str> {
        signals
            .iter()
            .map(|signal| signal.id.as_ref().unwrap().as_str())
            .collect()
    }

    #[test]
    fn a_strategy_without_one_gets_one_added() {
        let strategy = strategy("");
        let with = with_markout_mark_signals(&strategy).unwrap();
        assert_eq!(
            ids(&with.signals),
            ["Midpoint:fair", "Microprice:markout_mark_KURU2_XAUT0USDC"]
        );
        assert_eq!(
            signal_ids(&strategy).unwrap(),
            BTreeMap::from([(
                InstrumentId::from("KURU2.XAUT0USDC"),
                SignalId::from("Microprice:markout_mark_KURU2_XAUT0USDC"),
            )])
        );
    }

    /// A configured microprice without our orders is the mark, under its own
    /// id, and nothing is added to compute it a second time.
    #[test]
    fn a_configured_one_is_used_rather_than_duplicated() {
        let strategy = strategy(
            r#", {"id": "Microprice:fair", "type": "Microprice",
                  "instrument": "KURU2.XAUT0USDC", "exclude_own_orders": true}"#,
        );
        let with = with_markout_mark_signals(&strategy).unwrap();
        assert_eq!(ids(&with.signals), ["Midpoint:fair", "Microprice:fair"]);
        assert_eq!(
            signal_ids(&strategy).unwrap()[&InstrumentId::from("KURU2.XAUT0USDC")],
            SignalId::from("Microprice:fair")
        );
    }

    /// A microprice with our orders in, or on another instrument, is not the
    /// mark, so one is still added.
    #[test]
    fn a_microprice_that_is_not_the_mark_does_not_stand_in_for_it() {
        for other in [
            r#", {"id": "Microprice:fair", "type": "Microprice", "instrument": "KURU2.XAUT0USDC"}"#,
            r#", {"id": "Microprice:fair", "type": "Microprice",
                  "instrument": "KURU2.XAUT0USDC", "exclude_own_orders": false}"#,
            r#", {"id": "Microprice:fair", "type": "Microprice",
                  "instrument": "OKX.XAUUSDTP", "exclude_own_orders": true}"#,
        ] {
            let with = with_markout_mark_signals(&strategy(other)).unwrap();
            assert_eq!(
                ids(&with.signals),
                [
                    "Midpoint:fair",
                    "Microprice:fair",
                    "Microprice:markout_mark_KURU2_XAUT0USDC"
                ],
                "{other}"
            );
        }
    }

    /// The added id configured as the mark is just a configured mark; as
    /// anything else it would clash, so startup refuses it by name.
    #[test]
    fn the_added_id_configured_as_something_else_is_refused() {
        let as_the_mark = strategy(
            r#", {"id": "Microprice:markout_mark_KURU2_XAUT0USDC", "type": "Microprice",
                  "instrument": "KURU2.XAUT0USDC", "exclude_own_orders": true}"#,
        );
        assert_eq!(
            ids(&with_markout_mark_signals(&as_the_mark).unwrap().signals),
            ["Midpoint:fair", "Microprice:markout_mark_KURU2_XAUT0USDC"]
        );

        let as_something_else = strategy(
            r#", {"id": "Microprice:markout_mark_KURU2_XAUT0USDC", "type": "Microprice",
                  "instrument": "KURU2.XAUT0USDC"}"#,
        );
        let error = with_markout_mark_signals(&as_something_else)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("Microprice:markout_mark_KURU2_XAUT0USDC is the markout mark"),
            "{error}"
        );
        assert!(signal_ids(&as_something_else).is_err());
    }
}
