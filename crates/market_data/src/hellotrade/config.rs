//! The checked-in HelloTrade config, which names the markets recorded before
//! the recorder resolved its own. Replay and the catalog read it for those
//! older segments; the recorder does not. See
//! `docs/architecture/market-definitions.md`.

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::HashSet,
    env, fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Market {
    pub raw_symbol: String,
    pub symbol: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Config {
    pub markets: Vec<Market>,
}

impl Config {
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let fallback = env::var_os("HELLOTRADE_MARKET_DATA_CONFIG")
            .or_else(|| env::var_os("MARKET_DATA_CONFIG"))
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("config/hellotrade-market-data.json")
            });
        let path = path.unwrap_or(&fallback);
        let config: Self = serde_json::from_str(
            &fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?,
        )?;
        let mut raw = HashSet::new();
        let mut canonical = HashSet::new();
        for market in &config.markets {
            for name in [&market.raw_symbol, &market.symbol] {
                ensure!(
                    !name.is_empty()
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()),
                    "invalid HelloTrade symbol {name}"
                );
            }
            ensure!(
                raw.insert(&market.raw_symbol) && canonical.insert(&market.symbol),
                "duplicate HelloTrade market"
            );
        }
        Ok(config)
    }
}
