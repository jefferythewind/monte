//! EIP-1559 fees and the RPC endpoint, as the on-chain venues read them from a
//! strategy's `--secrets-env` file.
//!
//! The names are the same on every venue because the file is already scoped
//! to one strategy on one venue.
//!
//! Monad charges `gas_limit * min(max_fee, base_fee + priority_fee)`. Either
//! cap may be fixed; an unset one follows `eth_gasPrice`, which a background
//! thread refreshes so sends never wait on it.

use super::EvmError;
use super::rpc::JsonRpc;
use serde_json::json;
use std::env;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::thread;
use std::time::Duration;

pub const RPC_URL: &str = "RPC_URL";
pub const RECONCILE_RPC_URL: &str = "RECONCILE_RPC_URL";
pub const MAX_FEE_PER_GAS_WEI: &str = "MAX_FEE_PER_GAS_WEI";
pub const MAX_PRIORITY_FEE_PER_GAS_WEI: &str = "MAX_PRIORITY_FEE_PER_GAS_WEI";

const GAS_PRICE_REFRESH: Duration = Duration::from_secs(1);

/// The RPC endpoint from `RPC_URL`. Refuses non-`https://` URLs so a
/// plaintext endpoint cannot be MITM'd.
pub fn rpc_url_from_env() -> Result<String, EvmError> {
    rpc_url(&process_env)
}

/// An independent second RPC endpoint from `RECONCILE_RPC_URL` for in-run
/// reconciliation. Must use `https://` and have a different origin from
/// `primary_rpc_url`.
pub fn reconcile_rpc_url_from_env(primary_rpc_url: &str) -> Result<String, EvmError> {
    reconcile_rpc_url(&process_env, primary_rpc_url)
}

/// Validate that `raw` is a well-formed `https://` URL with a host. Never
/// quotes the input in errors, since RPC URLs often embed API keys.
pub fn validate_https_rpc_url(env_name: &str, raw: &str) -> Result<String, EvmError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(EvmError::new(format!("{env_name} is empty")));
    }
    let parsed = reqwest::Url::parse(trimmed).map_err(|_| {
        EvmError::new(format!(
            "{env_name} is not a valid URL; expected an https:// endpoint"
        ))
    })?;
    if parsed.scheme() != "https" {
        return Err(EvmError::new(format!(
            "unsupported {env_name} scheme {}://: use https://",
            printable_scheme(parsed.scheme())
        )));
    }
    if parsed.host_str().is_none() {
        return Err(EvmError::new(format!("{env_name} has no host")));
    }
    Ok(trimmed.to_owned())
}

fn printable_scheme(scheme: &str) -> String {
    scheme
        .chars()
        .filter(|c| c.is_ascii_graphic())
        .take(16)
        .collect()
}

fn rpc_url(lookup: &Lookup) -> Result<String, EvmError> {
    let value = lookup(RPC_URL)?.ok_or_else(|| {
        EvmError::new(format!(
            "{RPC_URL} is not set; add it to the --secrets-env file"
        ))
    })?;
    validate_https_rpc_url(RPC_URL, &value)
}

fn reconcile_rpc_url(lookup: &Lookup, primary_rpc_url: &str) -> Result<String, EvmError> {
    let primary_validated = validate_https_rpc_url(RPC_URL, primary_rpc_url)?;
    let value = lookup(RECONCILE_RPC_URL)?.ok_or_else(|| {
        EvmError::new(format!(
            "{RECONCILE_RPC_URL} is not set; add an independent https:// RPC endpoint to the \
             --secrets-env file"
        ))
    })?;
    let validated = validate_https_rpc_url(RECONCILE_RPC_URL, &value)?;
    let primary = reqwest::Url::parse(&primary_validated)
        .map_err(|_| EvmError::new(format!("{RPC_URL} is not a valid URL")))?;
    let reconcile = reqwest::Url::parse(&validated)
        .map_err(|_| EvmError::new(format!("{RECONCILE_RPC_URL} is not a valid URL")))?;
    if primary.host() == reconcile.host() {
        return Err(EvmError::new(format!(
            "{RECONCILE_RPC_URL} must point to an independent host from {RPC_URL} (both use \
             host {})",
            reconcile.host_str().unwrap_or("<unknown>")
        )));
    }
    Ok(validated)
}

