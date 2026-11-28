//! Databento market definitions: the instrument ID every installation gives
//! a Databento raw symbol in a dataset, and what reading its recording needs.
//!
//! A host names the markets it wants by raw symbol, `SPY`, within the dataset
//! the recorder subscribes (`DATABENTO_DATASET`). One recorder records one
//! dataset; a symbol recorded from two datasets is two markets.
//!
//! The naming rule: `DB.<namespace>.<symbol>`. The namespace is the
//! dataset's, from [`DATASETS`] (`EQUSM` for `EQUS.MINI`); the symbol is the
//! raw symbol uppercased, keeping only ASCII letters and digits: `SPY` is
//! `SPY`, `BRK.B` is `BRKB`. So `SPY` in `EQUS.MINI` is `DB.EQUSM.SPY`. A test
//! pins the name of every market recorded.
//!
//! Each dataset records into its own tree, `db/<namespace, lowercase>/events/`
//! ([`archive_namespace_dir`]), one market directory per raw symbol.
//!
//! Unlike the other venues, a definition is not looked up before recording:
//! Databento's only symbol lookup is its keyed historical API. The recorder
//! instead checks every raw symbol against the live session's own symbol
//! mapping, which the gateway sends for each symbol it resolved, and refuses
//! one the gateway could not resolve. See `databento.rs` in `market_data`.
//!
//! Recorders record only the US equity datasets in [`DATASETS`], whose sizes
//! are shares: base units, so a new symbol needs no instrument metadata
//! entry. A futures or options dataset would size in contracts, which replay
//! would need a multiplier for, so a dataset outside the list is refused.

use serde::{Deserialize, Serialize};

/// The instrument ID prefix.
pub const VENUE: &str = "DB";
/// The archive's top-level directory for Databento segments.
pub const ARCHIVE_DIR: &str = "db";
/// The dataset recorders subscribe when `DATABENTO_DATASET` is unset.
pub const DEFAULT_DATASET: &str = "EQUS.MINI";
/// Bumped when [`MarketDefinition`] changes shape.
pub const DEFINITION_SCHEMA_VERSION: u32 = 1;

/// A US equity dataset a recorder may record, and the namespace its markets
/// are named in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dataset {
    /// Databento's dataset ID, `EQUS.MINI`.
    pub name: &'static str,
    /// The instrument ID namespace, `EQUSM`: uppercase letters and digits.
    pub namespace: &'static str,
    /// The publishers whose trades the instrument carries; empty for all.
    /// Every trade is recorded either way, with its `publisherId`: this
    /// only decides which reach the instrument's market data, live and in
    /// replay alike.
    pub trade_publishers: &'static [u16],
}

impl Dataset {
    /// Whether a trade Databento attributes to `publisher_id` is the
    /// instrument's.
    pub fn takes_trade(&self, publisher_id: u16) -> bool {
        self.trade_publishers.is_empty() || self.trade_publishers.contains(&publisher_id)
    }
}

/// Nasdaq's publisher ID within `XNAS.BASIC` (`XNAS_BASIC_XNAS`).
pub const XNAS_BASIC_NASDAQ: u16 = 81;

/// Every dataset a recorder may record. Add one only after checking against
/// Databento's catalogue that it is a US equity dataset, whose sizes are
/// shares, and give it a namespace no other dataset has: a test refuses two.
pub const DATASETS: &[Dataset] = &[
    Dataset {
        name: "EQUS.MINI",
        namespace: "EQUSM",
        trade_publishers: &[],
    },
    // Nasdaq Basic: Nasdaq's own best bid and ask, as `cmbp-1`. Its trades
    // also come from Nasdaq PSX and Texas and the FINRA/Nasdaq TRFs, whose
    // off-exchange prints can land far from the book; the instrument keeps
    // Nasdaq's own (publisher 81), like its quotes.
    Dataset {
        name: "XNAS.BASIC",
        namespace: "XNASB",
        trade_publishers: &[XNAS_BASIC_NASDAQ],
    },
];

