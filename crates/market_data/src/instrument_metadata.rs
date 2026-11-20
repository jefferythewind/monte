//! Conversion from decoded venue quantities to underlying units.
use anyhow::{Context, Result, anyhow, ensure};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, path::Path, sync::OnceLock};

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstrumentMetadata {
    /// Applied after the venue's wire-format decimal/lot decoding.
    pub quantity_multiplier: f64,
}

#[derive(Debug)]
pub struct InstrumentMetadataCatalog {
    instruments: BTreeMap<String, InstrumentMetadata>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MetadataFile {
    schema_version: u32,
    instruments: BTreeMap<String, InstrumentMetadata>,
}

/// Venues that state every quantity in base units: Hyperliquid's `sz` is in
/// the coin, for perps and spot alike. Binance spot and USD-M, and Bybit spot
/// and linear, state quantities in the base asset; their resolvers refuse
/// every other kind of market (Binance COIN-M and delivery contracts, Bybit
/// inverse and dated futures), whose sizes are contracts. Coinbase and Kraken
/// record only spot products (Kraken's resolver refuses a pair whose `lot` is
/// not `unit`), Lighter's resolver refuses a market whose size `multiplier`
/// is not 1, HelloTrade's refuses an instrument carrying a contract size, and
/// Databento's records only US equity datasets, which size in shares. KURU2
/// and Crystal decode a size by the base token's own precision
/// (`size_precision`, `10^base_decimals`), and Perpl by the perpetual's lot
/// decimals, which count the asset. Not listed: OKX, whose swap sizes are
/// contracts (`ctVal`), and Drake, whose size scale is a fixed constant the
/// chain does not confirm; their markets keep their entries.
const BASE_UNIT_VENUES: &[&str] = &[
    algo_mm_venues::hyperliquid::VENUE,
    algo_mm_venues::binance::VENUE,
    algo_mm_venues::bybit::VENUE,
    algo_mm_venues::coinbase::VENUE,
    algo_mm_venues::kraken::VENUE,
    algo_mm_venues::lighter::VENUE,
    algo_mm_venues::hellotrade::market::VENUE,
    algo_mm_venues::databento::VENUE,
    algo_mm_venues::kuru2::definition::VENUE,
    algo_mm_venues::crystal::definition::VENUE,
    algo_mm_venues::perpl::definition::VENUE,
];

impl InstrumentMetadataCatalog {
    pub fn from_json(raw: &str) -> Result<Self> {
        let file: MetadataFile =
            serde_json::from_str(raw).context("invalid instrument metadata")?;
        ensure!(
            file.schema_version == 1,
            "unsupported instrument metadata schema"
        );
        for (instrument, metadata) in &file.instruments {
            ensure!(
                instrument
                    .split_once('.')
                    .is_some_and(|(e, s)| !e.is_empty() && !s.is_empty()),
                "invalid metadata instrument {instrument}"
            );
            ensure!(
                metadata.quantity_multiplier.is_finite() && metadata.quantity_multiplier > 0.0,
                "quantity_multiplier must be finite and positive: {instrument}"
            );
        }
        Ok(Self {
            instruments: file.instruments,
        })
    }

    pub fn load(path: &Path) -> Result<Self> {
        Self::from_json(
            &fs::read_to_string(path)
                .with_context(|| format!("read instrument metadata {}", path.display()))?,
        )
    }

    /// Overrides contain the full catalog, not a patch. Loaded once per process.
    pub fn configured() -> Result<&'static Self> {
        static CATALOG: OnceLock<std::result::Result<InstrumentMetadataCatalog, String>> =
            OnceLock::new();
        CATALOG
            .get_or_init(|| {
                let result = match std::env::var_os("INSTRUMENT_METADATA_PATH") {
                    Some(path) => Self::load(Path::new(&path)),
                    None => Self::from_json(include_str!("../config/instrument-metadata.json")),
                };
                result.map_err(|e| format!("{e:#}"))
            })
            .as_ref()
            .map_err(|e| anyhow!("{e}"))
    }

    pub fn instruments(&self) -> impl Iterator<Item = &str> {
        self.instruments.keys().map(String::as_str)
    }

    pub fn get(&self, instrument: &str) -> Result<InstrumentMetadata> {
        self.instruments
            .get(instrument)
            .copied()
            .with_context(|| format!("missing instrument metadata for {instrument}"))
    }

    /// The catalog entry, or for a venue whose quantities are always in base
    /// units, 1. Such a venue's instruments need no entry, so a host can
    /// record a new listing without a commit.
    pub fn quantity_multiplier(&self, instrument: &str) -> Result<f64> {
        if let Some(metadata) = self.instruments.get(instrument) {
            return Ok(metadata.quantity_multiplier);
        }
        let venue = instrument.split_once('.').map(|(venue, _)| venue);
        if venue.is_some_and(|venue| BASE_UNIT_VENUES.contains(&venue)) {
            return Ok(1.0);
        }
        Ok(self.get(instrument)?.quantity_multiplier)
    }
}

#[cfg(test)]
mod tests;