/// Fee caps a strategy fixes; an unset cap follows the network gas price.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FeeCaps {
    pub max_fee_per_gas_wei: Option<u128>,
    pub max_priority_fee_per_gas_wei: Option<u128>,
}

impl FeeCaps {
    pub fn fixed(max_fee_per_gas_wei: u128, max_priority_fee_per_gas_wei: u128) -> Self {
        Self {
            max_fee_per_gas_wei: Some(max_fee_per_gas_wei),
            max_priority_fee_per_gas_wei: Some(max_priority_fee_per_gas_wei),
        }
    }

    /// `MAX_FEE_PER_GAS_WEI` and `MAX_PRIORITY_FEE_PER_GAS_WEI`.
    pub fn from_env() -> Result<Self, EvmError> {
        Self::from_lookup(&process_env)
    }

    fn from_lookup(lookup: &Lookup) -> Result<Self, EvmError> {
        let caps = Self {
            max_fee_per_gas_wei: wei(MAX_FEE_PER_GAS_WEI, lookup)?,
            max_priority_fee_per_gas_wei: wei(MAX_PRIORITY_FEE_PER_GAS_WEI, lookup)?,
        };
        caps.validate()?;
        Ok(caps)
    }

    pub fn validate(&self) -> Result<(), EvmError> {
        if self.max_fee_per_gas_wei == Some(0) {
            return Err(EvmError::new(format!(
                "{MAX_FEE_PER_GAS_WEI} must be above 0"
            )));
        }
        if let (Some(max_fee), Some(priority_fee)) =
            (self.max_fee_per_gas_wei, self.max_priority_fee_per_gas_wei)
            && priority_fee > max_fee
        {
            return Err(EvmError::new(format!(
                "{MAX_PRIORITY_FEE_PER_GAS_WEI} {priority_fee} is above \
                 {MAX_FEE_PER_GAS_WEI} {max_fee}"
            )));
        }
        Ok(())
    }

    fn is_fixed(&self) -> bool {
        self.max_fee_per_gas_wei.is_some() && self.max_priority_fee_per_gas_wei.is_some()
    }
}

/// The fees each transaction is signed with: the fixed caps, filled in from a
/// cached gas price where a cap is unset.
pub(crate) struct GasFees {
    caps: FeeCaps,
    /// Latest `eth_gasPrice`; `None` when both caps are fixed.
    gas_price_wei: Option<Arc<AtomicU64>>,
}

impl GasFees {
    /// Fetches the gas price once, then refreshes it in the background until
    /// this is dropped. No RPC when both caps are fixed.
    pub(crate) fn start(caps: FeeCaps, rpc: &JsonRpc) -> Result<Self, EvmError> {
        caps.validate()?;
        let gas_price_wei = if caps.is_fixed() {
            None
        } else {
            Some(gas_price_cache(rpc)?)
        };
        Ok(Self {
            caps,
            gas_price_wei,
        })
    }

    /// `(max_fee_per_gas, max_priority_fee_per_gas)` in wei.
    pub(crate) fn current(&self) -> (u128, u128) {
        let gas_price = || {
            self.gas_price_wei
                .as_ref()
                .map_or(0, |wei| u128::from(wei.load(Ordering::Relaxed)))
        };
        match (
            self.caps.max_fee_per_gas_wei,
            self.caps.max_priority_fee_per_gas_wei,
        ) {
            (Some(max_fee), Some(priority_fee)) => (max_fee, priority_fee),
            // A tip equal to the cap would pay the cap on every transaction;
            // pay the network price, never above the cap.
            (Some(max_fee), None) => {
                let price = gas_price().min(max_fee);
                (price, price)
            }
            (None, Some(priority_fee)) => (gas_price().max(priority_fee), priority_fee),
            (None, None) => (gas_price(), gas_price()),
        }
    }
}

