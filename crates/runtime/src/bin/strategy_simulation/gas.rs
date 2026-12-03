//! The gas a simulated strategy's transactions pay, for KURU2 with `direct`
//! order entry (through Relay, Kuru pays). Monad charges a transaction's gas
//! limit, not the gas it uses, so the cost of each call follows from the venue
//! config's limits and the gas price alone: the simulator splits each cycle's
//! requests into calls as the live venue does (`algo_mm_venues::kuru::plan_calls`)
//! and charges each call's limit. Gas is paid in MON and valued at the ending
//! PnL mark of `mark_instrument`, as the PnL values an open position.

use crate::summary::SimulationSummary;
use algo_mm_core::InstrumentId;
use algo_mm_simulator::{GasLimits, SimulatedGas};
use algo_mm_venues::kuru::{plan_calls, v2::Kuru2Gas};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Monad's minimum base fee, where both mainnet and testnet sit when not
/// congested.
const DEFAULT_BASE_FEE_GWEI: f64 = 100.0;
const WEI_PER_GWEI: f64 = 1e9;
const WEI_PER_MON: f64 = 1e18;

/// A spec's `gas` entry for one instrument. Limits it leaves out are the live
/// venue's defaults; set them as the venue config's `gas` sets them.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GasSpec {
    #[serde(default)]
    base_fee_gwei: Option<f64>,
    /// The tip: the venue config's `max_priority_fee_per_gas_gwei`.
    #[serde(default)]
    priority_fee_gwei: Option<f64>,
    #[serde(default)]
    packed_base: Option<u64>,
    #[serde(default)]
    packed_per_op: Option<u64>,
    #[serde(default)]
    ioc: Option<u64>,
    /// The instrument whose PnL mark prices MON in quote; the instrument
    /// itself when not given, which suits a MON-based market.
    #[serde(default)]
    mark_instrument: Option<InstrumentId>,
}

/// How one simulated instrument's sends pay gas.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Gas {
    limits: Kuru2Gas,
    price_gwei: f64,
    mark_instrument: InstrumentId,
}

impl Gas {
    /// The limits of the calls `KuruExecutionVenue::send_batch` would make.
    pub(crate) fn limits(&self) -> GasLimits {
        let limits = self.limits;
        Box::new(move |requests| {
            plan_calls(requests)
                .iter()
                .map(|call| limits.call_limit(call))
                .collect()
        })
    }

    fn mon(&self, gas: u64) -> f64 {
        gas as f64 * self.price_gwei * WEI_PER_GWEI / WEI_PER_MON
    }
}

/// Every `gas` entry, checked against the simulated instruments.
pub(crate) fn resolve_gas(
    simulated: &BTreeSet<&InstrumentId>,
    specs: &BTreeMap<InstrumentId, GasSpec>,
) -> Result<BTreeMap<InstrumentId, Gas>> {
    specs
        .iter()
        .map(|(instrument, spec)| {
            if !simulated.contains(instrument) {
                bail!("gas.{instrument} is not a simulated instrument");
            }
            if !instrument.as_str().starts_with("KURU2.") {
                bail!("gas.{instrument}: gas is simulated only for KURU2 direct order entry");
            }
            let base_fee = spec.base_fee_gwei.unwrap_or(DEFAULT_BASE_FEE_GWEI);
            let priority_fee = spec.priority_fee_gwei.unwrap_or(0.0);
            for (name, gwei) in [
                ("base_fee_gwei", base_fee),
                ("priority_fee_gwei", priority_fee),
            ] {
                if !(gwei.is_finite() && gwei >= 0.0) {
                    bail!("gas.{instrument}.{name} must be finite and not negative, not {gwei}");
                }
            }
            let defaults = Kuru2Gas::default();
            let mark_instrument = spec
                .mark_instrument
                .clone()
                .unwrap_or_else(|| instrument.clone());
            if !simulated.contains(&mark_instrument) {
                bail!("gas.{instrument}.mark_instrument {mark_instrument} is not simulated");
            }
            Ok((
                instrument.clone(),
                Gas {
                    limits: Kuru2Gas {
                        packed_base: spec.packed_base.unwrap_or(defaults.packed_base),
                        packed_per_op: spec.packed_per_op.unwrap_or(defaults.packed_per_op),
                        ioc: spec.ioc.unwrap_or(defaults.ioc),
                    },
                    price_gwei: base_fee + priority_fee,
                    mark_instrument,
                },
            ))
        })
        .collect()
}

/// One instrument's gas in a summary.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct InstrumentGas {
    pub(crate) calls: u64,
    pub(crate) gas: u64,
    pub(crate) gas_mon: f64,
    pub(crate) gas_quote: f64,
}

/// Put each metered instrument's gas into `summary`, with the PnL net of it.
pub(crate) fn add_gas_to_summary(
    summary: &mut SimulationSummary,
    gas: &BTreeMap<InstrumentId, Gas>,
    spent: &BTreeMap<InstrumentId, SimulatedGas>,
    ending_mark_prices: &BTreeMap<InstrumentId, f64>,
) -> Result<()> {
    if gas.is_empty() {
        return Ok(());
    }
    let mut total_quote = 0.0;
    for (instrument, gas) in gas {
        let spent = spent.get(instrument).copied().unwrap_or_default();
        let mark = ending_mark_prices
            .get(&gas.mark_instrument)
            .copied()
            .with_context(|| {
                format!(
                    "gas.{instrument}: no ending PnL mark for {} to value MON",
                    gas.mark_instrument
                )
            })?;
        let gas_mon = gas.mon(spent.gas);
        let gas_quote = gas_mon * mark;
        total_quote += gas_quote;
        if let Some(stats) = summary.instr_stats.get_mut(instrument) {
            stats.gas = Some(InstrumentGas {
                calls: spent.calls,
                gas: spent.gas,
                gas_mon,
                gas_quote,
            });
        }
    }
    summary.gas_quote = Some(total_quote);
    summary.pnl_after_gas = Some(summary.pnl - total_quote);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kuru2() -> InstrumentId {
        InstrumentId::from("KURU2.MONUSDC")
    }

    #[test]
    fn a_call_costs_its_limit_at_the_gas_price() {
        let kuru2 = kuru2();
        let simulated = BTreeSet::from([&kuru2]);
        let spec = GasSpec {
            priority_fee_gwei: Some(2.0),
            ..GasSpec::default()
        };
        let gas = resolve_gas(&simulated, &BTreeMap::from([(kuru2.clone(), spec)])).unwrap();
        // A one-order packed call at 102 gwei: what testnet and mainnet
        // charged every direct call in November 2026.
        assert!((gas[&kuru2].mon(520_000) - 0.05304).abs() < 1e-12);
    }

    #[test]
    fn gas_is_refused_off_kuru2_and_off_the_simulated_instruments() {
        let hyperliquid = InstrumentId::from("HYPERLIQUID.MON");
        let simulated = BTreeSet::from([&hyperliquid]);
        let error =
            resolve_gas(&simulated, &BTreeMap::from([(kuru2(), GasSpec::default())])).unwrap_err();
        assert!(error.to_string().contains("not a simulated instrument"));
        let error = resolve_gas(
            &simulated,
            &BTreeMap::from([(hyperliquid.clone(), GasSpec::default())]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("only for KURU2"));
    }
}
