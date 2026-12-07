//! Configuration and startup resolution for the Bitget market-data recorder.

use crate::recorded_instruments::load_recorded;
use crate::recorder_common::{
    AvroCodecChoice, env_var_any, initial_lookback_env, market_data_root_env,
    parse_segment_duration_env, rest_client, run_seconds_env,
};
use anyhow::{Context, Result, anyhow, bail};
use monte_venues::bitget::{self, Category, MarketId};
use std::path::PathBuf;
use tokio::time::Duration;

pub(crate) const BITGET_DATA_DIR_NAME: &str = "bitget";
pub(crate) const DEFAULT_WS_URL: &str = "wss://ws.bitget.com/v3/ws/public";
pub(crate) const DEFAULT_BOOK_CHANNEL: &str = "books50";

pub(crate) fn parse_category(value: &str) -> Result<Category> {
    match value.trim().to_ascii_lowercase().as_str() {
        "spot" => Ok(Category::Spot),
        "perp" | "perps" | "perpetual" | "perpetuals" | "futures" | "usdt" | "usdt-futures"
        | "linear" => Ok(Category::Perp),
        other => bail!("unsupported Bitget category {other}"),
    }
}

pub(crate) fn parse_book_channel(value: &str) -> Result<String> {
    let channel = value.trim();
    match channel {
        "books50" | "books" => Ok(channel.to_string()),
        other => bail!(
            "unsupported BITGET_BOOK_CHANNEL={other:?}; supported incremental channels are \"books50\" (default, 20 ms) and \"books\" (full depth, 50 ms)"
        ),
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Config {
    pub(crate) data_dir: PathBuf,
    pub(crate) spot_ws_url: String,
    pub(crate) perp_ws_url: String,
    pub(crate) book_channel: String,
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
    /// Native Bitget symbol, e.g. `BTCUSDT`.
    pub(crate) venue_symbol: String,
    /// Normalized instrument symbol after `BITGET.`, e.g. `BTCUSDT` or `BTCUSDTP`.
    pub(crate) instrument_symbol: String,
    /// Full instrument ID, e.g. `BITGET.BTCUSDT` or `BITGET.BTCUSDTP`.
    pub(crate) instrument: String,
    /// Serialized `MarketDefinition` written into each segment's Avro header.
    pub(crate) definition_json: String,
}

impl Config {
    pub(crate) async fn from_env() -> Result<Self> {
        crate::avro_files::require_segment_spool()?;
        let data_dir = market_data_root_env().join(BITGET_DATA_DIR_NAME);
        let spot_ws_url = env_var_any(&["BITGET_SPOT_WS_URL", "BITGET_WS_URL"])
            .unwrap_or_else(|| DEFAULT_WS_URL.to_string());
        let perp_ws_url = env_var_any(&["BITGET_PERP_WS_URL", "BITGET_WS_URL"])
            .unwrap_or_else(|| DEFAULT_WS_URL.to_string());
        let rest_url = env_var_any(&["BITGET_REST_URL"])
            .unwrap_or_else(|| bitget::DEFAULT_REST_URL.to_string());
        let book_channel = match env_var_any(&["BITGET_BOOK_CHANNEL"]) {
            Some(raw) => parse_book_channel(&raw)?,
            None => DEFAULT_BOOK_CHANNEL.to_string(),
        };
        let run_seconds = run_seconds_env()?;
        let segment_duration = parse_segment_duration_env()?;
        let initial_lookback = initial_lookback_env()?;
        let avro_codec = AvroCodecChoice::from_env()?;
        let category = env_var_any(&["BITGET_CATEGORY"])
            .map(|value| parse_category(&value))
            .transpose()?;

        let mut recorded: Vec<MarketId> = load_recorded()?;
        if let Some(selected) = category {
            recorded.retain(|market| market.category == selected);
        }
        if recorded.is_empty() {
            bail!("the recorded instruments list no Bitget market");
        }
        let client = rest_client("Bitget")?;
        let definitions = bitget::fetch_definitions(&client, &rest_url, &recorded)
            .await
            .map_err(|err| anyhow!("{err}"))
            .with_context(|| format!("failed to resolve Bitget markets from {rest_url}"))?;

        let markets = definitions
            .into_iter()
            .map(|def| {
                let definition_json = serde_json::to_string(&def)
                    .context("failed to serialize Bitget definition")?;
                let instrument_symbol = def.instrument_symbol().to_string();
                Ok(MarketConfig {
                    category: def.category,
                    venue_symbol: def.symbol,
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
            book_channel,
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