fn gas_price_cache(rpc: &JsonRpc) -> Result<Arc<AtomicU64>, EvmError> {
    let wei = Arc::new(AtomicU64::new(fetch_gas_price(rpc)?));
    let (rpc, cache) = (rpc.clone(), Arc::downgrade(&wei));
    thread::spawn(move || refresh_gas_price(&rpc, cache));
    Ok(wei)
}

fn refresh_gas_price(rpc: &JsonRpc, cache: Weak<AtomicU64>) {
    loop {
        thread::sleep(GAS_PRICE_REFRESH);
        let Some(cache) = cache.upgrade() else {
            return;
        };
        match fetch_gas_price(rpc) {
            Ok(wei) => cache.store(wei, Ordering::Relaxed),
            Err(error) => eprintln!("gas price refresh failed; keeping last value: {error}"),
        }
    }
}

fn fetch_gas_price(rpc: &JsonRpc) -> Result<u64, EvmError> {
    let wei = rpc.hex_u128("eth_gasPrice", json!([]))?;
    u64::try_from(wei).map_err(|_| EvmError::new(format!("gas price {wei} exceeds u64")))
}

/// Reads one variable: `Ok(None)` when unset or blank.
type Lookup = dyn Fn(&str) -> Result<Option<String>, EvmError>;

fn wei(name: &str, lookup: &Lookup) -> Result<Option<u128>, EvmError> {
    lookup(name)?
        .map(|value| {
            value.trim().parse::<u128>().map_err(|_| {
                EvmError::new(format!(
                    "{name} must be an integer number of wei, got {value}"
                ))
            })
        })
        .transpose()
}

