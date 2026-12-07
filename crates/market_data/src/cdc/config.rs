//! Configuration and startup resolution for the Crypto.com (CDC) market-data
//! recorder.

use crate::recorded_instruments::load_recorded;
use crate::recorder_common::{
    AvroCodecChoice, env_var_any, initial_lookback_env, market_data_root_env,
    parse_segment_duration_env, rest_client, run_seconds_env,
};
use anyhow::{Context, Result, anyhow, bail};
use monte_venues::cdc::{self, MarketId, MarketKind};
use std::path::PathBuf;
use tokio::time::Duration;

pub(crate) const CDC_DATA_DIR_NAME: &str = "cdc";
pub(crate) const DEFAULT_WS_URL: &str = "wss://stream.crypto.com/exchange/v1/market";
pub(crate) const DEFAULT_BOOK_DEPTH: usize = 50;
pub(crate) const DEFAULT_BOOK_UPDATE_FREQUENCY_MS: u64 = 10;
/// Crypto.com recommends sleeping 1 second after opening the WebSocket before
/// sending subscribe requests to avoid calendar-second rate-limit bursts.
pub(crate) const DEFAULT_SUBSCRIBE_DELAY: Duration = Duration::from_secs(1);

#[derive(Clone, Debug)]
pub(crate) struct Config {
    pub(crate) data_dir: PathBuf,
    pub(crate) ws_url: String,
    pub(crate) book_depth: usize,
    pub(crate) book_update_frequency_ms: u64,
    pub(crate) subscribe_delay: Duration,
    pub(crate) run_seconds: Option<Duration>,
    pub(crate) segment_duration: Option<Duration>,
    pub(crate) initial_lookback: Duration,
    pub(crate) avro_codec: AvroCodecChoice,
    pub(crate) markets: Vec<MarketConfig>,
}

#[derive(Clone, Debug)]
pub(crate) struct MarketConfig {
    pub(crate) kind: MarketKind,
    /// Native Crypto.com instrument name, e.g. `BTC_USD` or `BTCUSD-PERP`.
    pub(crate) instrument_name: String,
    /// Normalized instrument symbol after `CDC.`, e.g. `BTCUSD` or `BTCUSDP`.
    pub(crate) instrument_symbol: String,
    /// Full instrument ID, e.g. `CDC.BTCUSD` or `CDC.BTCUSDP`.
    pub(crate) instrument: String,
    /// Serialized `MarketDefinition` written into each segment's Avro header.
    pub(crate) definition_json: String,
}

impl Config {
    pub(crate) async fn from_env() -> Result<Self> {
        crate::avro_files::require_segment_spool()?;
        let data_dir = market_data_root_env().join(CDC_DATA_DIR_NAME);
        let ws_url = env_var_any(&["CDC_WS_URL"]).unwrap_or_else(|| DEFAULT_WS_URL.to_string());
        let rest_url =
            env_var_any(&["CDC_REST_URL"]).unwrap_or_else(|| cdc::DEFAULT_REST_URL.to_string());
        let book_depth = match env_var_any(&["CDC_BOOK_DEPTH"]) {
            Some(raw) => {
                let depth: usize = raw
                    .trim()
                    .parse()
                    .with_context(|| format!("invalid CDC_BOOK_DEPTH={raw:?}"))?;
                if depth != 10 && depth != 50 {
                    bail!(
                        "unsupported CDC_BOOK_DEPTH={depth}; \
                         Crypto.com SNAPSHOT_AND_UPDATE supports 10 or 50"
                    );
                }
                depth
            }
            None => DEFAULT_BOOK_DEPTH,
        };
        let book_update_frequency_ms = match env_var_any(&["CDC_BOOK_UPDATE_FREQUENCY_MS"]) {
            Some(raw) => {
                let freq: u64 = raw
                    .trim()
                    .parse()
                    .with_context(|| format!("invalid CDC_BOOK_UPDATE_FREQUENCY_MS={raw:?}"))?;
                if !matches!(freq, 10 | 100 | 500) {
                    bail!(
                        "unsupported CDC_BOOK_UPDATE_FREQUENCY_MS={freq}; \
                         Crypto.com SNAPSHOT_AND_UPDATE supports 10, 100, or 500"
                    );
                }
                freq
            }
            None => DEFAULT_BOOK_UPDATE_FREQUENCY_MS,
        };
        let run_seconds = run_seconds_env()?;
        let segment_duration = parse_segment_duration_env()?;
        let initial_lookback = initial_lookback_env()?;
        let avro_codec = AvroCodecChoice::from_env()?;

        let recorded: Vec<MarketId> = load_recorded()?;
        if recorded.is_empty() {
            bail!("the recorded instruments list no CDC market");
        }
        let client = rest_client("CDC")?;
        let definitions = cdc::fetch_definitions(&client, &rest_url, &recorded)
            .await
            .map_err(|err| anyhow!("{err}"))
            .with_context(|| format!("failed to resolve CDC markets from {rest_url}"))?;

        let markets = definitions
            .into_iter()
            .map(|def| {
                let definition_json =
                    serde_json::to_string(&def).context("failed to serialize CDC definition")?;
                let instrument_symbol = def.instrument_symbol().to_string();
                Ok(MarketConfig {
                    kind: def.kind,
                    instrument_name: def.instrument_name,
                    instrument_symbol,
                    instrument: def.instrument,
                    definition_json,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(Self {
            data_dir,
            ws_url,
            book_depth,
            book_update_frequency_ms,
            subscribe_delay: DEFAULT_SUBSCRIBE_DELAY,
            run_seconds,
            segment_duration,
            initial_lookback,
            avro_codec,
            markets,
        })
    }
}
