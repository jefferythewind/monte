//! The instruments a recorder records.
//!
//! Which markets a host records is a local choice. The recorder unit sets
//! [`RECORDED_INSTRUMENTS_ENV`] to the path of this recorder's recorded
//! instruments file, `{"instruments": [...]}`, and the recorder records
//! exactly those. There is no "everything": a recorder without the file fails
//! at startup instead of recording whatever a checked-in config happens to
//! list.
//!
//! Most venues list instrument IDs, which must name markets their checked-in
//! config defines (see [`select_recorded`]). A venue that resolves its own
//! market definitions lists the venue's native IDs instead, such as
//! Hyperliquid's `{"coin": "xyz:ANT"}`, and reads them with
//! [`load_recorded`].

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, de::DeserializeOwned};
use std::{collections::BTreeSet, env, fs, path::PathBuf};

/// Path of this recorder's recorded instruments file.
pub const RECORDED_INSTRUMENTS_ENV: &str = "MARKET_DATA_RECORDED_INSTRUMENTS";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedInstrumentsFile<T> {
    instruments: Vec<T>,
}

/// Where [`RECORDED_INSTRUMENTS_ENV`] points, which must be set.
pub(crate) fn recorded_instruments_path() -> Result<PathBuf> {
    let value = env::var(RECORDED_INSTRUMENTS_ENV).map_err(|_| {
        anyhow!(
            "{RECORDED_INSTRUMENTS_ENV} is required: set it to the path of this recorder's \
             recorded instruments file, such as {{\"instruments\": [\"KURU2.MONUSDC\"]}}."
        )
    })?;
    let value = value.trim();
    ensure!(
        !value.is_empty(),
        "{RECORDED_INSTRUMENTS_ENV} is blank: set it to the path of this recorder's recorded \
         instruments file."
    );
    Ok(PathBuf::from(value))
}

/// The entries of this recorder's recorded instruments file, which must list
/// at least one.
pub(crate) fn load_recorded<T: DeserializeOwned>() -> Result<Vec<T>> {
    let path = recorded_instruments_path()?;
    let raw = fs::read_to_string(&path).with_context(|| {
        format!(
            "failed to read {RECORDED_INSTRUMENTS_ENV} file {}",
            path.display()
        )
    })?;
    parse_recorded(&raw)
        .with_context(|| format!("invalid {RECORDED_INSTRUMENTS_ENV} file {}", path.display()))
}

fn parse_recorded<T: DeserializeOwned>(json: &str) -> Result<Vec<T>> {
    let file: RecordedInstrumentsFile<T> = serde_json::from_str(json)?;
    ensure!(
        !file.instruments.is_empty(),
        "the instruments list is empty: list the instruments to record"
    );
    Ok(file.instruments)
}

/// Instrument IDs, each listed once.
fn instrument_ids(entries: Vec<String>) -> Result<BTreeSet<String>> {
    let mut instruments = BTreeSet::new();
    for instrument in entries {
        ensure!(
            !instrument.trim().is_empty() && instrument.trim() == instrument,
            "invalid instrument ID {instrument:?}"
        );
        ensure!(
            instruments.insert(instrument.clone()),
            "instrument {instrument} is listed twice"
        );
    }
    Ok(instruments)
}

/// The `markets` this recorder records, in config order. `venue` is the
/// instrument ID prefix, such as `KURU2`, and `instrument_symbol` gives a
/// market's symbol, the part after the dot. Naming an instrument the config
/// does not define, or another venue's, is an error: a typo would otherwise
/// record nothing for that instrument and look the same as a quiet market.
fn select<T>(
    wanted: &BTreeSet<String>,
    venue: &str,
    markets: Vec<T>,
    instrument_symbol: impl Fn(&T) -> String,
) -> Result<Vec<T>> {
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

/// The `markets` of a venue config that this recorder's recorded instruments
/// file names by instrument ID.
pub(crate) fn select_recorded<T>(
    venue: &str,
    markets: Vec<T>,
    instrument_symbol: impl Fn(&T) -> String,
) -> Result<Vec<T>> {
    let wanted = instrument_ids(load_recorded()?)?;
    select(&wanted, venue, markets, instrument_symbol)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env::with_env;

    fn markets() -> Vec<&'static str> {
        vec!["MONUSDC", "ANTXUSDC", "WETHUSDC"]
    }

    fn select_ids(instruments: &[&str]) -> Result<Vec<&'static str>> {
        let wanted = instrument_ids(instruments.iter().map(|id| (*id).to_owned()).collect())?;
        select(&wanted, "KURU2", markets(), |market| market.to_string())
    }

    #[test]
    fn a_list_keeps_its_markets_in_config_order() {
        assert_eq!(
            select_ids(&["KURU2.WETHUSDC", "KURU2.MONUSDC"]).unwrap(),
            vec!["MONUSDC", "WETHUSDC"]
        );
    }

    #[test]
    fn an_undefined_instrument_is_refused() {
        let error = select_ids(&["KURU2.MONUSDC", "KURU2.NOPEUSDC"]).unwrap_err();
        assert!(
            format!("{error:#}").contains("KURU2.NOPEUSDC"),
            "unexpected error: {error:#}"
        );
    }

    #[test]
    fn another_venues_instrument_is_refused() {
        let error = select_ids(&["KURU2.MONUSDC", "HYPERLIQUID.MONUSDCP"]).unwrap_err();
        assert!(
            format!("{error:#}").contains("HYPERLIQUID.MONUSDCP"),
            "unexpected error: {error:#}"
        );
    }

    #[test]
    fn there_is_no_all() {
        let error = select_ids(&["all"]).unwrap_err();
        assert!(format!("{error:#}").contains("all"), "{error:#}");
    }

    #[test]
    fn a_malformed_list_is_refused() {
        for json in [
            r#"{"instruments": []}"#,
            r#"{"instruments": "all"}"#,
            r#"{"instruments": "KURU2.MONUSDC"}"#,
            r#"{"instruments": ["KURU2.MONUSDC"], "extra": 1}"#,
            r#"["KURU2.MONUSDC"]"#,
        ] {
            assert!(parse_recorded::<String>(json).is_err(), "accepted {json}");
        }
        for entries in [
            vec!["KURU2.MONUSDC", "KURU2.MONUSDC"],
            vec![" KURU2.MONUSDC"],
        ] {
            let entries = entries.into_iter().map(str::to_owned).collect();
            assert!(instrument_ids(entries).is_err());
        }
    }

    #[test]
    fn the_variable_names_a_file() {
        let path =
            env::temp_dir().join(format!("recorded_instruments_{}.json", std::process::id()));
        fs::write(&path, r#"{"instruments": ["KURU2.MONUSDC"]}"#).unwrap();
        let path_text = path.to_string_lossy().into_owned();
        with_env(&[(RECORDED_INSTRUMENTS_ENV, Some(&path_text))], || {
            assert_eq!(
                load_recorded::<String>().unwrap(),
                vec!["KURU2.MONUSDC".to_owned()]
            );
        });
        for value in [
            None,
            Some(""),
            Some("all"),
            Some("/nonexistent/instruments.json"),
        ] {
            with_env(&[(RECORDED_INSTRUMENTS_ENV, value)], || {
                assert!(load_recorded::<String>().is_err(), "{value:?}");
            });
        }
        let _ = fs::remove_file(path);
    }
}