fn process_env(name: &str) -> Result<Option<String>, EvmError> {
    match env::var(name) {
        Ok(value) if value.trim().is_empty() => Ok(None),
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(EvmError::new(format!("{name} is not valid UTF-8: {error}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_rpc::mock_rpc;

    fn fees(caps: FeeCaps, gas_price: u64) -> GasFees {
        GasFees {
            caps,
            gas_price_wei: Some(Arc::new(AtomicU64::new(gas_price))),
        }
    }

    fn caps(max_fee: Option<u128>, priority_fee: Option<u128>) -> FeeCaps {
        FeeCaps {
            max_fee_per_gas_wei: max_fee,
            max_priority_fee_per_gas_wei: priority_fee,
        }
    }

    #[test]
    fn unset_caps_follow_the_gas_price() {
        assert_eq!(fees(caps(Some(100), Some(2)), 50).current(), (100, 2));
        assert_eq!(fees(caps(None, None), 50).current(), (50, 50));
        assert_eq!(fees(caps(None, Some(2)), 50).current(), (50, 2));
        assert_eq!(fees(caps(None, Some(80)), 50).current(), (80, 80));
    }

    #[test]
    fn a_max_fee_alone_caps_the_gas_price_rather_than_paying_it() {
        assert_eq!(fees(caps(Some(100), None), 50).current(), (50, 50));
        assert_eq!(fees(caps(Some(100), None), 300).current(), (100, 100));
    }

    #[test]
    fn caps_are_validated() {
        assert!(caps(Some(0), None).validate().is_err());
        assert!(caps(Some(1), Some(2)).validate().is_err());
        assert!(caps(Some(2), Some(2)).validate().is_ok());
        assert!(caps(None, Some(2)).validate().is_ok());
    }

    #[test]
    fn fixed_caps_never_query_the_gas_price() {
        let rpc = JsonRpc::new("http://127.0.0.1:0", None).unwrap();
        let fees = GasFees::start(FeeCaps::fixed(100, 2), &rpc).unwrap();
        assert_eq!(fees.current(), (100, 2));
    }

    #[test]
    fn start_caches_the_gas_price() {
        let (url, server) = mock_rpc(vec![("eth_gasPrice", json!({"result": "0x64"}))]);
        let fees = GasFees::start(FeeCaps::default(), &JsonRpc::new(url, None).unwrap()).unwrap();
        server.join().unwrap();

        // The server is gone, so any further RPC would fail.
        assert_eq!(fees.current(), (100, 100));
        assert_eq!(fees.current(), (100, 100));
    }

    #[test]
    fn reads_the_rpc_url_and_fee_caps_from_the_secrets_env() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                Ok(pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned()))
            }
        };

        assert!(rpc_url(&env(&[])).is_err());
        assert_eq!(
            rpc_url(&env(&[("RPC_URL", "https://rpc.example.com/key")])).unwrap(),
            "https://rpc.example.com/key"
        );
        assert_eq!(FeeCaps::from_lookup(&env(&[])).unwrap(), FeeCaps::default());
        let both = env(&[
            ("MAX_FEE_PER_GAS_WEI", "100"),
            ("MAX_PRIORITY_FEE_PER_GAS_WEI", "2"),
        ]);
        assert_eq!(FeeCaps::from_lookup(&both).unwrap(), FeeCaps::fixed(100, 2));
        let inverted = env(&[
            ("MAX_FEE_PER_GAS_WEI", "1"),
            ("MAX_PRIORITY_FEE_PER_GAS_WEI", "2"),
        ]);
        assert!(FeeCaps::from_lookup(&inverted).is_err());
        let garbled = env(&[("MAX_FEE_PER_GAS_WEI", "lots")]);
        assert!(FeeCaps::from_lookup(&garbled).is_err());
    }

    #[test]
    fn refuses_non_https_rpc_urls_without_leaking_secrets() {
        for bad in [
            "http://rpc.example.com/secret-api-key",
            "HTTP://rpc.example.com/secret-api-key",
            "ws://rpc.example.com/secret-api-key",
            "wss://rpc.example.com/secret-api-key",
            "rpc.example.com/secret-api-key",
            "   ",
        ] {
            let lookup = |name: &str| Ok((name == "RPC_URL").then(|| bad.to_owned()));
            let error = rpc_url(&lookup).unwrap_err().to_string();
            assert!(
                !error.contains("secret-api-key"),
                "error leaked secret: {error}"
            );
        }
        let http_lookup = |name: &str| {
            Ok((name == "RPC_URL").then(|| "http://rpc.example.com".to_owned()))
        };
        let http_err = rpc_url(&http_lookup).unwrap_err().to_string();
        assert!(http_err.contains("https://"), "unexpected error: {http_err}");
    }

    #[test]
    fn reconcile_rpc_url_requires_https_and_independent_origin() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                Ok(pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned()))
            }
        };

        let primary = "https://primary.example.com/v1/key-a";
        // Missing.
        assert!(reconcile_rpc_url(&env(&[]), primary).is_err());
        // Plain HTTP refused.
        assert!(
            reconcile_rpc_url(
                &env(&[("RECONCILE_RPC_URL", "http://backup.example.com")]),
                primary
            )
            .is_err()
        );
        // Same host as primary refused (even with a different path or port).
        for same_host in [
            "https://primary.example.com/v2/key-b",
            "https://PRIMARY.example.com:443/v2/key-b",
            "https://primary.example.com:8443/v2/key-b",
        ] {
            let lookup = |name: &str| {
                Ok((name == "RECONCILE_RPC_URL").then(|| same_host.to_owned()))
            };
            let err = reconcile_rpc_url(&lookup, primary)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("independent") && !err.contains("key-b"),
                "unexpected error for {same_host}: {err}"
            );
        }
        // Unparseable or non-https primary URL fails closed.
        assert!(
            reconcile_rpc_url(
                &env(&[("RECONCILE_RPC_URL", "https://backup.example.com/rpc")]),
                "not-a-url"
            )
            .is_err()
        );
        assert!(
            reconcile_rpc_url(
                &env(&[("RECONCILE_RPC_URL", "https://backup.example.com/rpc")]),
                "http://primary.example.com/rpc"
            )
            .is_err()
        );
        // Distinct https:// host accepted.
        assert_eq!(
            reconcile_rpc_url(
                &env(&[("RECONCILE_RPC_URL", "https://backup.example.com/rpc")]),
                primary
            )
            .unwrap(),
            "https://backup.example.com/rpc"
        );
    }
}
