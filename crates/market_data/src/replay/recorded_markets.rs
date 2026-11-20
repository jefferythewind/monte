//! Find a market's partition from the definitions recorders write into their
//! segments.
//!
//! A recorder that resolves its own markets writes each market's definition
//! into every segment's header as JSON under [`MARKET_DEFINITION_KEY`]. Every
//! definition has an `instrument` field holding the instrument ID; the rest
//! is the venue's. Replay uses it to find the partition for an instrument no
//! checked-in config lists, so a market any installation recorded replays
//! without a commit. See `docs/architecture/market-definitions.md`.

use serde::de::DeserializeOwned;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// The segment header key holding a market's definition.
pub(crate) const MARKET_DEFINITION_KEY: &str = "market_definition";

/// The partition directory under `stream_root` whose newest segment's
/// definition names `instrument`, and that definition. `stream_root` holds one
/// directory per market, each a `YYYY/MM/DD/START_STOP.avro` tree.
pub(crate) fn recorded_partition<D: DeserializeOwned>(
    stream_root: &Path,
    instrument: &str,
) -> Option<(String, D)> {
    fs::read_dir(stream_root)
        .ok()?
        .flatten()
        .find_map(|partition| {
            let raw = definition_json(&newest_avro_file(&partition.path())?)?;
            let names: serde_json::Value = serde_json::from_slice(&raw).ok()?;
            if names.get("instrument")?.as_str()? != instrument {
                return None;
            }
            let definition = serde_json::from_slice(&raw).ok()?;
            Some((
                partition.file_name().to_string_lossy().into_owned(),
                definition,
            ))
        })
}

/// The newest segment under `dir`. Newest, because a partition's older
/// segments may predate the definition header.
pub(crate) fn newest_avro_file(dir: &Path) -> Option<PathBuf> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    entries.into_iter().rev().find_map(|path| {
        if path.is_dir() {
            newest_avro_file(&path)
        } else {
            (path
                .extension()
                .is_some_and(|extension| extension == "avro"))
            .then_some(path)
        }
    })
}

/// The raw definition in the header of the segment at `path`, if any.
pub(crate) fn definition_json(path: &Path) -> Option<Vec<u8>> {
    let reader = apache_avro::Reader::new(fs::File::open(path).ok()?).ok()?;
    reader.user_metadata().get(MARKET_DEFINITION_KEY).cloned()
}
