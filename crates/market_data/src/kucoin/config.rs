//! Configuration and startup resolution for the KuCoin market-data recorder.

use crate::instrument_metadata::InstrumentMetadataCatalog;
use crate::recorded_instruments::load_recorded;
use crate::recorder_common::{
    AvroCodecChoice, env_var_any, initial_lookback_env, market_data_root_env,
    parse_segment_duration_env, rest_client, run_seconds_env,
};
use anyhow::{Context, Result, anyhow, bail};
use monte_venues::kucoin::{self, Category, MarketDefinition, MarketId};
use std::path::PathBuf;
use tokio::time::Duration;

pub(crate) const KUCOIN_DATA_DIR_NAME: &str = "kucoin";
pub(crate) const DEFAULT_SPOT_WS_URL: &str = "wss://x-push-spot.kucoin.com";
pub(crate) const DEFAULT_PERP_WS_URL: &str = "wss://x-push-futures.kucoin.com";
pub(crate) const DEFAULT_OBU_DEPTH: &str = "increment@10ms";

pub(crate) fn parse_category(value: &str) -> Result<Category> {
    match value.trim().to_ascii_lowercase().as_str() {
        "spot" => Ok(Category::Spot),
        "perp" | "perps" | "perpetual" | "perpetuals" | "futures" | "linear" => {
            Ok(Category::Perp)
        }
        other => bail!("unsupported KuCoin category {other}"),
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Config {
    pub(crate) data_dir: PathBuf,
    pub(crate) spot_ws_url: String,
    pub(crate) perp_ws_url: String,
    pub(crate) obu_depth: String,
    pub(crate) run_seconds: Option<Duration>,
    pub(crate) segment_duration: Option<Duration>,
    pub(crate) initial_lookback: Duration,
    pub(crate) avro_codec: AvroCodecChoice,
    pub(crate) category: Option<Category>,
    pub(crate) markets: Vec<MarketConfig>,
}

#[derive(Clone, Debug)]
pub(crate) struct MarketConfig {
    pub(crate) category: Category,
    /// Native KuCoin symbol, e.g. `BTC-USDT` or `XBTUSDTM`.
    pub(crate) pair: String,
    /// Normalized instrument symbol after `KUCOIN.`, e.g. `BTCUSDT` or `BTCUSDTP`.
    pub(crate) instrument_symbol: String,
    /// Full instrument ID, e.g. `KUCOIN.BTCUSDT` or `KUCOIN.BTCUSDTP`.
    pub(crate) instrument: String,
    /// Serialized `MarketDefinition` written into each segment's Avro header.
    pub(crate) definition_json: String,
}

impl Config {
    pub(crate) async fn from_env() -> Result<Self> {
        crate::avro_files::require_segment_spool()?;
        let data_dir = market_data_root_env().join(KUCOIN_DATA_DIR_NAME);
        let spot_ws_url = env_var_any(&["KUCOIN_SPOT_WS_URL", "KUCOIN_WS_URL"])
            .unwrap_or_else(|| DEFAULT_SPOT_WS_URL.to_string());
        let perp_ws_url = env_var_any(&["KUCOIN_PERP_WS_URL", "KUCOIN_WS_URL"])
            .unwrap_or_else(|| DEFAULT_PERP_WS_URL.to_string());
        let rest_url = env_var_any(&["KUCOIN_REST_URL"])
            .unwrap_or_else(|| kucoin::DEFAULT_REST_URL.to_string());
        let obu_depth = match env_var_any(&["KUCOIN_OBU_DEPTH"]) {
            Some(raw) => {
                let depth = raw.trim().to_string();
                if depth != "increment@10ms" {
                    bail!(
                        "unsupported KUCOIN_OBU_DEPTH={depth:?}; only \"increment@10ms\" is supported"
                    );
                }
                depth
            }
            None => DEFAULT_OBU_DEPTH.to_string(),
        };
        let run_seconds = run_seconds_env()?;
        let segment_duration = parse_segment_duration_env()?;
        let initial_lookback = initial_lookback_env()?;
        let avro_codec = AvroCodecChoice::from_env()?;
        let category = env_var_any(&["KUCOIN_CATEGORY"])
            .map(|value| parse_category(&value))
            .transpose()?;

        let mut recorded: Vec<MarketId> = load_recorded()?;
        if let Some(selected) = category {
            recorded.retain(|market| market.category == selected);
        }
        if recorded.is_empty() {
            bail!("the recorded instruments list no KuCoin market");
        }
        let client = rest_client("KuCoin")?;
        let definitions = kucoin::fetch_definitions(&client, &rest_url, &recorded)
            .await
            .map_err(|err| anyhow!("{err}"))
            .with_context(|| format!("failed to resolve KuCoin markets from {rest_url}"))?;
        check_contract_values(&definitions)?;

        let markets = definitions
            .into_iter()
            .map(|def| {
                let definition_json = serde_json::to_string(&def)
                    .context("failed to serialize KuCoin definition")?;
                let instrument_symbol = def.instrument_symbol().to_string();
                Ok(MarketConfig {
                    category: def.category,
                    pair: def.symbol,
                    instrument_symbol,
                    instrument: def.instrument,
                    definition_json,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(Self {
            data_dir,
            spot_ws_url,
            perp_ws_url,
            obu_depth,
            run_seconds,
            segment_duration,
            initial_lookback,
            avro_codec,
            category,
            markets,
        })
    }

    pub(crate) fn ws_url_for(&self, category: Category) -> &str {
        match category {
            Category::Spot => &self.spot_ws_url,
            Category::Perp => &self.perp_ws_url,
        }
    }
}

/// Every KuCoin perpetual sizes in contracts, so replay and live consumption
/// scale it from `instrument-metadata.json`. Refuse to start unless each
/// perpetual has an entry matching KuCoin's `unitSize`.
pub(crate) fn check_contract_values(definitions: &[MarketDefinition]) -> Result<()> {
    let perps: Vec<&MarketDefinition> = definitions
        .iter()
        .filter(|def| def.category == Category::Perp)
        .collect();
    if perps.is_empty() {
        return Ok(());
    }
    let metadata = InstrumentMetadataCatalog::configured()
        .context("failed to load instrument metadata for KuCoin perpetuals")?;
    for def in perps {
        let multiplier = def
            .quantity_multiplier()
            .map_err(|err| anyhow!("{err}"))?;
        metadata
            .check_contract_multiplier(&def.instrument, multiplier)
            .with_context(|| {
                format!(
                    "KuCoin perpetual {} (unitSize={multiplier}) is missing or \
                     mismatched in instrument-metadata.json",
                    def.instrument
                )
            })?;
    }
    Ok(())
}