/// The dataset named `name`, if a recorder may record it.
pub fn dataset(name: &str) -> Option<&'static Dataset> {
    DATASETS.iter().find(|dataset| dataset.name == name)
}

/// The dataset whose namespace is `namespace`.
pub fn dataset_for_namespace(namespace: &str) -> Option<&'static Dataset> {
    DATASETS
        .iter()
        .find(|dataset| dataset.namespace == namespace)
}

/// The namespace in a Databento instrument ID: `EQUSM` for `DB.EQUSM.SPY`.
/// `None` for an ID outside the venue or without a namespace.
pub fn instrument_namespace(instrument: &str) -> Option<&str> {
    let rest = instrument.strip_prefix(VENUE)?.strip_prefix('.')?;
    let (namespace, symbol) = rest.split_once('.')?;
    (!namespace.is_empty() && !symbol.is_empty()).then_some(namespace)
}

/// The directory under [`ARCHIVE_DIR`] holding `dataset`'s streams: its
/// namespace, lowercase, as every archive directory is.
pub fn archive_namespace_dir(dataset: &Dataset) -> String {
    dataset.namespace.to_ascii_lowercase()
}

/// What reading one Databento symbol's recording needs. Recorders write it
/// into each segment's header. Prices are recorded as Databento decodes them,
/// in US dollars per share, and sizes in shares.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketDefinition {
    pub schema_version: u32,
    /// `DB.<namespace>.<symbol>`.
    pub instrument: String,
    /// The symbol subscribed with `stype_in` `raw_symbol`, `SPY`.
    pub raw_symbol: String,
    /// The dataset it was recorded from, `EQUS.MINI`.
    pub dataset: String,
    /// Always `equity`: see [`DATASETS`].
    pub kind: String,
    /// The share, as the raw symbol names it, and its quote currency, `USD`.
    pub base: String,
    pub quote: String,
}

impl MarketDefinition {
    /// The part of the instrument ID after the first dot, namespace
    /// included: `EQUSM.SPY`.
    pub fn symbol(&self) -> &str {
        crate::market_rest::instrument_symbol(&self.instrument)
    }
}

