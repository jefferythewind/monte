//! The instruments a recorder records.
//!
//! A venue's checked-in market-data config defines every market replay can
//! read. Which of them a host records is a local choice: the recorder unit
//! sets [`RECORDED_INSTRUMENTS_ENV`] to the path of a JSON file listing the
//! instrument IDs, and the recorder keeps only those markets. Recording every
//! defined market takes an explicit [`ALL_INSTRUMENTS`] instead of a path, the
//! same way `MARKET_DATA_SEGMENT_SPOOL=none` makes skipping the spool
//! explicit, so a unit that forgot the list fails at startup instead of
//! quietly recording everything.
//!
//! The file is `{"instruments": ["KURU2.MONUSDC", "KURU2.ANTXUSDC"]}`.

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Deserialize;
use std::{collections::BTreeSet, env, fs, path::Path};

/// Path of this recorder's recorded instruments file, or [`ALL_INSTRUMENTS`].
pub const RECORDED_INSTRUMENTS_ENV: &str = "MARKET_DATA_RECORDED_INSTRUMENTS";

/// Record every market the venue config defines.
pub const ALL_INSTRUMENTS: &str = "all";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RecordedInstruments {
    All,
    Only(BTreeSet<String>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedInstrumentsFile {
    instruments: Vec<String>,
}

impl RecordedInstruments {
    /// [`RECORDED_INSTRUMENTS_ENV`], which must be set: [`ALL_INSTRUMENTS`],
    /// or the path of a recorded instruments file.
    pub(crate) fn require() -> Result<Self> {
        let value = env::var(RECORDED_INSTRUMENTS_ENV).map_err(|_| {
            anyhow!(
                "{RECORDED_INSTRUMENTS_ENV} is required: set it to the path of a JSON file \
                 such as {{\"instruments\": [\"KURU2.MONUSDC\"]}}, or to `{ALL_INSTRUMENTS}` \
                 to record every market the venue config defines."
            )
        })?;
        let value = value.trim();
        ensure!(
            !value.is_empty(),
            "{RECORDED_INSTRUMENTS_ENV} is blank: set it to the path of a recorded instruments \
             file, or to `{ALL_INSTRUMENTS}`."
        );
        if value.eq_ignore_ascii_case(ALL_INSTRUMENTS) {
            return Ok(Self::All);
        }
        Self::load(Path::new(value))
    }

    fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path).with_context(|| {
            format!(
                "failed to read {RECORDED_INSTRUMENTS_ENV} file {}",
                path.display()
            )
        })?;
        Self::parse(&raw)
            .with_context(|| format!("invalid {RECORDED_INSTRUMENTS_ENV} file {}", path.display()))
    }

    pub(crate) fn parse(json: &str) -> Result<Self> {
        let file: RecordedInstrumentsFile = serde_json::from_str(json)?;
        let mut instruments = BTreeSet::new();
        for instrument in file.instruments {
            ensure!(
                !instrument.trim().is_empty() && instrument.trim() == instrument,
                "invalid instrument ID {instrument:?}"
            );
            ensure!(
                instruments.insert(instrument.clone()),
                "instrument {instrument} is listed twice"
            );
        }
        ensure!(
            !instruments.is_empty(),
            "the instruments list is empty: list the instrument IDs to record, or set \
             {RECORDED_INSTRUMENTS_ENV} to `{ALL_INSTRUMENTS}`."
        );
        Ok(Self::Only(instruments))
    }

    /// The `markets` this recorder records, in config order. `venue` is the
    /// instrument ID prefix, such as `KURU2`, and `instrument_symbol` gives a
    /// market's symbol, the part after the dot. Naming an instrument the
    /// config does not define, or another venue's, is an error: a typo would
    /// otherwise record nothing for that instrument and look the same as a
    /// quiet market.
    pub(crate) fn select<T>(
        &self,
        venue: &str,
        markets: Vec<T>,
        instrument_symbol: impl Fn(&T) -> String,
    ) -> Result<Vec<T>> {
        let Self::Only(wanted) = self else {
            return Ok(markets);
        };
        let mut found = BTreeSet::new();
        let selected: Vec<T> = markets
            .into_iter()
            .filter(|market| {
                let instrument = format!("{venue}.{}", instrument_symbol(market));
                let keep = wanted.contains(&instrument);
                if keep {
                    found.insert(instrument);
                }
                keep
            })
            .collect();
        let missing: Vec<&str> = wanted.difference(&found).map(String::as_str).collect();
        if !missing.is_empty() {
            bail!(
                "{RECORDED_INSTRUMENTS_ENV} names instruments this {venue} recorder's config \
                 does not define: {}",
                missing.join(", ")
            );
        }
        Ok(selected)
    }
}

