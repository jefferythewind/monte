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
use monte_core::build_info::{ExtensionBuildInfo, startup_line_with_extension};
use monte_signals::SignalRegistry;
use run::HistoricalSignalSamplingRun;
use std::{
    fs,
    fs::File,
    io::{BufWriter, Write as _},
};
use trace::HistoricalSignalTraceRun;

const CSV_WRITE_BUFFER_BYTES: usize = 1024 * 1024;

/// Short git commit hash (with `-dirty` suffix if workspace sources differ
/// from `HEAD`, or `unknown` outside a git checkout) of the `monte` repository
/// that `monte-signal-sampling` was built from.
pub const MONTE_GIT_COMMIT: &str = env!("MONTE_GIT_COMMIT");

/// Run the `signal_sampling` CLI using the provided [`SignalRegistry`].
///
/// The spec is validated against `registry.validation_registry()`, so any
/// custom signal types registered on `registry` are accepted alongside the
/// built-in signals.
pub fn run_cli(args: impl IntoIterator<Item = String>, registry: &SignalRegistry) -> Result<()> {
    run_cli_inner(args, registry, None)
}

/// Run the `signal_sampling` CLI with downstream extension build metadata,
/// included in the startup version line logged to stderr.
pub fn run_cli_with_extension(
    args: impl IntoIterator<Item = String>,
    registry: &SignalRegistry,
    extension: ExtensionBuildInfo<'_>,
) -> Result<()> {
    run_cli_inner(args, registry, Some(extension))
}

fn run_cli_inner(
    args: impl IntoIterator<Item = String>,
    registry: &SignalRegistry,
    extension: Option<ExtensionBuildInfo<'_>>,
) -> Result<()> {
    dotenvy::dotenv().ok();

    let args = Args::parse(args.into_iter())?;
    eprintln!(
        "{}",
        startup_line_with_extension("signal_sampling", env!("MONTE_GIT_COMMIT"), extension)
    );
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