/// The definitions of `raw_symbols` in `dataset`, in order. Refuses a
/// dataset outside [`DATASETS`] and two symbols given one name.
pub fn define(raw_symbols: &[String], dataset: &str) -> Result<Vec<MarketDefinition>, String> {
    let Some(found) = self::dataset(dataset) else {
        return Err(format!(
            "Databento dataset {dataset} is not a US equity dataset the recorder records: \
             one of {}",
            DATASETS
                .iter()
                .map(|dataset| dataset.name)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    };
    let mut names = crate::market_rest::DistinctNames::new("Databento symbols");
    raw_symbols
        .iter()
        .map(|raw_symbol| {
            let symbol = crate::market_rest::symbol_part("Databento", raw_symbol)?;
            let instrument = format!("{VENUE}.{}.{symbol}", found.namespace);
            names.insert(&instrument, raw_symbol)?;
            Ok(MarketDefinition {
                schema_version: DEFINITION_SCHEMA_VERSION,
                instrument,
                raw_symbol: raw_symbol.clone(),
                dataset: found.name.to_owned(),
                kind: "equity".to_owned(),
                base: raw_symbol.clone(),
                quote: "USD".to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instruments(raw_symbols: &[&str], dataset: &str) -> Result<Vec<String>, String> {
        let raw: Vec<String> = raw_symbols.iter().map(|s| (*s).to_owned()).collect();
        Ok(define(&raw, dataset)?
            .into_iter()
            .map(|definition| definition.instrument)
            .collect())
    }

    /// Every market recorded keeps its name. All were recorded from
    /// `EQUS.MINI`, first as `DATABENTO.<symbol>`; the archive was rewritten
    /// to these names (`scripts/market_data/rename_databento_archive.py`).
    #[test]
    fn recorded_markets_keep_their_names() {
        for (raw_symbol, instrument) in [
            ("SPY", "DB.EQUSM.SPY"),
            ("QQQ", "DB.EQUSM.QQQ"),
            ("EWY", "DB.EQUSM.EWY"),
            ("SMH", "DB.EQUSM.SMH"),
            ("SGOV", "DB.EQUSM.SGOV"),
            ("NVDA", "DB.EQUSM.NVDA"),
            ("TSLA", "DB.EQUSM.TSLA"),
            ("ANT", "DB.EQUSM.ANT"),
        ] {
            assert_eq!(
                instruments(&[raw_symbol], "EQUS.MINI").unwrap(),
                vec![instrument.to_owned()],
                "{raw_symbol}"
            );
        }
    }

    #[test]
    fn each_dataset_has_its_own_namespace() {
        let mut namespaces = std::collections::BTreeSet::new();
        for dataset in DATASETS {
            assert!(
                crate::market_rest::is_symbol(dataset.namespace),
                "{}",
                dataset.namespace
            );
            assert!(
                namespaces.insert(dataset.namespace),
                "two datasets share namespace {}",
                dataset.namespace
            );
        }
        assert_eq!(
            DATASETS
                .iter()
                .map(|dataset| (dataset.name, dataset.namespace))
                .collect::<Vec<_>>(),
            vec![("EQUS.MINI", "EQUSM"), ("XNAS.BASIC", "XNASB")]
        );
    }

    #[test]
    fn a_definition_records_the_symbol_and_dataset() {
        let definition = define(&["BRK.B".to_owned()], "EQUS.MINI")
            .unwrap()
            .remove(0);
        assert_eq!(
            definition,
            MarketDefinition {
                schema_version: 1,
                instrument: "DB.EQUSM.BRKB".to_owned(),
                raw_symbol: "BRK.B".to_owned(),
                dataset: "EQUS.MINI".to_owned(),
                kind: "equity".to_owned(),
                base: "BRK.B".to_owned(),
                quote: "USD".to_owned(),
            }
        );
        assert_eq!(definition.symbol(), "EQUSM.BRKB");
    }

    #[test]
    fn nasdaq_basic_takes_only_nasdaqs_own_trades() {
        let xnas_basic = dataset("XNAS.BASIC").unwrap();
        assert!(xnas_basic.takes_trade(81));
        for off_nasdaq in [82, 83, 88, 89] {
            assert!(!xnas_basic.takes_trade(off_nasdaq), "{off_nasdaq}");
        }
        assert!(dataset("EQUS.MINI").unwrap().takes_trade(95));
    }

    #[test]
    fn a_symbol_in_two_datasets_is_two_instruments() {
        assert_eq!(
            instruments(&["ANT"], "XNAS.BASIC").unwrap(),
            vec!["DB.XNASB.ANT".to_owned()]
        );
        assert_eq!(
            dataset_for_namespace("XNASB").map(archive_namespace_dir),
            Some("xnasb".to_owned())
        );
    }

    #[test]
    fn an_instrument_names_its_namespace() {
        assert_eq!(instrument_namespace("DB.EQUSM.SPY"), Some("EQUSM"));
        assert_eq!(instrument_namespace("DB.SPY"), None);
        assert_eq!(instrument_namespace("DBX.EQUSM.SPY"), None);
        assert_eq!(instrument_namespace("COINBASE.BTCUSD"), None);
        assert_eq!(
            dataset_for_namespace("EQUSM").map(archive_namespace_dir),
            Some("equsm".to_owned())
        );
    }

    #[test]
    fn two_symbols_given_one_name_are_refused() {
        let error = instruments(&["BRK.B", "BRKB"], "EQUS.MINI").unwrap_err();
        assert!(error.contains("would both be DB.EQUSM.BRKB"), "{error}");
        assert!(instruments(&["."], "EQUS.MINI").is_err());
    }

    /// A futures dataset sizes in contracts, which replay has no multiplier
    /// for.
    #[test]
    fn a_dataset_outside_the_equity_datasets_is_refused() {
        let error = define(&["ESZ5".to_owned()], "GLBX.MDP3").unwrap_err();
        assert!(error.contains("not a US equity dataset"), "{error}");
    }
}
