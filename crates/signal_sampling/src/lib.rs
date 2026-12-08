//! Library entrypoint for the `signal_sampling` CLI.
//!
//! Downstream crates with custom signals can register them on a
//! [`SignalRegistry`] and call [`run_cli`] from a thin binary wrapper.

mod cli;
mod formatting;
mod lookaheads;
mod process;
mod profile;
mod run;
mod samplers;
mod trace;
mod util;

use anyhow::{Context, Result};
use cli::{Args, create_output_parent, resolve_output_path};
use monte_config::SignalSamplingConfig;
use monte_signals::SignalRegistry;
use run::HistoricalSignalSamplingRun;
use std::{
    fs,
    fs::File,
    io::{BufWriter, Write as _},
};
use trace::HistoricalSignalTraceRun;

const CSV_WRITE_BUFFER_BYTES: usize = 1024 * 1024;

/// Run the `signal_sampling` CLI using the provided [`SignalRegistry`].
///
/// The spec is validated against `registry.validation_registry()`, so any
/// custom signal types registered on `registry` are accepted alongside the
/// built-in signals.
pub fn run_cli(args: impl IntoIterator<Item = String>, registry: &SignalRegistry) -> Result<()> {
    dotenvy::dotenv().ok();

    let args = Args::parse(args.into_iter())?;
    let spec_json = args.read_spec()?;
    let validation = registry.validation_registry();
    let config = SignalSamplingConfig::from_json_with_registry(&spec_json, &validation)?;
    let output_path = resolve_output_path(args.output_path, &config)?;
    create_output_parent(&output_path)?;

    if args.trace_json {
        let mut run = HistoricalSignalTraceRun::new_with_registry(
            config,
            args.market_data_root,
            args.viewer_instruments,
            registry,
        )?;
        let output = run.run_json(args.book_depth, args.viewer_instrument_depths)?;
        fs::write(&output_path, output)
            .with_context(|| format!("failed to write {}", output_path.display()))?;
    } else {
        let mut run =
            HistoricalSignalSamplingRun::new_with_registry(config, args.market_data_root, registry)?;
        let file = File::create(&output_path)
            .with_context(|| format!("failed to create {}", output_path.display()))?;
        let mut writer = BufWriter::with_capacity(CSV_WRITE_BUFFER_BYTES, file);
        run.write_csv(&mut writer)?;
        writer
            .flush()
            .with_context(|| format!("failed to write {}", output_path.display()))?;
        #[cfg(feature = "profiling")]
        if let Some(summary) = run.profiling_summary() {
            eprintln!("{summary}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