/// [`RecordedInstruments::require`], then [`RecordedInstruments::select`].
pub(crate) fn select_recorded<T>(
    venue: &str,
    markets: Vec<T>,
    instrument_symbol: impl Fn(&T) -> String,
) -> Result<Vec<T>> {
    RecordedInstruments::require()?.select(venue, markets, instrument_symbol)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env::with_env;

    fn markets() -> Vec<&'static str> {
        vec!["MONUSDC", "ANTXUSDC", "WETHUSDC"]
    }

    fn select(instruments: &[&str]) -> Result<Vec<&'static str>> {
        let json = serde_json::json!({ "instruments": instruments }).to_string();
        RecordedInstruments::parse(&json)?.select("KURU2", markets(), |market| market.to_string())
    }

    #[test]
    fn a_list_keeps_its_markets_in_config_order() {
        assert_eq!(
            select(&["KURU2.WETHUSDC", "KURU2.MONUSDC"]).unwrap(),
            vec!["MONUSDC", "WETHUSDC"]
        );
    }

    #[test]
    fn an_undefined_instrument_is_refused() {
        let error = select(&["KURU2.MONUSDC", "KURU2.NOPEUSDC"]).unwrap_err();
        assert!(
            format!("{error:#}").contains("KURU2.NOPEUSDC"),
            "unexpected error: {error:#}"
        );
    }

    #[test]
    fn another_venues_instrument_is_refused() {
        let error = select(&["KURU2.MONUSDC", "HYPERLIQUID.MONUSDCP"]).unwrap_err();
        assert!(
            format!("{error:#}").contains("HYPERLIQUID.MONUSDCP"),
            "unexpected error: {error:#}"
        );
    }

    #[test]
    fn a_malformed_list_is_refused() {
        for json in [
            r#"{"instruments": []}"#,
            r#"{"instruments": ["KURU2.MONUSDC", "KURU2.MONUSDC"]}"#,
            r#"{"instruments": [" KURU2.MONUSDC"]}"#,
            r#"{"instruments": "KURU2.MONUSDC"}"#,
            r#"{"instruments": ["KURU2.MONUSDC"], "extra": 1}"#,
            r#"["KURU2.MONUSDC"]"#,
        ] {
            assert!(RecordedInstruments::parse(json).is_err(), "accepted {json}");
        }
    }

    #[test]
    fn the_variable_names_all_or_a_file() {
        let path =
            env::temp_dir().join(format!("recorded_instruments_{}.json", std::process::id()));
        fs::write(&path, r#"{"instruments": ["KURU2.MONUSDC"]}"#).unwrap();
        let path_text = path.to_string_lossy().into_owned();
        for (value, expected) in [
            ("all", Some(RecordedInstruments::All)),
            (" ALL ", Some(RecordedInstruments::All)),
            (
                path_text.as_str(),
                Some(RecordedInstruments::Only(BTreeSet::from([
                    "KURU2.MONUSDC".to_string()
                ]))),
            ),
            ("/nonexistent/recorded-instruments.json", None),
            ("", None),
        ] {
            with_env(&[(RECORDED_INSTRUMENTS_ENV, Some(value))], || {
                assert_eq!(RecordedInstruments::require().ok(), expected, "{value:?}");
            });
        }
        let _ = fs::remove_file(path);
    }

    #[test]
    fn an_unset_variable_is_refused() {
        with_env(&[(RECORDED_INSTRUMENTS_ENV, None)], || {
            let error = RecordedInstruments::require().unwrap_err();
            assert!(
                format!("{error:#}").contains("is required"),
                "unexpected error: {error:#}"
            );
        });
    }
}
