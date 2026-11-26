use algo_mm_config::{RuntimeConfig, VenueConfig};
use algo_mm_core::{ActionLifecycleTimestamps, InstrumentId, InternalOrderId, VenueOrderId};
use algo_mm_engine::{
    ClockTick, EventLoopClockConfig, EventLoopHandler, MarketDataEngine, MarketDataPacket,
    SourceExchange, VenueEventLoop,
};
use algo_mm_execution::live_wake::{self, LiveWake};
use algo_mm_execution::{
    BatchSendError, CancelOrderRequest, ExecutionError, ExecutionVenue, OrderEvent, OrderManager,
    OrderRequest, RejectReason, SubmitOrderRequest, TimedActionLifecycle, TimedOrderEvent,
    split_replaces,
};
use algo_mm_market_data::live_consume::{
    DEFAULT_CHANNEL, EnvelopeMeta, NatsClient, NatsMessage, ParsedEnvelope, live_channels,
    market_data_subject_for_instrument, parse_market_data_envelope, subject_matches,
};
use algo_mm_market_data::live_publish::nats_addr_from_url;
use algo_mm_market_data::nats_auth::redact_nats_url;
use algo_mm_post_trade::{ActionRecord, ActionTriggerType, ActionType};
use algo_mm_runtime::{
    DEFAULT_OUTPUT_ROOT, RunOutput, RuntimeBuildError, RuntimePostTradeSink,
    build_guarded_kuru_runner_with_prod_strategy_id, build_kuru_market,
    build_strategy_engine_with_prod_strategy_id, kuru2_account_id, open_post_trade_sink,
    process_kuru_market_data_order_fills,
};
use algo_mm_signals::SignalRegistry;
use algo_mm_strategy::{
    StrategyEngine, StrategyEngineCycle, StrategyEngineOrderEventCycle, StrategyMetrics,
    StrategyMode, StrategyRunner, StrategyRunnerError,
};
use algo_mm_venues::kuru::v2::{
    Kuru2Gas, Kuru2OrderEntry, cancel_kuru2_resting_at_startup, connect_kuru2_order_entry,
    fetch_kuru2_params,
};
use algo_mm_venues::kuru::{
    GuardedKuruExecutionClient, KuruAsyncExecutionClient, KuruCancelOrderRequest, KuruClientError,
    KuruExecutionClient, KuruExecutionVenue, KuruIocOrderRequest, KuruLimitOrderRequest,
    KuruMarket, KuruOrderBookParams, KuruOrderEvent, KuruRpcTransactionClient,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::env;
use std::ffi::c_void;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[path = "algo_mm_bot/envelope_timing.rs"]
mod envelope_timing;
#[path = "algo_mm_bot/feed_sequences.rs"]
mod feed_sequences;
#[path = "algo_mm_bot/feed_silence.rs"]
mod feed_silence;
#[path = "algo_mm_bot/kuru_live.rs"]
mod kuru_live;
#[path = "algo_mm_bot/live.rs"]
mod live;
#[path = "algo_mm_bot/strategy_control.rs"]
mod strategy_control;
#[path = "algo_mm_bot/worker_live.rs"]
mod worker_live;

use feed_sequences::{
    FeedSequences, is_unexpected_snapshot, report_feed_errors, without_seeded_recorder_snapshots,
};
#[cfg(test)]
use feed_sequences::{MINUTE_BOOK_RESEED_TIMEOUT_NS, SESSION_RESEED_TIMEOUT_NS};
use feed_silence::FeedSilence;
#[cfg(test)]
use kuru_live::KuruLiveSafetyVenue;
use kuru_live::kuru2_live_runtime;
use live::run_live;
#[cfg(test)]
use live::{CancelRejectPolicy, live_error_after_shutdown_result};
use worker_live::worker_live_runtime;

const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(250);
const STRATEGY_STATUS_INTERVAL: Duration = Duration::from_millis(250);
const LIVE_NATS_POLL_TIMEOUT: Duration = Duration::from_millis(100);
/// The shortest wait the live loop asks of the NATS socket: a read timeout
/// cannot be zero, and the kernel rounds a short one up to its tick anyway.
const MIN_LIVE_NATS_POLL_TIMEOUT: Duration = Duration::from_millis(1);
const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn signal(signum: i32, handler: extern "C" fn(i32)) -> *mut c_void;
}

extern "C" fn handle_shutdown_signal(_signal: i32) {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

fn install_shutdown_signal_handlers() {
    SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
    unsafe {
        signal(SIGINT, handle_shutdown_signal);
        signal(SIGTERM, handle_shutdown_signal);
    }
}

fn shutdown_requested() -> bool {
    SHUTDOWN_REQUESTED.load(Ordering::SeqCst)
}

fn main() -> ExitCode {
    match run(env::args().skip(1)) {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: impl IntoIterator<Item = String>) -> Result<String, CliError> {
    let args = CliArgs::parse(args)?;
    if let Some(path) = &args.secrets_env_path {
        load_secrets_env(path)?;
    }
    let config = read_config(&args.config_path, &args.strategy_path)?;
    if config.strategy.names_removed_starting_position() {
        eprintln!(
            "warning: the strategy config still names starting_position or starting_positions; \
             delete it. A live run starts from the account, and a simulation sets \
             starting_positions in its spec"
        );
    }

    match args.mode {
        CliMode::ValidateOnly => Ok(format!(
            "valid runtime config: {}",
            args.config_path.to_string_lossy()
        )),
        // A dry run only assembles the strategy, so it writes no files.
        CliMode::DryRun => {
            let sink = algo_mm_post_trade::InMemoryPostTradeSink::new();
            match &config.venue {
                // KURU2's market, account, and slots are read from chain, which
                // a dry run does not need.
                VenueConfig::Kuru2(_) => {
                    let _runner = build_guarded_kuru_runner_with_prod_strategy_id(
                        &config,
                        NoopKuruClient,
                        sink,
                        &SignalRegistry::with_builtins(),
                        args.prod_strategy_id,
                    )?;
                }
                // Assembling the venue means startup checks against the venue,
                // which a dry run must not need; build the strategy engine only.
                VenueConfig::Crystal(_) | VenueConfig::Perpl(_) | VenueConfig::HelloTrade(_) => {
                    let _engine = build_strategy_engine_with_prod_strategy_id(
                        &config,
                        &SignalRegistry::with_builtins(),
                        args.prod_strategy_id,
                    )?;
                }
            }
            Ok(format!(
                "dry-run runtime assembled: {}",
                args.config_path.to_string_lossy()
            ))
        }
        CliMode::ShadowLive(settings) => run_shadow_live(
            &config,
            &args.config_path,
            args.prod_strategy_id,
            settings,
            run_output(&config, args.output_dir.as_deref())?,
        ),
        // The config names the venue, so it alone picks order entry and fill
        // handling; the command line only says "trade".
        CliMode::Live(settings) => match &config.venue {
            VenueConfig::Kuru2(_) => run_live(
                &config,
                &args.config_path,
                args.prod_strategy_id,
                settings,
                run_output(&config, args.output_dir.as_deref())?,
                |sink| kuru2_live_runtime(&config, sink, args.prod_strategy_id),
            ),
            VenueConfig::Crystal(_) | VenueConfig::Perpl(_) | VenueConfig::HelloTrade(_) => {
                run_live(
                    &config,
                    &args.config_path,
                    args.prod_strategy_id,
                    settings,
                    run_output(&config, args.output_dir.as_deref())?,
                    |sink| worker_live_runtime(&config, sink, args.prod_strategy_id),
                )
            }
        },
    }
}

fn load_secrets_env(path: &PathBuf) -> Result<(), CliError> {
    dotenvy::from_path_override(path)?;
    Ok(())
}

fn read_config(path: &PathBuf, strategy_path: &PathBuf) -> Result<RuntimeConfig, CliError> {
    let input = fs::read_to_string(path)?;
    let input = inject_runtime_strategy(&input, strategy_path)?;
    Ok(RuntimeConfig::from_json(&input)?)
}

fn inject_runtime_strategy(input: &str, strategy_path: &PathBuf) -> Result<String, CliError> {
    let mut value =
        serde_json::from_str::<Value>(input).map_err(algo_mm_config::ConfigError::from)?;
    let Some(object) = value.as_object_mut() else {
        return Ok(input.to_owned());
    };
    if object.contains_key("strategy") {
        return Err(CliError::Usage(
            "runtime config files must not embed strategy; pass the strategy JSON with --strategy"
                .to_owned(),
        ));
    }
    if object.contains_key("strategy_path") {
        return Err(CliError::Usage(
            "runtime config files must not contain strategy_path; pass the strategy JSON with --strategy"
                .to_owned(),
        ));
    }
    let strategy_input = fs::read_to_string(strategy_path)?;
    let strategy = serde_json::from_str::<Value>(&strategy_input)
        .map_err(algo_mm_config::ConfigError::from)?;
    object.insert("strategy".to_owned(), strategy);
    serde_json::to_string(&value)
        .map_err(algo_mm_config::ConfigError::from)
        .map_err(Into::into)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CliArgs {
    config_path: PathBuf,
    strategy_path: PathBuf,
    secrets_env_path: Option<PathBuf>,
    /// `--output-dir`: where a live or shadow run writes its files. Unset means
    /// `/data/post_trade/<strategy name>`.
    output_dir: Option<PathBuf>,
    mode: CliMode,
    prod_strategy_id: u64,
}

impl CliArgs {
    fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, CliError> {
        let mut config_path = None;
        let mut strategy_path = None;
        let mut secrets_env_path = None;
        let mut output_dir = None;
        let mut mode = None;
        let mut prod_strategy_id = 0;
        let mut nats_label = env::var("NATS_URL")
            .or_else(|_| env::var("NATS_ADDR"))
            .unwrap_or_else(|_| "nats://127.0.0.1:4222".to_owned());
        let mut subjects = Vec::new();
        let mut max_messages = None;
        let mut status_every_messages = 1_000;
        let mut strategy_status_subject = None;
        let mut strategy_control_subject = None;
        let mut initial_strategy_mode = Some(StrategyMode::Stopped);
        let mut busy_poll = false;
        let mut pin_cpu = None;
        let mut args = args.into_iter();

        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--config" => {
                    let Some(path) = args.next() else {
                        return Err(CliError::Usage("--config requires a path".to_owned()));
                    };
                    config_path = Some(PathBuf::from(path));
                }
                "--strategy" | "--strategy-json" => {
                    strategy_path = Some(PathBuf::from(next_cli_value(&mut args, arg.as_str())?));
                }
                "--secrets-env" | "--env-file" => {
                    let Some(path) = args.next() else {
                        return Err(CliError::Usage(format!("{arg} requires a path")));
                    };
                    secrets_env_path = Some(PathBuf::from(path));
                }
                "--prod-strategy-id" => {
                    let Some(value) = args.next() else {
                        return Err(CliError::Usage(
                            "--prod-strategy-id requires an unsigned integer".to_owned(),
                        ));
                    };
                    prod_strategy_id = value.parse::<u64>().map_err(|_| {
                        CliError::Usage(
                            "--prod-strategy-id requires an unsigned integer".to_owned(),
                        )
                    })?;
                }
                "--nats-url" | "--nats-addr" => {
                    let Some(value) = args.next() else {
                        return Err(CliError::Usage(format!(
                            "{arg} requires a URL or host:port"
                        )));
                    };
                    nats_label = value;
                }
                "--subject" => {
                    let Some(value) = args.next() else {
                        return Err(CliError::Usage("--subject requires a subject".to_owned()));
                    };
                    subjects.push(value);
                }
                "--clear-subjects" => subjects.clear(),
                "--max-messages" => {
                    let Some(value) = args.next() else {
                        return Err(CliError::Usage(
                            "--max-messages requires an unsigned integer".to_owned(),
                        ));
                    };
                    max_messages = Some(value.parse::<u64>().map_err(|_| {
                        CliError::Usage("--max-messages requires an unsigned integer".to_owned())
                    })?);
                }
                "--status-every-messages" => {
                    let Some(value) = args.next() else {
                        return Err(CliError::Usage(
                            "--status-every-messages requires an unsigned integer".to_owned(),
                        ));
                    };
                    status_every_messages = value.parse::<u64>().map_err(|_| {
                        CliError::Usage(
                            "--status-every-messages requires an unsigned integer".to_owned(),
                        )
                    })?;
                }
                "--strategy-status-subject" => {
                    strategy_status_subject =
                        Some(next_cli_value(&mut args, "--strategy-status-subject")?);
                }
                "--strategy-control-subject" => {
                    strategy_control_subject =
                        Some(next_cli_value(&mut args, "--strategy-control-subject")?);
                }
                "--output-dir" => {
                    output_dir = Some(PathBuf::from(next_cli_value(&mut args, "--output-dir")?));
                }
                "--strategy-log-dir" => {
                    return Err(CliError::Usage(
                        "--strategy-log-dir was removed; the strategy log goes to --output-dir \
                         with the run's other files"
                            .to_owned(),
                    ));
                }
                "--start-running" => {
                    return Err(CliError::Usage(
                        "--start-running was removed; use --initial-strategy-mode normal"
                            .to_owned(),
                    ));
                }
                "--initial-strategy-mode" => {
                    let value = next_cli_value(&mut args, "--initial-strategy-mode")?;
                    initial_strategy_mode = Some(parse_initial_strategy_mode(&value)?);
                }
                "--busy-poll" => busy_poll = true,
                "--pin-cpu" => {
                    let value = next_cli_value(&mut args, "--pin-cpu")?;
                    pin_cpu = Some(value.parse::<usize>().map_err(|_| {
                        CliError::Usage("--pin-cpu requires a CPU number".to_owned())
                    })?);
                }
                "--validate-only" => set_mode(&mut mode, CliMode::ValidateOnly)?,
                "--dry-run" => set_mode(&mut mode, CliMode::DryRun)?,
                "--shadow-live" => set_mode(
                    &mut mode,
                    CliMode::ShadowLive(ShadowLiveSettings::default()),
                )?,
                "--live" => set_mode(&mut mode, CliMode::Live(ShadowLiveSettings::default()))?,
                "--kuru-live" | "--crystal-live" => {
                    return Err(CliError::Usage(format!(
                        "{arg} was removed; use --live, which trades the venue the runtime config names"
                    )));
                }
                "--help" | "-h" => return Err(CliError::Usage(usage().to_owned())),
                unknown => {
                    return Err(CliError::Usage(format!(
                        "unknown argument {unknown}\n{}",
                        usage()
                    )));
                }
            }
        }

        if matches!(mode, Some(CliMode::ShadowLive(_) | CliMode::Live(_))) {
            // The label is printed; the address keeps the credentials.
            let nats_addr = nats_addr_from_url(&nats_label).map_err(|error| {
                CliError::Usage(format!(
                    "invalid NATS address {}: {error}",
                    redact_nats_url(&nats_label)
                ))
            })?;
            let nats_label = redact_nats_url(&nats_label);
            let settings = ShadowLiveSettings {
                nats_label,
                nats_addr,
                subjects,
                max_messages,
                status_every_messages,
                strategy_status_subject,
                strategy_control_subject,
                initial_strategy_mode,
                busy_poll,
                pin_cpu,
            };
            mode = Some(match mode {
                Some(CliMode::ShadowLive(_)) => CliMode::ShadowLive(settings),
                Some(CliMode::Live(_)) => CliMode::Live(settings),
                other => other.expect("live mode checked above"),
            });
        }

        Ok(Self {
            config_path: config_path
                .ok_or_else(|| CliError::Usage(format!("missing --config <PATH>\n{}", usage())))?,
            strategy_path: strategy_path.ok_or_else(|| {
                CliError::Usage(format!("missing --strategy <PATH>\n{}", usage()))
            })?,
            secrets_env_path,
            output_dir,
            mode: mode.ok_or_else(|| {
                CliError::Usage(format!(
                    "choose exactly one mode: --validate-only, --dry-run, --shadow-live, or --live\n{}",
                    usage()
                ))
            })?,
            prod_strategy_id,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CliMode {
    ValidateOnly,
    DryRun,
    ShadowLive(ShadowLiveSettings),
    Live(ShadowLiveSettings),
}

/// `Debug` is written out to redact `nats_addr`, which carries the NATS
/// credentials.
#[derive(Clone, Default, PartialEq, Eq)]
struct ShadowLiveSettings {
    nats_label: String,
    nats_addr: String,
    subjects: Vec<String>,
    max_messages: Option<u64>,
    status_every_messages: u64,
    strategy_status_subject: Option<String>,
    strategy_control_subject: Option<String>,
    initial_strategy_mode: Option<StrategyMode>,
    /// `--busy-poll`: wait for market data by spinning on the socket instead
    /// of sleeping in the kernel. Costs a whole core.
    busy_poll: bool,
    /// `--pin-cpu`: the CPU the loop's thread runs on.
    pin_cpu: Option<usize>,
}

impl fmt::Debug for ShadowLiveSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ShadowLiveSettings")
            .field("nats_label", &self.nats_label)
            .field("nats_addr", &redact_nats_url(&self.nats_addr))
            .field("subjects", &self.subjects)
            .field("max_messages", &self.max_messages)
            .field("status_every_messages", &self.status_every_messages)
            .field("strategy_status_subject", &self.strategy_status_subject)
            .field("strategy_control_subject", &self.strategy_control_subject)
            .field("initial_strategy_mode", &self.initial_strategy_mode)
            .field("busy_poll", &self.busy_poll)
            .field("pin_cpu", &self.pin_cpu)
            .finish()
    }
}

fn set_mode(mode: &mut Option<CliMode>, next: CliMode) -> Result<(), CliError> {
    if mode.replace(next).is_some() {
        return Err(CliError::Usage(
            "choose only one mode: --validate-only, --dry-run, --shadow-live, or --live".to_owned(),
        ));
    }
    Ok(())
}

fn next_cli_value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, CliError> {
    args.next()
        .ok_or_else(|| CliError::Usage(format!("{flag} requires a value")))
}

fn parse_initial_strategy_mode(value: &str) -> Result<StrategyMode, CliError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "normal" => Ok(StrategyMode::Normal),
        "reduceposition" | "reduce_position" | "reduce-position" => {
            Ok(StrategyMode::ReducePosition)
        }
        "stopped" => Ok(StrategyMode::Stopped),
        _ => Err(CliError::Usage(format!(
            "--initial-strategy-mode must be Normal, ReducePosition, or Stopped; got {value}"
        ))),
    }
}

fn usage() -> &'static str {
    "usage: algo_mm_bot --config <RUNTIME_JSON> --strategy <STRATEGY_JSON> [--secrets-env PATH] [--prod-strategy-id ID] (--validate-only | --dry-run | --shadow-live | --live [--nats-url URL] [--subject SUBJECT]... [--max-messages N] [--initial-strategy-mode MODE] [--strategy-status-subject SUBJECT] [--strategy-control-subject SUBJECT] [--output-dir DIR] [--busy-poll] [--pin-cpu CPU])"
}

#[derive(Debug)]
enum CliError {
    Usage(String),
    Io(std::io::Error),
    Config(algo_mm_config::ConfigError),
    Dotenv(dotenvy::Error),
    Build(RuntimeBuildError),
    KuruClient(KuruClientError),
    Shadow(String),
    Live(String),
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message) => message.fmt(f),
            Self::Io(error) => error.fmt(f),
            Self::Config(error) => error.fmt(f),
            Self::Dotenv(error) => error.fmt(f),
            Self::Build(error) => error.fmt(f),
            Self::KuruClient(error) => error.fmt(f),
            Self::Shadow(message) => message.fmt(f),
            Self::Live(message) => message.fmt(f),
        }
    }
}

impl From<std::io::Error> for CliError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<algo_mm_config::ConfigError> for CliError {
    fn from(error: algo_mm_config::ConfigError) -> Self {
        Self::Config(error)
    }
}

impl From<dotenvy::Error> for CliError {
    fn from(error: dotenvy::Error) -> Self {
        Self::Dotenv(error)
    }
}

impl From<RuntimeBuildError> for CliError {
    fn from(error: RuntimeBuildError) -> Self {
        Self::Build(error)
    }
}

impl From<KuruClientError> for CliError {
    fn from(error: KuruClientError) -> Self {
        Self::KuruClient(error)
    }
}

fn run_shadow_live(
    config: &RuntimeConfig,
    config_path: &PathBuf,
    prod_strategy_id: u64,
    settings: ShadowLiveSettings,
    output: RunOutput,
) -> Result<String, CliError> {
    let sink = open_post_trade_sink(config, &output)?;
    let subjects = shadow_subjects(config, &settings.subjects)?;
    let mut runtime = ShadowRuntime::from_config(config, sink, prod_strategy_id)?;
    runtime.apply_initial_mode(settings.initial_strategy_mode);

    if settings.max_messages == Some(0) {
        return Ok(format!(
            "shadow-live runtime assembled: {} subjects={}",
            config_path.to_string_lossy(),
            subjects.join(",")
        ));
    }

    let startup_line = algo_mm_core::startup_line!();
    println!("{startup_line}");
    println!(
        "shadow-live connecting to {} subscribed to {}",
        settings.nats_label,
        subjects.join(",")
    );
    let mut client = NatsClient::connect(&settings.nats_addr, "algo-mm-shadow-bot", &subjects)
        .map_err(|error| CliError::Shadow(format!("{error:#}")))?;
    let mut stats = ShadowLiveStats::default();
    let comms = start_strategy_comms(config, prod_strategy_id, &settings, &output)?;
    runtime.strategy_log.attach(&comms);
    runtime
        .strategy_log
        .info(now_timestamp_ns(), format!("started {startup_line}"));
    runtime.publish_status_force(&comms, now_timestamp_ns());

    // However the loop ends, the strategy log's tail is only worth having if it
    // goes out before the process does.
    pin_loop_thread(settings.pin_cpu)?;
    let result = run_shadow_live_loop(&mut runtime, &comms, &mut client, &settings, &mut stats);
    runtime.strategy_log.flush();
    result
}

fn run_shadow_live_loop(
    runtime: &mut ShadowRuntime,
    comms: &strategy_control::StrategyComms,
    client: &mut NatsClient,
    settings: &ShadowLiveSettings,
    stats: &mut ShadowLiveStats,
) -> Result<String, CliError> {
    loop {
        drain_shadow_controls(runtime, comms, stats)?;
        runtime.log_mode_changes(now_timestamp_ns());
        if runtime.release_expired_feed_holds(now_timestamp_ns()) {
            runtime.publish_status_if_due(comms, now_timestamp_ns());
        }
        // A timed event that has come due runs only once no packet is
        // waiting: packets always go first.
        let now = now_timestamp_ns();
        if live_event_due(runtime.next_timed_event_ns(), now)
            && !client
                .has_pending_data()
                .map_err(|error| CliError::Shadow(format!("{error:#}")))?
        {
            let cycles = runtime.on_timed_event(now)?;
            stats.busy.ran_clock_event();
            stats.record_market_cycles(&cycles);
            drain_shadow_venue(runtime, stats)?;
            runtime.log_mode_changes(now_timestamp_ns());
            runtime.publish_status_if_due(comms, now_timestamp_ns());
            continue;
        }
        let timeout = live_poll_timeout(runtime.next_wakeup_ns(), now);
        stats.busy.finish(&mut stats.busy_timings);
        let LiveRead::Message(message) = next_live_message(client, timeout, settings.busy_poll)
            .map_err(|error| CliError::Shadow(format!("{error:#}")))?
        else {
            stats.busy.begin(
                Instant::now(),
                envelope_timing::BusyCause::Timeout,
                &mut stats.busy_timings,
            );
            continue;
        };
        let packet_receive_ts = now_timestamp_ns();
        let received_at = Instant::now();
        stats.busy.begin(
            received_at,
            envelope_timing::BusyCause::BadEnvelope,
            &mut stats.busy_timings,
        );
        stats.messages += 1;

        match parse_market_data_envelope(&message.payload) {
            Ok(Some(envelope)) => {
                stats.record_meta(&envelope.meta);
                stats
                    .delivery_timings
                    .record_delivery(envelope.meta.published_ts_ns, packet_receive_ts);
                stats.packets += u64::from(envelope.packet.is_some());
                let instrument = envelope.meta.instrument.clone();
                // Every envelope goes to the runtime, with or without a
                // packet: one that normalizes to nothing still accounts for
                // its publisher sequence, and the cancels a gap forces have
                // to reach the venue like any others.
                let cycles = runtime.on_envelope(envelope, packet_receive_ts)?;
                stats.record_market_cycles(&cycles);
                drain_shadow_venue(runtime, stats)?;
                runtime.log_mode_changes(now_timestamp_ns());
                runtime.publish_status_if_due(comms, now_timestamp_ns());
                stats
                    .envelope_timings
                    .record(received_at.elapsed(), instrument.as_str());
                stats
                    .busy
                    .set_cause(envelope_timing::BusyCause::Envelope(instrument));
            }
            Ok(None) => {
                stats.heartbeats += 1;
                stats.busy.set_cause(envelope_timing::BusyCause::Heartbeat);
            }
            Err(error) => {
                stats.bad_envelopes += 1;
                eprintln!(
                    "failed to parse market data envelope on {}: {error:#}",
                    message.subject
                );
            }
        }

        if settings.status_every_messages > 0
            && stats
                .messages
                .is_multiple_of(settings.status_every_messages)
        {
            println!("{}", stats.status_line(runtime.post_trade_metrics()));
        }

        if settings
            .max_messages
            .is_some_and(|max_messages| stats.messages >= max_messages)
        {
            runtime.publish_status_force(comms, now_timestamp_ns());
            return Ok(stats.status_line(runtime.post_trade_metrics()));
        }
    }
}

fn drain_shadow_venue(
    runtime: &mut ShadowRuntime,
    stats: &mut ShadowLiveStats,
) -> Result<(), CliError> {
    loop {
        let cycles = runtime
            .poll_venue()
            .map_err(|error| CliError::Shadow(format!("{error:?}")))?;
        if cycles.is_empty() {
            return Ok(());
        }
        stats.record_order_event_cycles(&cycles);
    }
}

fn drain_shadow_controls(
    runtime: &mut ShadowRuntime,
    comms: &strategy_control::StrategyComms,
    stats: &mut ShadowLiveStats,
) -> Result<(), CliError> {
    loop {
        let pending = match comms.control_rx.try_recv() {
            Ok(pending) => pending,
            Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(()),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(()),
        };
        let timestamp = now_timestamp_ns();
        let response = match runtime.apply_control_command(pending.command, comms, timestamp) {
            Ok((response, cycle)) => {
                stats.record_market_cycles(std::slice::from_ref(&cycle));
                if let Some(status) = response.status.clone() {
                    publish_status_snapshot(comms, status, &mut runtime.last_status_publish);
                    runtime.status_dirty = false;
                }
                response
            }
            Err(error) => strategy_control::rejected_response(error),
        };
        let _ = pending.response_tx.send(response);
        drain_shadow_venue(runtime, stats)?;
        runtime.publish_status_if_due(comms, now_timestamp_ns());
    }
}

/// Whether a live timed event has come due by `now_ns`.
fn live_event_due(next_event_ns: Option<u64>, now_ns: u64) -> bool {
    next_event_ns.is_some_and(|next_event_ns| next_event_ns <= now_ns)
}

/// How long the live loop waits for a message: until it next has to wake, so
/// a timed event runs on time while the feed is quiet, and never longer than
/// `LIVE_NATS_POLL_TIMEOUT`, so the work between messages keeps running.
fn live_poll_timeout(next_wakeup_ns: Option<u64>, now_ns: u64) -> Duration {
    next_wakeup_ns.map_or(LIVE_NATS_POLL_TIMEOUT, |next_wakeup_ns| {
        Duration::from_nanos(next_wakeup_ns.saturating_sub(now_ns))
            .clamp(MIN_LIVE_NATS_POLL_TIMEOUT, LIVE_NATS_POLL_TIMEOUT)
    })
}

#[cfg(target_os = "linux")]
use algo_mm_market_data::live_consume::Readiness;

/// How long a read waits for a message to start once the socket is readable.
/// The bytes are usually a whole message; when they are a protocol line such
/// as `PING`, the loop goes back to waiting on the venue too rather than
/// sleeping in a read the venue cannot end.
#[cfg(target_os = "linux")]
const MESSAGE_START_WAIT: Duration = Duration::from_millis(1);

/// What a live loop's wait for market data ended with.
#[derive(Debug)]
enum LiveRead {
    Message(NatsMessage),
    /// A venue thread queued something for the loop (see `live_wake`).
    VenueWoke,
    /// `timeout` passed with neither.
    Idle,
}

/// Wait up to `timeout` for the next market data message, or for a venue
/// thread to have something for the loop once the loop has installed
/// `live_wake`: spinning on the socket with `busy_poll`, else sleeping in the
/// kernel on the socket and the wake together.
fn next_live_message(
    client: &mut NatsClient,
    timeout: Duration,
    busy_poll: bool,
) -> anyhow::Result<LiveRead> {
    let wake = live_wake::installed();
    let message = if busy_poll {
        let deadline = Instant::now() + timeout;
        match wake {
            Some(wake) => client.next_message_busy_poll_until(deadline, || wake.is_pending())?,
            None => client.next_message_busy_poll(deadline)?,
        }
    } else {
        match wake {
            #[cfg(target_os = "linux")]
            Some(wake) => match client.wait_readable_or(wake.fd(), timeout)? {
                Readiness::Connection => client.next_message_timeout(MESSAGE_START_WAIT)?,
                Readiness::Other | Readiness::Timeout => None,
            },
            // Elsewhere the wake has no fd to sleep on, so venue events wait
            // for the next message or the timeout, as they always did.
            _ => client.next_message_timeout(timeout)?,
        }
    };
    Ok(match message {
        Some(message) => LiveRead::Message(message),
        None if wake.is_some_and(LiveWake::is_pending) => LiveRead::VenueWoke,
        None => LiveRead::Idle,
    })
}

/// Pin the calling thread, the live loop's, to `cpu`. Threads started
/// before this keep the CPUs they had, so the venue's, control, and
/// post-trade threads do not compete with the loop for its core; a thread
/// the loop starts later inherits the pin.
fn pin_loop_thread(cpu: Option<usize>) -> Result<(), CliError> {
    let Some(cpu) = cpu else {
        return Ok(());
    };
    pin_current_thread(cpu)
        .map_err(|error| CliError::Usage(format!("--pin-cpu {cpu}: {error}")))?;
    println!("live loop pinned to cpu {cpu}");
    Ok(())
}

#[cfg(target_os = "linux")]
fn pin_current_thread(cpu: usize) -> std::io::Result<()> {
    if cpu >= libc::CPU_SETSIZE as usize {
        return Err(std::io::Error::other("CPU number out of range"));
    }
    // SAFETY: `set` is a zeroed `cpu_set_t` that outlives the calls, `cpu` is
    // in range for it, and pid 0 means the calling thread.
    let result = unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(cpu, &mut set);
        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set)
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn pin_current_thread(_cpu: usize) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "CPU pinning is only supported on Linux",
    ))
}

/// The earliest of some times.
fn earliest_ns(times: impl IntoIterator<Item = Option<u64>>) -> Option<u64> {
    times.into_iter().flatten().min()
}

fn now_timestamp_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .min(u128::from(u64::MAX)) as u64
}

fn action_lifecycle_from_envelope(
    meta: &EnvelopeMeta,
    packet_receive_ts: u64,
) -> ActionLifecycleTimestamps {
    ActionLifecycleTimestamps {
        source_event_ts: meta.event_ts_ns,
        feed_receive_ts: meta.received_ts_ns,
        packet_publish_ts: meta.published_ts_ns,
        packet_receive_ts: Some(packet_receive_ts),
        ..ActionLifecycleTimestamps::default()
    }
}

fn strategy_id_for_config(config: &RuntimeConfig) -> Result<String, CliError> {
    config
        .strategy_id
        .as_ref()
        .map(ToString::to_string)
        .ok_or_else(|| CliError::Usage("runtime config is missing strategy_id".to_owned()))
}

/// This run's output: its directory, `--output-dir` or by default
/// `/data/post_trade/<strategy name>`, and its session ID, which names the run
/// in the status payload and prefixes each of its files.
fn run_output(config: &RuntimeConfig, output_dir: Option<&Path>) -> Result<RunOutput, CliError> {
    let strategy_id = strategy_id_for_config(config)?;
    let dir = output_dir.map(Path::to_path_buf).unwrap_or_else(|| {
        Path::new(DEFAULT_OUTPUT_ROOT).join(strategy_control::strategy_name(&strategy_id))
    });
    let output = RunOutput::new(dir, strategy_control::new_strategy_session_id(&strategy_id));
    println!(
        "output dir {} session {}",
        output.dir.display(),
        output.session_id
    );
    Ok(output)
}

fn start_strategy_comms(
    config: &RuntimeConfig,
    prod_strategy_id: u64,
    settings: &ShadowLiveSettings,
    output: &RunOutput,
) -> Result<strategy_control::StrategyComms, CliError> {
    let mut comms = strategy_control::StrategyComms::start(
        settings.nats_addr.clone(),
        strategy_id_for_config(config)?,
        prod_strategy_id,
        output.session_id.clone(),
        settings.strategy_status_subject.clone(),
        settings.strategy_control_subject.clone(),
        output.strategy_log(),
    );
    comms.context.wallet_monitor = algo_mm_runtime::wallet_telemetry::WalletMonitor::start(config);
    Ok(comms)
}

fn next_status_snapshot(
    engine: &StrategyEngine,
    last_metrics: Option<StrategyMetrics>,
    status_sequence: &mut u64,
    comms: &strategy_control::StrategyComms,
    timestamp: u64,
    action_diagnostics: strategy_control::StrategyActionDiagnostics,
    fill_markouts: &strategy_control::FillMarkouts,
) -> strategy_control::StrategyStatusSnapshot {
    *status_sequence = status_sequence.saturating_add(1);
    strategy_control::build_status_snapshot(
        engine,
        &comms.context,
        *status_sequence,
        timestamp,
        last_metrics,
        action_diagnostics,
        fill_markouts,
    )
}

fn publish_status_snapshot(
    comms: &strategy_control::StrategyComms,
    snapshot: strategy_control::StrategyStatusSnapshot,
    last_status_publish: &mut Option<Instant>,
) {
    comms.telemetry.publish(snapshot);
    *last_status_publish = Some(Instant::now());
}

fn status_publish_due(last_status_publish: Option<Instant>) -> bool {
    last_status_publish.is_none_or(|instant| instant.elapsed() >= STRATEGY_STATUS_INTERVAL)
}

fn market_cycles_change_order_state(cycles: &[StrategyEngineCycle]) -> bool {
    cycles
        .iter()
        .any(|cycle| !cycle.order_requests.is_empty() || !cycle.action_records.is_empty())
}

fn order_event_cycles_change_order_state(cycles: &[StrategyEngineOrderEventCycle]) -> bool {
    cycles.iter().any(|cycle| {
        cycle.response_order_event.is_some()
            || cycle.applied_order_event.is_some()
            || cycle.fill_record.is_some()
            || !cycle.order_requests.is_empty()
            || !cycle.action_records.is_empty()
    })
}

/// Orders are logged from the venue's answers, not the actions that asked.
fn order_event_cycle_log_entries(
    cycles: &[StrategyEngineOrderEventCycle],
    orders: &OrderManager,
) -> Vec<strategy_control::StrategyLogEntry> {
    cycles
        .iter()
        .filter_map(|cycle| cycle.applied_order_event.as_ref())
        .filter_map(|event| strategy_control::order_event_entry(event, orders))
        .collect()
}

fn record_action_diagnostics(
    diagnostics: &mut strategy_control::StrategyActionDiagnostics,
    records: &[ActionRecord],
) {
    for record in records {
        match record.action_type {
            ActionType::Submit | ActionType::IocSubmit => {
                diagnostics.submit_actions_sent = diagnostics.submit_actions_sent.saturating_add(1);
            }
            ActionType::Cancel => {
                diagnostics.cancel_actions_sent = diagnostics.cancel_actions_sent.saturating_add(1);
            }
            // A modify cancels its parent and submits a new order.
            ActionType::Modify => {
                diagnostics.submit_actions_sent = diagnostics.submit_actions_sent.saturating_add(1);
                diagnostics.cancel_actions_sent = diagnostics.cancel_actions_sent.saturating_add(1);
            }
        }
    }
}

/// Counted from the events the order manager applied, so a duplicate the
/// venue resends is not counted twice.
fn record_order_event_diagnostics(
    diagnostics: &mut strategy_control::StrategyActionDiagnostics,
    cycle: &StrategyEngineOrderEventCycle,
) {
    match &cycle.applied_order_event {
        Some(OrderEvent::Filled {
            price, quantity, ..
        }) => {
            diagnostics.fills = diagnostics.fills.saturating_add(1);
            diagnostics.fill_volume_quote += price * quantity;
        }
        Some(OrderEvent::Rejected { .. }) => {
            diagnostics.rejects = diagnostics.rejects.saturating_add(1);
        }
        Some(OrderEvent::CancelRejected { reason, .. })
            if *reason != RejectReason::BatchRolledBack =>
        {
            diagnostics.cancel_rejects = diagnostics.cancel_rejects.saturating_add(1);
        }
        _ => {}
    }
}

struct ShadowRuntime {
    runner: StrategyRunner<ShadowExecutionVenue, RuntimePostTradeSink>,
    event_loop: VenueEventLoop,
    last_metrics: Option<StrategyMetrics>,
    status_sequence: u64,
    last_status_publish: Option<Instant>,
    status_dirty: bool,
    action_diagnostics: strategy_control::StrategyActionDiagnostics,
    fill_markouts: strategy_control::FillMarkouts,
    strategy_log: strategy_control::StrategyLog,
    feed_sequences: FeedSequences,
    feed_silence: FeedSilence,
}

impl ShadowRuntime {
    fn from_config(
        config: &RuntimeConfig,
        sink: RuntimePostTradeSink,
        prod_strategy_id: u64,
    ) -> Result<Self, RuntimeBuildError> {
        let signal_registry = SignalRegistry::with_builtins();
        let engine = build_strategy_engine_with_prod_strategy_id(
            config,
            &signal_registry,
            prod_strategy_id,
        )?;
        let event_loop = VenueEventLoop::live(
            EventLoopClockConfig::from_signal_configs(&config.strategy.signals)?.with_timer_clock(
                strategy_control::MARKOUT_TIMER_TOKEN,
                strategy_control::MARKOUT_TIMER_INTERVAL_NS,
                None,
            )?,
        );
        let mut runner = StrategyRunner::new(engine, ShadowExecutionVenue::default(), sink);
        runner.enable_wall_clock_lifecycle_timestamps();
        runner.engine.market_data.record_stale_order_removals();
        Ok(Self {
            runner,
            event_loop,
            last_metrics: None,
            status_sequence: 0,
            last_status_publish: None,
            status_dirty: false,
            action_diagnostics: strategy_control::StrategyActionDiagnostics::default(),
            fill_markouts: strategy_control::FillMarkouts::default(),
            strategy_log: strategy_control::StrategyLog::disabled(),
            feed_sequences: FeedSequences::default(),
            feed_silence: FeedSilence::from_config(config),
        })
    }

    /// Let go of any feed whose hold for lost messages has run out. Driven by
    /// the loop's clock rather than by arriving data, so a feed that went quiet
    /// right after its gap still comes back on time. Releasing cancels nothing;
    /// the loop then runs a cycle, so the strategy requotes without waiting for
    /// a packet. Returns whether any feed was released or an error reported
    /// (a re-seed it gave up waiting for), which the loop
    /// publishes a status for: this runs on the idle path, where no packet
    /// follows to carry the change out.
    fn release_expired_feed_holds(&mut self, now_ns: u64) -> bool {
        let released = self
            .feed_sequences
            .release_expired(&mut self.runner.engine.market_data, now_ns);
        let reported = report_feed_errors(
            &mut self.feed_sequences,
            "shadow-live",
            &mut self.strategy_log,
            &mut self.status_dirty,
            now_ns,
        );
        for hold in &released {
            report_feed_hold(
                hold,
                "shadow-live",
                &mut self.strategy_log,
                &mut self.status_dirty,
                now_ns,
            );
        }
        !released.is_empty() || reported
    }

    /// Mark stale every feed that has gone too long without an envelope by
    /// `now`, the wall clock, and cancel every open order if any did. See
    /// [`FeedSilence`].
    fn hold_silent_feeds(&mut self, now: u64) -> Result<Vec<StrategyEngineCycle>, CliError> {
        let now = self.runner.engine.market_data.set_live_now_ns(now);
        let holds = self
            .feed_silence
            .hold_silent(&mut self.runner.engine.market_data, now);
        let mut trigger = None;
        for hold in &holds {
            trigger = report_feed_hold(
                hold,
                "shadow-live",
                &mut self.strategy_log,
                &mut self.status_dirty,
                now,
            )
            .or(trigger);
        }
        let Some(trigger) = trigger else {
            return Ok(Vec::new());
        };
        let cycles = vec![
            self.runner
                .cancel_all_for_invalid_feed(now, trigger)
                .map_err(|error| CliError::Shadow(format!("{error:?}")))?,
        ];
        self.record_market_cycles(&cycles);
        Ok(cycles)
    }

    /// Take one envelope: account for its publisher sequence, then apply the
    /// packet it carries, if any. The sequence belongs to the envelope rather
    /// than to the packet, and an envelope whose updates normalize to nothing
    /// carries no packet while still having consumed one, so the loop hands
    /// every envelope here and nothing else reads the sequence.
    fn on_envelope(
        &mut self,
        envelope: ParsedEnvelope,
        packet_receive_ts: u64,
    ) -> Result<Vec<StrategyEngineCycle>, CliError> {
        let mut cycles = Vec::new();
        // Everything this envelope sets off runs on the one time this process
        // received it, never steps back. See `set_live_now_ns`.
        let now = self
            .runner
            .engine
            .market_data
            .set_live_now_ns(packet_receive_ts);
        if let Some(hold) =
            self.feed_sequences
                .observe(&mut self.runner.engine.market_data, &envelope.meta, now)
            && let Some(trigger) = report_feed_hold(
                &hold,
                "shadow-live",
                &mut self.strategy_log,
                &mut self.status_dirty,
                now,
            )
        {
            cycles.push(
                self.runner
                    .cancel_all_for_invalid_feed(now, trigger)
                    .map_err(|error| CliError::Shadow(format!("{error:?}")))?,
            );
            self.record_market_cycles(&cycles);
        }
        self.feed_silence.heard(
            &self.runner.engine.market_data,
            &envelope.meta.instrument,
            now,
        );
        let Some(packet) = envelope.packet else {
            return Ok(cycles);
        };
        cycles.extend(self.on_market_data_packet(
            packet,
            now,
            action_lifecycle_from_envelope(&envelope.meta, packet_receive_ts),
            Some(&envelope.meta),
        )?);
        Ok(cycles)
    }

    fn on_market_data_packet(
        &mut self,
        packet: MarketDataPacket,
        received_ns: u64,
        action_lifecycle_timestamps: ActionLifecycleTimestamps,
        envelope: Option<&EnvelopeMeta>,
    ) -> Result<Vec<StrategyEngineCycle>, CliError> {
        let mut cycles = Vec::new();
        // The packet's `now_ns`, cycles, feed checks and logs all read this
        // one time, not the recorder's clock the packet carries.
        let now = self.runner.engine.market_data.set_live_now_ns(received_ns);
        // Marked before the packet is applied, and before the snapshot filter
        // reads the feed's validity, so data the strategy cannot trust never
        // prices an order, and recovering releases the hold in the same cycle.
        // A snapshot the filter drops as not from its recorder says nothing
        // true about the feed's age, so it is left out.
        let mut fresh_again = false;
        if !is_unexpected_snapshot(&packet, &self.runner.engine.market_data)
            && let Some(hold) =
                update_feed_age(&mut self.runner.engine.market_data, &packet, envelope, now)
        {
            fresh_again = !hold.holds;
            if let Some(trigger) = report_feed_hold(
                &hold,
                "shadow-live",
                &mut self.strategy_log,
                &mut self.status_dirty,
                now,
            ) {
                cycles.push(
                    self.runner
                        .cancel_all_for_invalid_feed(now, trigger)
                        .map_err(|error| CliError::Shadow(format!("{error:?}")))?,
                );
            }
        }
        let crossed_before = self.runner.engine.crossed_feeds().clone();
        let packet = without_seeded_recorder_snapshots(
            packet,
            &self.runner.engine.market_data,
            &mut self.feed_sequences,
        );
        if !self.feed_sequences.reseeded.is_empty() {
            for release in self
                .feed_sequences
                .release_reseeded(&mut self.runner.engine.market_data)
            {
                report_feed_hold(
                    &release,
                    "shadow-live",
                    &mut self.strategy_log,
                    &mut self.status_dirty,
                    now,
                );
            }
        }
        report_feed_errors(
            &mut self.feed_sequences,
            "shadow-live",
            &mut self.strategy_log,
            &mut self.status_dirty,
            now,
        );
        if let Some(packet) = packet {
            let mut handler = ShadowRuntimeLoopHandler {
                runner: &mut self.runner,
                fill_markouts: &mut self.fill_markouts,
                action_lifecycle_timestamps,
                cycles: Vec::new(),
            };
            self.event_loop
                .process_live_packet(packet, now, &mut handler)
                .map_err(|error| CliError::Shadow(format!("{error:?}")))?;
            cycles.extend(handler.cycles);
        } else if fresh_again {
            // The recorder snapshot that made its feed fresh again is not
            // applied, so no cycle priced against the feed: owe one, as a
            // released gap hold does.
            self.feed_sequences.release_cycle_due = true;
        }
        log_stale_order_removals(
            &mut self.runner.engine,
            &mut self.strategy_log,
            "shadow-live",
            now,
        );
        for change in feed_cross_changes(&self.runner.engine, &crossed_before, envelope) {
            println!("shadow-live {}", change.message());
            self.status_dirty = true;
            if change.is_crossed() {
                self.strategy_log.error(now, change.message());
            } else {
                self.strategy_log.info(now, change.message());
            }
        }
        self.record_market_cycles(&cycles);
        Ok(cycles)
    }

    /// When the loop next has a timed event to run with no packet: a clock
    /// tick, a paused strategy's PnL-mark resume, or the cycle a released feed
    /// hold is owed, due at once.
    fn next_timed_event_ns(&self) -> Option<u64> {
        earliest_ns([
            self.event_loop.next_live_clock_ns(),
            self.runner.engine.next_deadline_ns(),
            self.feed_sequences.release_cycle_due.then_some(0),
            self.feed_silence.next_check_ns(),
        ])
    }

    /// When the loop has to wake even with no message: its next timed event,
    /// or a feed hold running out, which the next pass releases.
    fn next_wakeup_ns(&self) -> Option<u64> {
        earliest_ns([
            self.next_timed_event_ns(),
            self.feed_sequences.next_hold_expiry_ns(),
        ])
    }

    /// Run the timed event due by `now`, the wall clock: holding any feed gone
    /// silent, then a clock event, whose cycle may also do what the others are
    /// for, then the cycle a released feed hold is owed, then a PnL-mark
    /// resume or trading hours boundary. The loop calls this only when no
    /// packet is waiting, so a packet already here counts before its feed is
    /// judged silent.
    fn on_timed_event(&mut self, now: u64) -> Result<Vec<StrategyEngineCycle>, CliError> {
        let mut cycles = self.hold_silent_feeds(now)?;
        if live_event_due(self.event_loop.next_live_clock_ns(), now) {
            let clock_cycles = self.on_live_clock(now)?;
            // Only a tick that ran a cycle has done what the events below are
            // for. The markout timer runs none, so it must not take the pass
            // a released feed hold or a PnL-mark resume is owed.
            if !clock_cycles.is_empty() {
                cycles.extend(clock_cycles);
                return Ok(cycles);
            }
        }
        let trigger = if std::mem::take(&mut self.feed_sequences.release_cycle_due) {
            ActionTriggerType::FeedHoldReleased
        } else if live_event_due(self.runner.engine.next_deadline_ns(), now) {
            self.runner.engine.deadline_trigger_at(now)
        } else {
            return Ok(cycles);
        };
        let now = self.runner.engine.market_data.set_live_now_ns(now);
        let cycle = self
            .runner
            .on_deadline(now, trigger)
            .map_err(runner_error)?;
        self.record_market_cycles(std::slice::from_ref(&cycle));
        cycles.push(cycle);
        Ok(cycles)
    }

    /// Fire the earliest clock tick due by `now`, the wall clock, if any. Its
    /// `now_ns` and cycles read `now`.
    fn on_live_clock(&mut self, now: u64) -> Result<Vec<StrategyEngineCycle>, CliError> {
        let now = self.runner.engine.market_data.set_live_now_ns(now);
        let mut handler = ShadowRuntimeLoopHandler {
            runner: &mut self.runner,
            fill_markouts: &mut self.fill_markouts,
            action_lifecycle_timestamps: ActionLifecycleTimestamps::default(),
            cycles: Vec::new(),
        };
        self.event_loop
            .process_live_clock(now, &mut handler)
            .map_err(|error| CliError::Shadow(format!("{error:?}")))?;
        let cycles = handler.cycles;
        self.record_market_cycles(&cycles);
        Ok(cycles)
    }

    fn poll_venue(&mut self) -> Result<Vec<StrategyEngineOrderEventCycle>, CliError> {
        self.runner
            .poll_venue()
            .map(|cycles| {
                self.record_order_event_cycles(&cycles);
                cycles
            })
            .map_err(|error| CliError::Shadow(format!("{error:?}")))
    }

    fn post_trade_metrics(&self) -> algo_mm_post_trade::AsyncPostTradeMetrics {
        self.runner.post_trade_sink.metrics()
    }

    fn apply_initial_mode(&mut self, mode: Option<StrategyMode>) {
        if let Some(mode) = mode {
            self.runner
                .engine
                .strategy
                .state
                .set_mode(mode, "initial mode at startup");
        }
    }

    /// See [`log_mode_changes`].
    fn log_mode_changes(&mut self, now: u64) {
        if log_mode_changes(
            &mut self.runner.engine,
            &mut self.strategy_log,
            "shadow-live",
            now,
        ) {
            self.status_dirty = true;
        }
    }

    fn publish_status_force(&mut self, comms: &strategy_control::StrategyComms, timestamp: u64) {
        let snapshot = next_status_snapshot(
            &self.runner.engine,
            self.last_metrics,
            &mut self.status_sequence,
            comms,
            timestamp,
            self.action_diagnostics,
            &self.fill_markouts,
        );
        publish_status_snapshot(comms, snapshot, &mut self.last_status_publish);
        self.status_dirty = false;
    }

    fn publish_status_if_due(&mut self, comms: &strategy_control::StrategyComms, timestamp: u64) {
        if self.status_dirty || status_publish_due(self.last_status_publish) {
            self.publish_status_force(comms, timestamp);
        }
    }

    fn apply_control_command(
        &mut self,
        command: strategy_control::StrategyControlCommand,
        comms: &strategy_control::StrategyComms,
        timestamp: u64,
    ) -> Result<
        (
            strategy_control::StrategyControlResponse,
            StrategyEngineCycle,
        ),
        String,
    > {
        let message = strategy_control::apply_control_command(
            &mut self.runner.engine,
            self.last_metrics,
            &command,
        )?;
        let cycle = self
            .runner
            .on_manual_control(timestamp)
            .map_err(|error| format!("{error:?}"))?;
        self.record_market_cycles(std::slice::from_ref(&cycle));
        let snapshot = next_status_snapshot(
            &self.runner.engine,
            self.last_metrics,
            &mut self.status_sequence,
            comms,
            timestamp,
            self.action_diagnostics,
            &self.fill_markouts,
        );
        Ok((
            strategy_control::accepted_response(message, snapshot),
            cycle,
        ))
    }

    fn record_market_cycles(&mut self, cycles: &[StrategyEngineCycle]) {
        if market_cycles_change_order_state(cycles) {
            self.status_dirty = true;
        }
        // After every cycle, whether a packet or a timer ran it, and only then.
        if !cycles.is_empty() {
            log_order_minimum_notices(
                &mut self.runner.engine,
                &mut self.strategy_log,
                "shadow-live",
                now_timestamp_ns(),
            );
        }
        for cycle in cycles {
            record_action_diagnostics(&mut self.action_diagnostics, &cycle.action_records);
            self.last_metrics = cycle.metrics;
        }
    }

    fn record_order_event_cycles(&mut self, cycles: &[StrategyEngineOrderEventCycle]) {
        if order_event_cycles_change_order_state(cycles) {
            self.status_dirty = true;
        }
        for cycle in cycles {
            record_action_diagnostics(&mut self.action_diagnostics, &cycle.action_records);
            record_order_event_diagnostics(&mut self.action_diagnostics, cycle);
            self.fill_markouts
                .record_cycle(cycle, &self.runner.engine, now_timestamp_ns());
            self.last_metrics = cycle.metrics;
        }
        self.strategy_log.publish(order_event_cycle_log_entries(
            cycles,
            &self.runner.engine.order_manager,
        ));
    }
}

struct ShadowRuntimeLoopHandler<'a> {
    runner: &'a mut StrategyRunner<ShadowExecutionVenue, RuntimePostTradeSink>,
    fill_markouts: &'a mut strategy_control::FillMarkouts,
    action_lifecycle_timestamps: ActionLifecycleTimestamps,
    cycles: Vec<StrategyEngineCycle>,
}

impl EventLoopHandler for ShadowRuntimeLoopHandler<'_> {
    type Error = CliError;

    fn on_clock_tick(&mut self, tick: ClockTick) -> Result<(), Self::Error> {
        if tick
            .timer_tokens
            .contains(&strategy_control::MARKOUT_TIMER_TOKEN)
        {
            self.fill_markouts
                .mark_to_engine(tick.timestamp_ns, &self.runner.engine);
        }
        if tick.has_time_clock() {
            self.cycles.push(
                self.runner
                    .on_time_clock(tick.timestamp_ns, &tick.time_clock_intervals_ns)
                    .map_err(runner_error)?,
            );
        }
        Ok(())
    }

    fn on_market_data_packet(&mut self, packet: MarketDataPacket) -> Result<(), Self::Error> {
        self.cycles.push(
            self.runner
                .on_market_data_packet_with_action_lifecycle(
                    packet,
                    self.action_lifecycle_timestamps,
                )
                .map_err(runner_error)?,
        );
        Ok(())
    }
}

fn runner_error<E: fmt::Debug>(error: StrategyRunnerError<E>) -> CliError {
    CliError::Shadow(format!("{error:?}"))
}

/// Data that arrives older than this marks its feed stale, and so invalid.
const STALE_FEED_AGE_NS: u64 = 30_000_000_000;

/// A stale feed is fresh again only once data arrives younger than this, so a
/// recorder working through a backlog stays stale until it has caught up
/// rather than until it is just inside `STALE_FEED_AGE_NS`. On-chain venues
/// stamp whole-second block times and publish finalized blocks, so their data
/// arrives up to about 2 s old even when caught up.
const FRESH_FEED_AGE_NS: u64 = 2_000_000_000;

/// Print and log `hold`, and say what the cancels it forces are recorded
/// against. The live and shadow-live loops both report every feed hold here,
/// so staleness and lost messages read and record the same way.
fn report_feed_hold(
    hold: &FeedHold,
    label: &str,
    strategy_log: &mut strategy_control::StrategyLog,
    status_dirty: &mut bool,
    now_ns: u64,
) -> Option<ActionTriggerType> {
    println!("{label} {}", hold.message);
    *status_dirty = true;
    if !hold.holds {
        strategy_log.info(now_ns, hold.message.clone());
        return None;
    }
    strategy_log.error(now_ns, hold.message.clone());
    Some(hold.trigger)
}

/// How long a feed stays invalid after messages were lost on the way here.
/// Long enough for the updates around the gap to be superseded by fresh ones,
/// short enough that a strategy is not held out of the market over it.
const FEED_GAP_HOLD_NS: u64 = 10_000_000_000;

/// A change to a feed's validity, as the live loops report it: an error line
/// and cancelled open orders while it holds the feed invalid, an info line
/// when it lets go. Staleness and lost messages both produce these, so both
/// are logged, recorded, and recovered from the same way.
#[derive(Debug, PartialEq)]
struct FeedHold {
    message: String,
    /// Whether the feed is now held invalid, so open orders have to go.
    holds: bool,
    /// What the cancels are recorded against while it holds.
    trigger: ActionTriggerType,
}

/// A feed going stale or fresh, and how old the data was that did it.
#[derive(Debug, PartialEq)]
enum FeedAgeChange {
    Stale {
        instrument: InstrumentId,
        age_ns: u64,
    },
    Fresh {
        instrument: InstrumentId,
        age_ns: u64,
    },
}

impl FeedAgeChange {
    fn hold(self) -> FeedHold {
        FeedHold {
            message: self.message(),
            holds: matches!(self, Self::Stale { .. }),
            trigger: ActionTriggerType::StaleFeed,
        }
    }

    fn message(&self) -> String {
        match self {
            Self::Stale { instrument, age_ns } => format!(
                "feed {instrument} stale: data arrived {:.1}s old (limit {}s); cancelling open orders and holding until it is fresh",
                *age_ns as f64 / 1e9,
                STALE_FEED_AGE_NS / 1_000_000_000
            ),
            Self::Fresh { instrument, age_ns } => format!(
                "feed {instrument} fresh again: data arrived {:.1}s old (under {}s)",
                *age_ns as f64 / 1e9,
                FRESH_FEED_AGE_NS / 1_000_000_000
            ),
        }
    }
}

/// Mark the packet's feed stale or fresh by how old its data is on arrival:
/// wall clock minus the time the data describes. That is the recorder's
/// receive time, the packet's timestamp, for most venues. An on-chain packet
/// runs on receive time too, but a block's data is as old as the block, so
/// its age comes from the envelope's block time: an RPC node that has fallen
/// behind hands the recorder old blocks, which it receives, and stamps, late.
/// A recorder that has fallen behind delivers old data and goes stale here,
/// and stays stale until it has caught up to within `FRESH_FEED_AGE_NS`; one
/// that sends nothing at all goes stale on the wall clock instead (see
/// [`FeedSilence`]) and recovers here the same way. See
/// docs/architecture/feed-validity.md.
fn update_feed_age(
    market_data: &mut MarketDataEngine,
    packet: &MarketDataPacket,
    envelope: Option<&EnvelopeMeta>,
    now_ns: u64,
) -> Option<FeedHold> {
    let instrument = packet.instrument().clone();
    let block_ns = envelope
        .filter(|_| SourceExchange::from_instrument(&instrument).is_onchain())
        .and_then(|meta| meta.event_ts_ns);
    let age_ns = now_ns.saturating_sub(block_ns.unwrap_or(packet.timestamp()));
    let stale = match market_data.feed_is_stale(&instrument) {
        true => age_ns >= FRESH_FEED_AGE_NS,
        false => age_ns > STALE_FEED_AGE_NS,
    };
    if !market_data.set_feed_stale(&instrument, stale) {
        return None;
    }
    Some(
        match stale {
            true => FeedAgeChange::Stale { instrument, age_ns },
            false => FeedAgeChange::Fresh { instrument, age_ns },
        }
        .hold(),
    )
}

/// Names a publisher session, for a message that carries its own sequences
/// and so only needs to say which session they belong to.
fn session_clause(session: Option<&str>) -> String {
    session.map_or(String::new(), |session| {
        format!(" on publisher_session_id {session}")
    })
}

/// A feed's book crossing or uncrossing since `before`, the strategy's
/// crossed feeds as they were before a packet was applied.
#[derive(Debug, PartialEq)]
enum FeedCrossChange {
    Crossed {
        instrument: InstrumentId,
        bid: f64,
        ask: f64,
        origin: EnvelopeOrigin,
    },
    Uncrossed {
        instrument: InstrumentId,
        origin: EnvelopeOrigin,
    },
}

impl FeedCrossChange {
    fn message(&self) -> String {
        match self {
            Self::Crossed {
                instrument,
                bid,
                ask,
                origin,
            } => format!(
                "feed {instrument} crossed{}: best bid {bid} above best ask {ask}; cancelling open orders and holding until it uncrosses",
                origin.clause()
            ),
            Self::Uncrossed { instrument, origin } => {
                format!("feed {instrument} uncrossed{}", origin.clause())
            }
        }
    }

    fn is_crossed(&self) -> bool {
        matches!(self, Self::Crossed { .. })
    }
}

/// The live envelope a change came from, named as the envelope itself names
/// it, so a log line can be taken straight to the live stream or to the
/// archive, where the recorder writes the same counter as `sequenceNumber`.
/// The sequence counts from zero per publisher session, so it names an
/// envelope only together with the session it belongs to: two lines whose
/// sessions differ came from different recorder processes.
#[derive(Clone, Debug, Default, PartialEq)]
struct EnvelopeOrigin {
    publisher_sequence: Option<u64>,
    publisher_session_id: Option<String>,
}

impl EnvelopeOrigin {
    /// What `envelope` carried. Everything is `None` in a replay, which has no
    /// envelopes, and for a live envelope that carried neither field.
    fn of(envelope: Option<&EnvelopeMeta>) -> Self {
        Self {
            publisher_sequence: envelope.and_then(|meta| meta.publisher_sequence),
            publisher_session_id: envelope.and_then(|meta| meta.publisher_session_id.clone()),
        }
    }

    /// The origin as a clause to hang off a message, empty when unknown.
    fn clause(&self) -> String {
        let named = [
            self.publisher_sequence
                .map(|sequence| format!("publisher_sequence {sequence}")),
            self.publisher_session_id
                .as_ref()
                .map(|session| format!("publisher_session_id {session}")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        if named.is_empty() {
            return String::new();
        }
        format!(" at {}", named.join(", "))
    }
}

/// The feeds that crossed or uncrossed between `before` and the engine's
/// crossed feeds now. The engine cancels the orders; this only reports it.
/// `envelope` is the one just applied, which is the one that crossed or
/// uncrossed the book: a packet carries one instrument, so no other feed can
/// have changed on it. See docs/architecture/feed-validity.md.
fn feed_cross_changes(
    engine: &StrategyEngine,
    before: &BTreeSet<InstrumentId>,
    envelope: Option<&EnvelopeMeta>,
) -> Vec<FeedCrossChange> {
    let after = engine.crossed_feeds();
    let origin = EnvelopeOrigin::of(envelope);
    let crossed = after.difference(before).map(|instrument| {
        let feed = &engine.market_data.feeds[instrument];
        FeedCrossChange::Crossed {
            instrument: instrument.clone(),
            bid: feed.best_bid().map_or(f64::NAN, |level| level.price),
            ask: feed.best_ask().map_or(f64::NAN, |level| level.price),
            origin: origin.clone(),
        }
    });
    let uncrossed = before
        .difference(after)
        .map(|instrument| FeedCrossChange::Uncrossed {
            instrument: instrument.clone(),
            origin: origin.clone(),
        });
    crossed.chain(uncrossed).collect()
}

/// Log each strategy mode change since the last call, with why it changed: to
/// stdout and the strategy log, as an error when it stops the strategy.
/// Returns whether there was one, so the caller can republish status.
fn log_mode_changes(
    engine: &mut StrategyEngine,
    strategy_log: &mut strategy_control::StrategyLog,
    prefix: &str,
    now: u64,
) -> bool {
    let changes = engine.take_mode_changes();
    for change in &changes {
        let message = change.message();
        println!("{prefix} {message}");
        if change.to == StrategyMode::Stopped {
            strategy_log.error(now, message);
        } else {
            strategy_log.info(now, message);
        }
    }
    !changes.is_empty()
}

/// Print and log every stale order a feed removed while applying the last
/// packet: each means the book had missed an update, usually a cancel. See
/// `Feed::remove_stale_orders`.
fn log_stale_order_removals(
    engine: &mut StrategyEngine,
    strategy_log: &mut strategy_control::StrategyLog,
    prefix: &str,
    now: u64,
) {
    for removal in engine.market_data.take_stale_order_removals() {
        let message = removal.message();
        println!("{prefix} {message}");
        strategy_log.warn(now, message);
    }
}

/// Print and log each Actor whose configured order became worth less than its
/// venue's minimum, as a warning (it sends no order until that changes), or
/// worth it again. See `StrategyEngine::take_order_minimum_notices`.
fn log_order_minimum_notices(
    engine: &mut StrategyEngine,
    strategy_log: &mut strategy_control::StrategyLog,
    prefix: &str,
    now: u64,
) {
    for notice in engine.take_order_minimum_notices() {
        let message = notice.message();
        println!("{prefix} {message}");
        if notice.below {
            strategy_log.warn(now, message);
        } else {
            strategy_log.info(now, message);
        }
    }
}

fn shadow_subjects(
    config: &RuntimeConfig,
    configured_subjects: &[String],
) -> Result<Vec<String>, CliError> {
    if !configured_subjects.is_empty() {
        check_configured_subjects(config, configured_subjects)?;
        return Ok(configured_subjects.to_vec());
    }

    let mut subjects = Vec::new();
    for feed in &config.strategy.feeds {
        let Some(instrument) = feed.params.get("instrument").and_then(Value::as_str) else {
            return Err(CliError::Shadow(
                "strategy feed is missing string instrument".to_owned(),
            ));
        };
        let instrument = InstrumentId::from(instrument);
        // Only an on-chain venue's recorder publishes proposed blocks.
        let channel = match SourceExchange::from_instrument(&instrument).is_onchain() {
            true => config.onchain_blocks.channel(),
            false => DEFAULT_CHANNEL,
        };
        subjects.push(market_data_subject_for_instrument(&instrument, channel));
    }
    subjects.sort();
    subjects.dedup();
    if subjects.is_empty() {
        return Err(CliError::Shadow(
            "shadow-live requires at least one strategy feed or --subject".to_owned(),
        ));
    }
    Ok(subjects)
}

/// Require `--subject` to give every strategy feed exactly one subscription,
/// on one live stream channel. A feed reading two channels would apply each
/// block twice and see the two channels' publisher sessions alternate, which
/// re-seeds and holds it invalid; a feed reading none never becomes valid.
/// NATS delivers a message once per subscription it matches, so two patterns
/// matching one channel would also apply every message twice.
fn check_configured_subjects(
    config: &RuntimeConfig,
    configured_subjects: &[String],
) -> Result<(), CliError> {
    for feed in &config.strategy.feeds {
        let Some(instrument) = feed.params.get("instrument").and_then(Value::as_str) else {
            continue;
        };
        let instrument = InstrumentId::from(instrument);
        let mut subjects = Vec::new();
        let mut patterns = Vec::new();
        for channel in live_channels(&instrument) {
            let subject = market_data_subject_for_instrument(&instrument, channel);
            let matching = configured_subjects
                .iter()
                .filter(|pattern| subject_matches(pattern, &subject))
                .map(String::as_str);
            let before = patterns.len();
            patterns.extend(matching);
            if patterns.len() > before {
                subjects.push(subject);
            }
        }
        match (subjects.len(), patterns.len()) {
            (1, 1) => {}
            (0, _) => {
                return Err(CliError::Shadow(format!(
                    "--subject matches no live stream subject of feed {instrument}"
                )));
            }
            (1, _) => {
                return Err(CliError::Shadow(format!(
                    "--subject subscribes feed {instrument} to {} more than once ({}); \
                     NATS delivers each message once per subscription, so drop the overlap",
                    subjects[0],
                    patterns.join(", ")
                )));
            }
            _ => {
                return Err(CliError::Shadow(format!(
                    "--subject matches feed {instrument} on more than one channel ({}); \
                     a feed reads one, so name its channel",
                    subjects.join(", ")
                )));
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct ShadowLiveStats {
    messages: u64,
    heartbeats: u64,
    bad_envelopes: u64,
    packets: u64,
    market_cycles: u64,
    order_event_cycles: u64,
    order_requests: u64,
    action_records: u64,
    fill_records: u64,
    last_event_ts_by_instrument: BTreeMap<String, u64>,
    /// Time from reading each envelope to finishing the venue work it set
    /// off, since the last status line.
    envelope_timings: envelope_timing::EnvelopeTimings,
    /// Time from each envelope's publish to reading it, since the last
    /// status line.
    delivery_timings: envelope_timing::EnvelopeTimings,
    /// Each stretch between NATS reads, since the last status line.
    busy_timings: envelope_timing::EnvelopeTimings,
    /// The stretch between reads the loop is in now.
    busy: envelope_timing::BusyStretch,
}

impl ShadowLiveStats {
    fn record_meta(&mut self, meta: &EnvelopeMeta) {
        if let Some(timestamp) = meta
            .event_ts_ns
            .or(meta.normalized_ts_ns)
            .or(meta.received_ts_ns)
            .or(meta.published_ts_ns)
        {
            self.last_event_ts_by_instrument
                .insert(meta.instrument.to_string(), timestamp);
        }
    }

    fn record_market_cycles(&mut self, cycles: &[algo_mm_strategy::StrategyEngineCycle]) {
        self.market_cycles += cycles.len() as u64;
        for cycle in cycles {
            self.order_requests += cycle.order_requests.len() as u64;
            self.action_records += cycle.action_records.len() as u64;
        }
    }

    fn record_order_event_cycles(
        &mut self,
        cycles: &[algo_mm_strategy::StrategyEngineOrderEventCycle],
    ) {
        self.order_event_cycles += cycles.len() as u64;
        for cycle in cycles {
            self.order_requests += cycle.order_requests.len() as u64;
            self.action_records += cycle.action_records.len() as u64;
            if cycle.fill_record.is_some() {
                self.fill_records += 1;
            }
        }
    }

    /// The status line, which reports envelope timings since the previous
    /// one and starts a new timing window.
    fn status_line(&mut self, post_trade: algo_mm_post_trade::AsyncPostTradeMetrics) -> String {
        let feeds = self
            .last_event_ts_by_instrument
            .iter()
            .map(|(instrument, timestamp)| format!("{instrument}:{timestamp}"))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "shadow-live messages={} packets={} heartbeats={} bad_envelopes={} market_cycles={} order_event_cycles={} order_requests={} action_records={} fills={} post_trade_enqueued={} post_trade_dropped_full={} post_trade_dropped_disconnected={} post_trade_write_errors={} {} {} {} last_event_ts=[{}]",
            self.messages,
            self.packets,
            self.heartbeats,
            self.bad_envelopes,
            self.market_cycles,
            self.order_event_cycles,
            self.order_requests,
            self.action_records,
            self.fill_records,
            post_trade.enqueued,
            post_trade.dropped_full,
            post_trade.dropped_disconnected,
            post_trade.write_errors,
            self.envelope_timings.take_status_fields(),
            self.delivery_timings.take_delivery_fields(),
            self.busy_timings.take_busy_fields(),
            feeds
        )
    }
}

struct NoopKuruClient;

impl KuruExecutionClient for NoopKuruClient {
    fn submit_limit(&mut self, _request: KuruLimitOrderRequest) -> Result<(), KuruClientError> {
        Ok(())
    }

    fn submit_ioc(&mut self, _request: KuruIocOrderRequest) -> Result<(), KuruClientError> {
        Ok(())
    }

    fn cancel_order(&mut self, _request: KuruCancelOrderRequest) -> Result<(), KuruClientError> {
        Ok(())
    }

    fn poll_events(&mut self) -> Vec<KuruOrderEvent> {
        Vec::new()
    }
}

#[derive(Default)]
struct ShadowExecutionVenue {
    next_venue_order_id: u64,
    events: VecDeque<OrderEvent>,
}

impl ShadowExecutionVenue {
    fn next_venue_order_id(&mut self) -> VenueOrderId {
        self.next_venue_order_id += 1;
        VenueOrderId::from(format!("shadow-{}", self.next_venue_order_id))
    }
}

impl ExecutionVenue for ShadowExecutionVenue {
    fn submit(&mut self, request: SubmitOrderRequest) -> Result<(), ExecutionError> {
        let venue_order_id = self.next_venue_order_id();
        let timestamp = request.timestamp;
        let internal_order_id = request.internal_order_id;
        let time_in_force = request.time_in_force;
        self.events.push_back(OrderEvent::Accepted {
            timestamp,
            internal_order_id: internal_order_id.clone(),
            venue_order_id,
            transaction_hash: None,
        });
        if time_in_force == algo_mm_core::TimeInForce::Ioc {
            self.events.push_back(OrderEvent::Expired {
                timestamp,
                internal_order_id,
                transaction_hash: None,
            });
        }
        Ok(())
    }

    fn cancel(&mut self, request: CancelOrderRequest) -> Result<(), ExecutionError> {
        self.events.push_back(OrderEvent::CancelAccepted {
            timestamp: request.timestamp,
            internal_order_id: request.internal_order_id,
            transaction_hash: None,
        });
        Ok(())
    }

    fn poll(&mut self) -> Vec<OrderEvent> {
        self.events.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use algo_mm_execution::FillLiquidity;
    use algo_mm_runtime::Kuru2PassiveFill;
    use algo_mm_venues::kuru::KuruMarket;

    #[test]
    fn parses_validate_only_args() {
        assert_eq!(
            CliArgs::parse([
                "--config".to_owned(),
                "bot.json".to_owned(),
                "--strategy".to_owned(),
                "strategy.json".to_owned(),
                "--validate-only".to_owned()
            ])
            .unwrap(),
            CliArgs {
                config_path: PathBuf::from("bot.json"),
                strategy_path: PathBuf::from("strategy.json"),
                secrets_env_path: None,
                output_dir: None,
                mode: CliMode::ValidateOnly,
                prod_strategy_id: 0,
            }
        );
    }

    #[test]
    fn parses_prod_strategy_id() {
        assert_eq!(
            CliArgs::parse([
                "--dry-run".to_owned(),
                "--prod-strategy-id".to_owned(),
                "42".to_owned(),
                "--config".to_owned(),
                "bot.json".to_owned(),
                "--strategy".to_owned(),
                "strategy.json".to_owned(),
            ])
            .unwrap(),
            CliArgs {
                config_path: PathBuf::from("bot.json"),
                strategy_path: PathBuf::from("strategy.json"),
                secrets_env_path: None,
                output_dir: None,
                mode: CliMode::DryRun,
                prod_strategy_id: 42,
            }
        );
    }

    #[test]
    fn parses_shadow_live_args_after_mode_flag() {
        assert_eq!(
            CliArgs::parse([
                "--config".to_owned(),
                "bot.json".to_owned(),
                "--strategy".to_owned(),
                "strategy.json".to_owned(),
                "--shadow-live".to_owned(),
                "--nats-url".to_owned(),
                "nats://localhost:4223".to_owned(),
                "--subject".to_owned(),
                "md.kuru2.xaut0usdc.default".to_owned(),
                "--max-messages".to_owned(),
                "10".to_owned(),
                "--status-every-messages".to_owned(),
                "5".to_owned(),
                "--busy-poll".to_owned(),
                "--pin-cpu".to_owned(),
                "7".to_owned(),
            ])
            .unwrap(),
            CliArgs {
                config_path: PathBuf::from("bot.json"),
                strategy_path: PathBuf::from("strategy.json"),
                secrets_env_path: None,
                output_dir: None,
                mode: CliMode::ShadowLive(ShadowLiveSettings {
                    nats_label: "nats://localhost:4223".to_owned(),
                    nats_addr: "localhost:4223".to_owned(),
                    subjects: vec!["md.kuru2.xaut0usdc.default".to_owned()],
                    max_messages: Some(10),
                    status_every_messages: 5,
                    strategy_status_subject: None,
                    strategy_control_subject: None,
                    initial_strategy_mode: Some(StrategyMode::Stopped),
                    busy_poll: true,
                    pin_cpu: Some(7),
                }),
                prod_strategy_id: 0,
            }
        );
    }

    /// The settings hold the address with its credentials, for `CONNECT`;
    /// their label and their `Debug` carry neither password nor token.
    #[test]
    fn nats_credentials_never_show_in_the_settings_label_or_debug() {
        let settings = ShadowLiveSettings {
            nats_label: redact_nats_url("nats://bot:s3cret@127.0.0.1:4222"),
            nats_addr: nats_addr_from_url("nats://bot:s3cret@127.0.0.1:4222").unwrap(),
            ..ShadowLiveSettings::default()
        };
        assert_eq!(settings.nats_addr, "bot:s3cret@127.0.0.1:4222");
        assert_eq!(settings.nats_label, "nats://bot:***@127.0.0.1:4222");
        let debug = format!("{settings:?}");
        assert!(!debug.contains("s3cret"), "{debug}");
    }

    #[test]
    fn parses_live_args_after_mode_flag() {
        assert_eq!(
            CliArgs::parse([
                "--config".to_owned(),
                "bot.json".to_owned(),
                "--strategy".to_owned(),
                "strategy.json".to_owned(),
                "--live".to_owned(),
                "--nats-url".to_owned(),
                "nats://localhost:4223".to_owned(),
                "--max-messages".to_owned(),
                "10".to_owned(),
            ])
            .unwrap(),
            CliArgs {
                config_path: PathBuf::from("bot.json"),
                strategy_path: PathBuf::from("strategy.json"),
                secrets_env_path: None,
                output_dir: None,
                mode: CliMode::Live(ShadowLiveSettings {
                    nats_label: "nats://localhost:4223".to_owned(),
                    nats_addr: "localhost:4223".to_owned(),
                    subjects: Vec::new(),
                    max_messages: Some(10),
                    status_every_messages: 1_000,
                    strategy_status_subject: None,
                    strategy_control_subject: None,
                    initial_strategy_mode: Some(StrategyMode::Stopped),
                    busy_poll: false,
                    pin_cpu: None,
                }),
                prod_strategy_id: 0,
            }
        );
    }

    #[test]
    fn start_running_points_to_its_replacement() {
        let error = CliArgs::parse([
            "--config".to_owned(),
            "bot.json".to_owned(),
            "--strategy".to_owned(),
            "strategy.json".to_owned(),
            "--live".to_owned(),
            "--start-running".to_owned(),
        ])
        .unwrap_err();

        assert!(error.to_string().contains("--initial-strategy-mode normal"));
    }

    #[test]
    fn parses_initial_strategy_mode_for_live_and_shadow_live() {
        for (flag, value, initial) in [
            ("--live", "normal", StrategyMode::Normal),
            (
                "--shadow-live",
                "ReducePosition",
                StrategyMode::ReducePosition,
            ),
        ] {
            let settings = ShadowLiveSettings {
                nats_label: "nats://127.0.0.1:4222".to_owned(),
                nats_addr: "127.0.0.1:4222".to_owned(),
                subjects: Vec::new(),
                max_messages: None,
                status_every_messages: 1_000,
                strategy_status_subject: None,
                strategy_control_subject: None,
                initial_strategy_mode: Some(initial),
                busy_poll: false,
                pin_cpu: None,
            };
            assert_eq!(
                CliArgs::parse([
                    "--config".to_owned(),
                    "bot.json".to_owned(),
                    "--strategy".to_owned(),
                    "strategy.json".to_owned(),
                    flag.to_owned(),
                    "--initial-strategy-mode".to_owned(),
                    value.to_owned(),
                ])
                .unwrap(),
                CliArgs {
                    config_path: PathBuf::from("bot.json"),
                    strategy_path: PathBuf::from("strategy.json"),
                    secrets_env_path: None,
                    output_dir: None,
                    mode: if flag == "--live" {
                        CliMode::Live(settings)
                    } else {
                        CliMode::ShadowLive(settings)
                    },
                    prod_strategy_id: 0,
                },
                "{flag} {value}"
            );
        }
    }

    #[test]
    fn parses_strategy_secrets_env_path() {
        assert_eq!(
            CliArgs::parse([
                "--config".to_owned(),
                "bot.json".to_owned(),
                "--strategy".to_owned(),
                "strategy.json".to_owned(),
                "--secrets-env".to_owned(),
                "/data/runtime/example/secrets.env".to_owned(),
                "--live".to_owned(),
            ])
            .unwrap(),
            CliArgs {
                config_path: PathBuf::from("bot.json"),
                strategy_path: PathBuf::from("strategy.json"),
                secrets_env_path: Some(PathBuf::from("/data/runtime/example/secrets.env")),
                output_dir: None,
                mode: CliMode::Live(ShadowLiveSettings {
                    nats_label: "nats://127.0.0.1:4222".to_owned(),
                    nats_addr: "127.0.0.1:4222".to_owned(),
                    subjects: Vec::new(),
                    max_messages: None,
                    status_every_messages: 1_000,
                    strategy_status_subject: None,
                    strategy_control_subject: None,
                    initial_strategy_mode: Some(StrategyMode::Stopped),
                    busy_poll: false,
                    pin_cpu: None,
                }),
                prod_strategy_id: 0,
            }
        );
    }

    #[test]
    fn read_config_loads_strategy_from_cli_strategy_path() {
        let dir = test_dir("bot-runtime-cli-strategy-path");
        let strategy_path = dir.join("strategy.json");
        let runtime_path = dir.join("runtime.json");
        std::fs::write(&strategy_path, strategy_json()).unwrap();
        std::fs::write(&runtime_path, runtime_config_without_strategy_json()).unwrap();

        let config = read_config(&runtime_path, &strategy_path).unwrap();

        assert_eq!(config.strategy.actors.len(), 1);
        assert_eq!(config.strategy.signals.len(), 1);
    }

    #[test]
    fn read_config_rejects_runtime_strategy_path() {
        let dir = test_dir("bot-runtime-stale-strategy-path");
        let runtime_path = dir.join("runtime.json");
        let strategy_path = dir.join("strategy.json");
        std::fs::write(&runtime_path, runtime_config_with_strategy_path_json()).unwrap();

        let error = read_config(&runtime_path, &strategy_path).unwrap_err();

        assert!(error.to_string().contains("must not contain strategy_path"));
    }

    #[test]
    fn read_config_rejects_inline_strategy() {
        let dir = test_dir("bot-runtime-inline-strategy");
        let runtime_path = dir.join("runtime.json");
        let strategy_path = dir.join("strategy.json");
        std::fs::write(&runtime_path, runtime_config_json()).unwrap();
        std::fs::write(&strategy_path, strategy_json()).unwrap();

        let error = read_config(&runtime_path, &strategy_path).unwrap_err();

        assert!(error.to_string().contains("must not embed strategy"));
    }

    #[test]
    fn run_output_defaults_to_the_strategy_name_under_the_output_root() {
        let config = RuntimeConfig::from_json(runtime_config_json()).unwrap();

        let output = run_output(&config, None).unwrap();
        assert_eq!(output.dir, PathBuf::from("/data/post_trade/test"));
        assert!(
            output.session_id.starts_with("test-"),
            "{}",
            output.session_id
        );
        assert_eq!(
            output.strategy_log(),
            output
                .dir
                .join(format!("{}-strategy_log.jsonl", output.session_id))
        );

        let output = run_output(&config, Some(Path::new("/tmp/kuru"))).unwrap();
        assert_eq!(output.dir, PathBuf::from("/tmp/kuru"));
    }

    #[test]
    fn parses_output_dir_and_rejects_the_removed_strategy_log_dir() {
        let base = [
            "--config".to_owned(),
            "bot.json".to_owned(),
            "--strategy".to_owned(),
            "strategy.json".to_owned(),
            "--live".to_owned(),
        ];
        let args = CliArgs::parse(base.iter().cloned().chain([
            "--output-dir".to_owned(),
            "/data/post_trade/kuru".to_owned(),
        ]))
        .unwrap();
        assert_eq!(
            args.output_dir,
            Some(PathBuf::from("/data/post_trade/kuru"))
        );

        let error = CliArgs::parse(
            base.iter()
                .cloned()
                .chain(["--strategy-log-dir".to_owned(), "/data/logs".to_owned()]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("--output-dir"), "{error}");
    }

    /// A run's files in a fresh test directory.
    pub(crate) fn test_output() -> RunOutput {
        RunOutput::new(test_dir("run-output"), "test")
    }

    /// An envelope meta as the live stream carries it, for the sequence the
    /// gap tracker reads.
    fn envelope_meta(
        instrument: &str,
        publisher_sequence: Option<u64>,
        session: &str,
    ) -> EnvelopeMeta {
        EnvelopeMeta {
            feed_id: instrument.to_owned(),
            exchange: "OKX".to_owned(),
            instrument: InstrumentId::from(instrument),
            channel: "default".to_owned(),
            publisher_sequence,
            publisher_session_id: Some(session.to_owned()),
            event_ts_ns: None,
            received_ts_ns: None,
            normalized_ts_ns: None,
            published_ts_ns: None,
        }
    }

    /// A strategy's market data reading one OKX feed, seeded.
    fn gap_test_engine() -> MarketDataEngine {
        let mut engine = MarketDataEngine::from_signal_configs(
            &[],
            [InstrumentId::from("OKX.TEST")],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        engine.on_packet(okx_test_snapshot(1, false));
        assert!(engine.feed_is_valid(&InstrumentId::from("OKX.TEST")));
        engine
    }

    /// A whole OKX.TEST book at `timestamp`: its recorder's snapshot, or the
    /// venue's.
    fn okx_test_snapshot(timestamp: u64, recorder: bool) -> MarketDataPacket {
        let snapshot = algo_mm_engine::BookSnapshot::new(
            timestamp,
            "OKX.TEST",
            vec![algo_mm_feed::FeedBookLevel::aggregate(100.0, 1.0)],
            vec![algo_mm_feed::FeedBookLevel::aggregate(101.0, 1.0)],
        );
        MarketDataPacket::single(match recorder {
            true => algo_mm_engine::MarketDataUpdate::recorder_book_snapshot(snapshot),
            false => algo_mm_engine::MarketDataUpdate::book_snapshot(snapshot),
        })
    }

    /// Every recorder numbers its envelopes per instrument from zero, one up
    /// per envelope, so a jump is Core NATS having dropped something.
    #[test]
    fn a_publisher_sequence_gap_holds_its_feed_invalid_then_releases_it() {
        let mut market_data = gap_test_engine();
        let mut sequences = FeedSequences::default();
        let okx = InstrumentId::from("OKX.TEST");
        let now = 1_000_000_000_000;
        let observe = |sequences: &mut FeedSequences,
                       market_data: &mut MarketDataEngine,
                       sequence: u64,
                       at: u64| {
            let meta = envelope_meta("OKX.TEST", Some(sequence), "okx-7-1790000000000000000");
            sequences.observe(market_data, &meta, at)
        };

        // The first envelope has nothing to compare against, and the ones
        // that follow it in order change nothing.
        assert_eq!(observe(&mut sequences, &mut market_data, 40, now), None);
        assert_eq!(observe(&mut sequences, &mut market_data, 41, now), None);
        assert!(!market_data.feed_is_gapped(&okx));

        let hold = observe(&mut sequences, &mut market_data, 44, now).expect("a gap holds");
        assert_eq!(
            hold.message,
            "feed OKX.TEST lost 2 messages: publisher_sequence went from 41 to 44 on \
             publisher_session_id okx-7-1790000000000000000; cancelling open orders and \
             holding for 10s"
        );
        assert!(hold.holds);
        assert_eq!(hold.trigger, ActionTriggerType::FeedGap);
        assert!(market_data.feed_is_gapped(&okx));
        assert!(!market_data.feed_is_valid(&okx));

        // Data keeps being applied while the feed is held, and a second gap
        // inside the hold only pushes it out.
        assert_eq!(observe(&mut sequences, &mut market_data, 45, now), None);
        let again = observe(&mut sequences, &mut market_data, 47, now + 5_000_000_000)
            .expect("a second gap holds");
        assert!(again.message.contains("lost 1 message:"));

        assert!(
            sequences
                .release_expired(&mut market_data, now + FEED_GAP_HOLD_NS)
                .is_empty(),
            "the second gap put the hold out to its own deadline"
        );
        assert!(market_data.feed_is_gapped(&okx));

        let released =
            sequences.release_expired(&mut market_data, now + 5_000_000_000 + FEED_GAP_HOLD_NS);
        assert_eq!(
            released
                .iter()
                .map(|hold| hold.message.as_str())
                .collect::<Vec<_>>(),
            ["feed OKX.TEST valid again after its 10s hold for lost messages"]
        );
        assert!(!released[0].holds);
        assert!(!market_data.feed_is_gapped(&okx));
        // Releasing an already released feed reports nothing.
        assert!(
            sequences
                .release_expired(&mut market_data, now + 60_000_000_000)
                .is_empty()
        );
    }

    /// A new session numbers from zero, so one first seen past zero lost its
    /// opening envelopes, which for the proposed channel's resync is the
    /// snapshot that re-seeds the feed. It holds for the gap's 10 s and until
    /// the new session re-seeds the feed, whichever comes later.
    #[test]
    fn a_new_session_first_seen_past_zero_is_a_gap() {
        let mut market_data = gap_test_engine();
        let mut sequences = FeedSequences::default();
        let okx = InstrumentId::from("OKX.TEST");
        let now = 1_000_000_000_000;
        let first = envelope_meta("OKX.TEST", Some(900), "okx-7-1");
        assert_eq!(sequences.observe(&mut market_data, &first, now), None);

        let late = envelope_meta("OKX.TEST", Some(2), "okx-8-2");
        let hold = sequences
            .observe(&mut market_data, &late, now)
            .expect("the session's first two envelopes were lost");
        assert_eq!(
            hold.message,
            "feed OKX.TEST lost 2 messages: publisher_sequence began a new session at 2 on \
             publisher_session_id okx-8-2; cancelling open orders and holding for 10s and \
             until a book snapshot from the new session re-seeds it"
        );
        assert!(market_data.feed_is_gapped(&okx));

        // The snapshot comes inside the 10 s: the gap's hold still runs out
        // on its own clock.
        sequences.reseeding.remove(&okx);
        sequences.reseeded.push(okx.clone());
        assert!(sequences.release_reseeded(&mut market_data).is_empty());
        assert!(market_data.feed_is_gapped(&okx));
        let released = sequences.release_expired(&mut market_data, now + FEED_GAP_HOLD_NS);
        assert_eq!(
            released
                .iter()
                .map(|hold| hold.message.as_str())
                .collect::<Vec<_>>(),
            ["feed OKX.TEST valid again after its 10s hold for lost messages"]
        );
        assert!(sequences.errors.is_empty());
        assert!(!market_data.feed_is_gapped(&okx));
    }

    /// A session change whose book snapshot was lost on the way, as a level
    /// venue's one snapshot on subscribe can be, does not hold the feed for
    /// ever: after `SESSION_RESEED_TIMEOUT_NS` it is released on the loop's
    /// own clock, as a gap's hold is, with an error saying so. It stops
    /// re-seeding, so a snapshot that comes later is dropped, not a re-seed.
    #[test]
    fn a_session_change_whose_snapshot_was_lost_is_released_after_the_timeout() {
        let mut market_data = gap_test_engine();
        let mut sequences = FeedSequences::default();
        let okx = InstrumentId::from("OKX.TEST");
        let now = 1_000_000_000_000;
        let first = envelope_meta("OKX.TEST", Some(900), "okx-7-1");
        assert_eq!(sequences.observe(&mut market_data, &first, now), None);
        let restarted = envelope_meta("OKX.TEST", Some(0), "okx-8-2");
        assert!(
            sequences
                .observe(&mut market_data, &restarted, now)
                .is_some()
        );
        let deadline = now + SESSION_RESEED_TIMEOUT_NS;
        assert_eq!(sequences.next_hold_expiry_ns(), Some(deadline));

        assert!(
            sequences
                .release_expired(&mut market_data, deadline - 1)
                .is_empty()
        );
        assert!(market_data.feed_is_gapped(&okx));
        let released = sequences.release_expired(&mut market_data, deadline);
        assert_eq!(
            released
                .iter()
                .map(|hold| hold.message.as_str())
                .collect::<Vec<_>>(),
            [
                "feed OKX.TEST valid again after 10s without a book snapshot from its new \
              publisher session"
            ]
        );
        assert!(!released[0].holds);
        assert!(sequences.release_cycle_due);
        assert_eq!(
            sequences.errors,
            [
                "feed OKX.TEST got no book snapshot from publisher_session_id okx-8-2 within \
              10s of its session change; no longer waiting for one, so it prices on its \
              old book and the new session's updates"
            ]
        );
        assert!(!market_data.feed_is_gapped(&okx));
        assert_eq!(sequences.next_hold_expiry_ns(), None);
        // No longer re-seeding, so the snapshot filter's fast path is back,
        // and a late recorder snapshot is one on a seeded feed: dropped, not
        // a re-seed that would replace a valid book with no hold.
        assert!(sequences.reseeding.is_empty());
        assert_eq!(
            without_seeded_recorder_snapshots(
                okx_test_snapshot(2, true),
                &market_data,
                &mut sequences,
            ),
            None
        );
        assert!(sequences.reseeded.is_empty());
        assert!(market_data.feed_is_valid(&okx));
    }

    /// A feed not yet seeded already holds the strategy and has no book to
    /// distrust, so a session change on it cancels nothing and holds nothing
    /// of its own; it still waits for the new session's snapshot, with the
    /// same bound.
    #[test]
    fn a_session_change_on_an_unseeded_feed_only_waits_for_its_snapshot() {
        let mut market_data = MarketDataEngine::from_signal_configs(
            &[],
            [InstrumentId::from("OKX.TEST")],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        let mut sequences = FeedSequences::default();
        let okx = InstrumentId::from("OKX.TEST");
        let now = 1_000_000_000_000;
        let first = envelope_meta("OKX.TEST", Some(900), "okx-7-1");
        assert_eq!(sequences.observe(&mut market_data, &first, now), None);
        let restarted = envelope_meta("OKX.TEST", Some(0), "okx-8-2");
        assert_eq!(sequences.observe(&mut market_data, &restarted, now), None);
        assert!(!market_data.feed_is_gapped(&okx));
        assert!(sequences.reseeding.contains(&okx));
        assert_eq!(
            sequences.next_hold_expiry_ns(),
            Some(now + SESSION_RESEED_TIMEOUT_NS)
        );
        // Its timeout releases nothing, since nothing was held.
        assert!(
            sequences
                .release_expired(&mut market_data, now + SESSION_RESEED_TIMEOUT_NS)
                .is_empty()
        );
        assert!(sequences.reseeding.is_empty());
    }

    /// Feeds that get a whole book every minute wait through two minute
    /// boundaries for it; one that gets it only on subscribe waits 10 s.
    #[test]
    fn the_reseed_bound_follows_how_often_a_feed_gets_a_whole_book() {
        let bound = |instrument: &str| {
            let mut market_data = MarketDataEngine::from_signal_configs(
                &[],
                [InstrumentId::from(instrument)],
                &SignalRegistry::with_builtins(),
            )
            .unwrap();
            let snapshot = algo_mm_engine::BookSnapshot::new(
                1,
                instrument,
                vec![algo_mm_feed::FeedBookLevel::aggregate(100.0, 1.0)],
                vec![algo_mm_feed::FeedBookLevel::aggregate(101.0, 1.0)],
            );
            market_data.on_packet(MarketDataPacket::single(
                algo_mm_engine::MarketDataUpdate::recorder_book_snapshot(snapshot),
            ));
            let mut sequences = FeedSequences::default();
            let first = envelope_meta(instrument, Some(5), "a");
            sequences.observe(&mut market_data, &first, 0);
            let restarted = envelope_meta(instrument, Some(0), "b");
            sequences.observe(&mut market_data, &restarted, 0);
            sequences.next_hold_expiry_ns()
        };
        for minute_books in [
            "KURU2.TEST",
            "BINANCE.TEST",
            "KRAKEN.TEST",
            "BYBIT.TEST",
            "HYPERLIQUID.TEST",
        ] {
            assert_eq!(
                bound(minute_books),
                Some(MINUTE_BOOK_RESEED_TIMEOUT_NS),
                "{minute_books}"
            );
        }
        for on_subscribe in ["OKX.TEST", "COINBASE.TEST", "LIGHTER.TEST"] {
            assert_eq!(
                bound(on_subscribe),
                Some(SESSION_RESEED_TIMEOUT_NS),
                "{on_subscribe}"
            );
        }
    }

    /// A recorder that restarted numbers from zero again. That loses nothing
    /// the sequence shows, but its book followed a stream that ended, and a
    /// new session is also what a forged envelope would claim, so the feed is
    /// held until the new session's book snapshot re-seeds it. A repeated or
    /// reordered envelope is not a loss and holds nothing.
    #[test]
    fn a_restarted_publisher_holds_until_it_reseeds_and_a_repeat_is_not_a_gap() {
        let mut market_data = gap_test_engine();
        let mut sequences = FeedSequences::default();
        let okx = InstrumentId::from("OKX.TEST");
        let now = 1_000_000_000_000;
        let observe = |sequences: &mut FeedSequences,
                       market_data: &mut MarketDataEngine,
                       sequence: u64,
                       session: &str| {
            let meta = envelope_meta("OKX.TEST", Some(sequence), session);
            sequences.observe(market_data, &meta, now)
        };

        assert_eq!(
            observe(&mut sequences, &mut market_data, 900, "okx-7-1"),
            None
        );
        assert!(
            sequences.reseeding.is_empty(),
            "a first session is no restart"
        );
        // A new session starting far below the old sequence is a restart,
        // which holds the feed until its next book snapshot re-seeds it.
        let hold = observe(&mut sequences, &mut market_data, 0, "okx-8-2")
            .expect("a session change holds");
        assert_eq!(
            hold.message,
            "feed OKX.TEST began publisher_session_id okx-8-2 (was okx-7-1); cancelling \
             open orders and holding until a book snapshot from the new session re-seeds it \
             (at most 10s)"
        );
        assert!(hold.holds);
        assert_eq!(hold.trigger, ActionTriggerType::FeedGap);
        assert!(sequences.reseeding.contains(&okx));
        assert!(market_data.feed_is_gapped(&okx));
        assert_eq!(
            sequences.next_hold_expiry_ns(),
            Some(now + SESSION_RESEED_TIMEOUT_NS),
            "the loop wakes to fall back if the snapshot never comes"
        );
        assert_eq!(
            observe(&mut sequences, &mut market_data, 1, "okx-8-2"),
            None
        );
        // A repeat, and a reordering behind the furthest seen.
        assert_eq!(
            observe(&mut sequences, &mut market_data, 1, "okx-8-2"),
            None
        );
        assert_eq!(
            observe(&mut sequences, &mut market_data, 2, "okx-8-2"),
            None
        );
        assert!(observe(&mut sequences, &mut market_data, 1, "okx-8-2").is_none());
        // Nothing is released while the feed is still re-seeding.
        assert!(sequences.release_reseeded(&mut market_data).is_empty());
        assert!(market_data.feed_is_gapped(&okx));

        sequences.reseeding.remove(&okx);
        sequences.reseeded.push(okx.clone());
        let released = sequences.release_reseeded(&mut market_data);
        assert_eq!(
            released
                .iter()
                .map(|hold| hold.message.as_str())
                .collect::<Vec<_>>(),
            [
                "feed OKX.TEST re-seeded from publisher_session_id okx-8-2's book snapshot; valid again"
            ]
        );
        assert!(!released[0].holds);
        assert!(!market_data.feed_is_gapped(&okx));
        assert!(sequences.release_reseeded(&mut market_data).is_empty());
        assert_eq!(sequences.next_hold_expiry_ns(), None);

        // The furthest sequence still stands, so the next real gap is measured
        // from it rather than from the reordered one.
        let hold = observe(&mut sequences, &mut market_data, 5, "okx-8-2").expect("a gap holds");
        assert!(hold.message.contains("lost 2 messages"), "{}", hold.message);
    }

    /// A venue that publishes no sequence cannot be checked, and an
    /// instrument the strategy does not read has no feed to hold.
    #[test]
    fn a_feed_with_no_sequence_or_no_feed_is_never_held() {
        let mut market_data = gap_test_engine();
        let mut sequences = FeedSequences::default();
        let okx = InstrumentId::from("OKX.TEST");
        let now = 1_000_000_000_000;

        let no_sequence = envelope_meta("OKX.TEST", None, "okx-7-1");
        assert_eq!(sequences.observe(&mut market_data, &no_sequence, now), None);
        assert!(!market_data.feed_is_gapped(&okx));

        let other = InstrumentId::from("OKX.UNREAD");
        let first = envelope_meta("OKX.UNREAD", Some(1), "okx-7-1");
        let jumped = envelope_meta("OKX.UNREAD", Some(9), "okx-7-1");
        assert_eq!(sequences.observe(&mut market_data, &first, now), None);
        assert_eq!(
            sequences.observe(&mut market_data, &jumped, now),
            None,
            "an instrument with no feed is never held"
        );
        assert!(!market_data.feed_is_gapped(&other));
    }

    /// Every mode change is logged once, whatever made it: here the startup
    /// mode and then a control command. Logging one marks status dirty so the
    /// viewer sees the new mode.
    #[test]
    fn mode_changes_are_logged_once_each() {
        let config = RuntimeConfig::from_json(runtime_config_json()).unwrap();
        let sink = open_post_trade_sink(&config, &test_output()).unwrap();
        let mut runtime = ShadowRuntime::from_config(&config, sink, 0).unwrap();

        runtime.apply_initial_mode(Some(StrategyMode::Stopped));
        runtime.status_dirty = false;
        runtime.log_mode_changes(1);
        assert!(runtime.status_dirty);
        runtime.status_dirty = false;
        runtime.log_mode_changes(2);
        assert!(!runtime.status_dirty);

        strategy_control::apply_control_command(
            &mut runtime.runner.engine,
            None,
            &strategy_control::StrategyControlCommand::SetMode {
                mode: "normal".to_owned(),
            },
        )
        .unwrap();
        let changes = runtime.runner.engine.take_mode_changes();
        assert_eq!(changes.len(), 1);
        assert_eq!(
            changes[0].message(),
            "strategy mode Stopped -> Normal: set by control command"
        );
    }

    /// The sequence belongs to the envelope, not to the packet: an envelope
    /// whose updates normalize to nothing carries no packet, as a Hyperliquid
    /// bbo does, and skipping it would read the next envelope as a loss.
    #[test]
    fn an_envelope_without_a_packet_still_accounts_for_its_sequence() {
        use algo_mm_engine::MarketDataUpdate;
        let config = RuntimeConfig::from_json(runtime_config_json()).unwrap();
        let sink = open_post_trade_sink(&config, &test_output()).unwrap();
        let mut runtime = ShadowRuntime::from_config(&config, sink, 0).unwrap();
        let okx = InstrumentId::from("OKX.XAUUSDTP");
        let envelope = |sequence: u64, packet: Option<MarketDataPacket>| ParsedEnvelope {
            meta: envelope_meta("OKX.XAUUSDTP", Some(sequence), "okx-7-1"),
            packet,
        };
        let snapshot = || {
            Some(MarketDataPacket::single(MarketDataUpdate::book_snapshot(
                algo_mm_engine::BookSnapshot::new(
                    now_timestamp_ns(),
                    "OKX.XAUUSDTP",
                    vec![algo_mm_feed::FeedBookLevel::aggregate(2400.0, 1.0)],
                    vec![algo_mm_feed::FeedBookLevel::aggregate(2401.0, 1.0)],
                ),
            )))
        };
        let triggers = |cycles: &[StrategyEngineCycle]| {
            cycles
                .iter()
                .flat_map(|cycle| &cycle.action_records)
                .map(|record| record.trigger_type)
                .collect::<Vec<_>>()
        };

        runtime
            .on_envelope(envelope(1, snapshot()), now_timestamp_ns())
            .unwrap();
        runtime
            .on_envelope(envelope(2, None), now_timestamp_ns())
            .unwrap();
        let cycles = runtime
            .on_envelope(envelope(3, snapshot()), now_timestamp_ns())
            .unwrap();
        assert!(!runtime.runner.engine.market_data.feed_is_gapped(&okx));
        assert!(
            !triggers(&cycles).contains(&ActionTriggerType::FeedGap),
            "an envelope that normalizes to nothing is not a lost message"
        );

        // A sequence that really skips is still caught.
        runtime
            .on_envelope(envelope(6, snapshot()), now_timestamp_ns())
            .unwrap();
        assert!(runtime.runner.engine.market_data.feed_is_gapped(&okx));

        // Releasing happens on the loop's clock, where no packet follows to
        // publish the status, so the release has to report itself.
        let past_hold = now_timestamp_ns() + FEED_GAP_HOLD_NS;
        assert!(runtime.release_expired_feed_holds(past_hold));
        assert!(!runtime.runner.engine.market_data.feed_is_gapped(&okx));
        assert!(!runtime.release_expired_feed_holds(past_hold));
    }

    fn timed_event_triggers(cycles: &[StrategyEngineCycle]) -> Vec<ActionTriggerType> {
        cycles
            .iter()
            .flat_map(|cycle| &cycle.action_records)
            .map(|record| record.trigger_type)
            .collect()
    }

    fn submits(cycles: &[StrategyEngineCycle]) -> usize {
        cycles
            .iter()
            .flat_map(|cycle| &cycle.order_requests)
            .filter(|request| matches!(request, OrderRequest::Submit(_)))
            .count()
    }

    /// A strategy paused for an invalid PnL mark resumes on the loop's own
    /// clock once the mark has been valid for the resume delay, with no packet
    /// to run the cycle.
    #[test]
    fn a_paused_strategy_resumes_at_its_deadline_without_a_packet() {
        use algo_mm_engine::MarketDataUpdate;
        let mut config = RuntimeConfig::from_json(runtime_config_json()).unwrap();
        config
            .strategy
            .pnl_monitor_params
            .pnl_mark_resume_delay_seconds = Some(5.0);
        let sink = open_post_trade_sink(&config, &test_output()).unwrap();
        let mut runtime = ShadowRuntime::from_config(&config, sink, 0).unwrap();
        runtime.runner.engine.strategy.state.mode = StrategyMode::Normal;
        let start_ns = now_timestamp_ns();
        let snapshot = |instrument: &str| {
            MarketDataPacket::single(MarketDataUpdate::book_snapshot(
                algo_mm_engine::BookSnapshot::new(
                    start_ns,
                    instrument,
                    vec![algo_mm_feed::FeedBookLevel::aggregate(2400.0, 1.0)],
                    vec![algo_mm_feed::FeedBookLevel::aggregate(2401.0, 1.0)],
                ),
            ))
        };
        let lifecycle = ActionLifecycleTimestamps::default();

        // KURU, whose midpoint is the PnL mark, arrives last.
        for (offset_ns, instrument) in [
            (0, "OKX.XAUUSDTP"),
            (1_000, "BINANCE.XAUTUSDTP"),
            (2_000, "KURU2.XAUT0USDC"),
        ] {
            runtime
                .on_market_data_packet(snapshot(instrument), start_ns + offset_ns, lifecycle, None)
                .unwrap();
        }
        assert_eq!(
            runtime.runner.engine.strategy.state.mode,
            StrategyMode::NormalPaused
        );
        let deadline_ns = start_ns + 2_000 + 5_000_000_000;
        // The markout timer is always scheduled, so it, not the deadline, is
        // the earliest timed event. The deadline is what this test is about.
        assert_eq!(runtime.runner.engine.next_deadline_ns(), Some(deadline_ns));
        assert!(
            runtime
                .next_timed_event_ns()
                .is_some_and(|ns| ns <= deadline_ns)
        );

        assert!(runtime.on_timed_event(deadline_ns - 1).unwrap().is_empty());
        let cycles = runtime.on_timed_event(deadline_ns).unwrap();

        assert_eq!(
            runtime.runner.engine.strategy.state.mode,
            StrategyMode::Normal
        );
        assert!(submits(&cycles) > 0, "the resumed strategy quotes");
        assert!(
            timed_event_triggers(&cycles)
                .iter()
                .all(|trigger| *trigger == ActionTriggerType::PnlMarkResume)
        );
        assert_eq!(runtime.runner.engine.next_deadline_ns(), None);
    }

    /// Releasing a feed's hold for lost messages owes the strategy a cycle,
    /// due at once, so it quotes again without waiting for a packet.
    #[test]
    fn a_released_feed_hold_runs_a_cycle_that_quotes_again() {
        use algo_mm_engine::MarketDataUpdate;
        let mut config = RuntimeConfig::from_json(runtime_config_json()).unwrap();
        config
            .strategy
            .pnl_monitor_params
            .pnl_mark_resume_delay_seconds = Some(0.0);
        let sink = open_post_trade_sink(&config, &test_output()).unwrap();
        let mut runtime = ShadowRuntime::from_config(&config, sink, 0).unwrap();
        runtime.runner.engine.strategy.state.mode = StrategyMode::Normal;
        let start_ns = now_timestamp_ns();
        let envelope = |instrument: &str, sequence: u64| ParsedEnvelope {
            meta: envelope_meta(instrument, Some(sequence), "session-1"),
            packet: Some(MarketDataPacket::single(MarketDataUpdate::book_snapshot(
                algo_mm_engine::BookSnapshot::new(
                    start_ns,
                    instrument,
                    vec![algo_mm_feed::FeedBookLevel::aggregate(2400.0, 1.0)],
                    vec![algo_mm_feed::FeedBookLevel::aggregate(2401.0, 1.0)],
                ),
            ))),
        };
        for instrument in ["OKX.XAUUSDTP", "BINANCE.XAUTUSDTP", "KURU2.XAUT0USDC"] {
            runtime
                .on_envelope(envelope(instrument, 1), start_ns)
                .unwrap();
        }
        runtime.poll_venue().unwrap();
        // OKX skips two messages: held, and every open order cancelled.
        let cycles = runtime
            .on_envelope(envelope("OKX.XAUUSDTP", 4), start_ns + 1_000)
            .unwrap();
        assert!(timed_event_triggers(&cycles).contains(&ActionTriggerType::FeedGap));
        runtime.poll_venue().unwrap();
        let hold_expiry_ns = start_ns + 1_000 + FEED_GAP_HOLD_NS;
        assert_eq!(
            runtime.feed_sequences.next_hold_expiry_ns(),
            Some(hold_expiry_ns)
        );
        assert!(
            runtime
                .next_wakeup_ns()
                .is_some_and(|ns| ns <= hold_expiry_ns),
            "the loop wakes no later than the hold running out"
        );

        let released_ns = start_ns + 1_000 + FEED_GAP_HOLD_NS;
        assert!(runtime.release_expired_feed_holds(released_ns));
        assert_eq!(runtime.next_timed_event_ns(), Some(0), "due at once");
        let cycles = runtime.on_timed_event(released_ns).unwrap();

        assert!(submits(&cycles) > 0, "the strategy quotes again");
        assert!(
            timed_event_triggers(&cycles)
                .iter()
                .all(|trigger| *trigger == ActionTriggerType::FeedHoldReleased)
        );
        assert!(!runtime.feed_sequences.release_cycle_due);
        assert_eq!(runtime.runner.engine.next_deadline_ns(), None);
    }

    /// A shadow runtime quoting on three seeded feeds, with its orders live,
    /// and an envelope builder for the KURU2 feed, whose recorder publishes
    /// order-keyed book snapshots.
    fn quoting_runtime_for_session_tests() -> (
        ShadowRuntime,
        u64,
        impl Fn(&str, u64, Option<f64>, u64) -> ParsedEnvelope,
    ) {
        use algo_mm_engine::MarketDataUpdate;
        let mut config = RuntimeConfig::from_json(runtime_config_json()).unwrap();
        config
            .strategy
            .pnl_monitor_params
            .pnl_mark_resume_delay_seconds = Some(0.0);
        let sink = open_post_trade_sink(&config, &test_output()).unwrap();
        let mut runtime = ShadowRuntime::from_config(&config, sink, 0).unwrap();
        runtime.runner.engine.strategy.state.mode = StrategyMode::Normal;
        let start_ns = now_timestamp_ns();
        for instrument in ["OKX.XAUUSDTP", "BINANCE.XAUTUSDTP", "KURU2.XAUT0USDC"] {
            let envelope = ParsedEnvelope {
                meta: envelope_meta(instrument, Some(1), "session-1"),
                packet: Some(MarketDataPacket::single(MarketDataUpdate::book_snapshot(
                    algo_mm_engine::BookSnapshot::new(
                        start_ns,
                        instrument,
                        vec![algo_mm_feed::FeedBookLevel::aggregate(2400.0, 1.0)],
                        vec![algo_mm_feed::FeedBookLevel::aggregate(2401.0, 1.0)],
                    ),
                ))),
            };
            runtime.on_envelope(envelope, start_ns).unwrap();
        }
        runtime.poll_venue().unwrap();
        // A KURU2 envelope on `session`, carrying a recorder book snapshot
        // of the book at `at_ns` with its best bid at `bid`, or nothing.
        let kuru2 =
            move |session: &str, sequence: u64, bid: Option<f64>, at_ns: u64| ParsedEnvelope {
                meta: envelope_meta("KURU2.XAUT0USDC", Some(sequence), session),
                packet: bid.map(|bid| {
                    MarketDataPacket::single(MarketDataUpdate::kuru2_order_book_snapshot(
                        algo_mm_engine::BookSnapshot::new(
                            at_ns,
                            "KURU2.XAUT0USDC",
                            vec![algo_mm_feed::FeedBookLevel::new(
                                bid,
                                vec![algo_mm_feed::BookOrder::new("1", 1.0)],
                            )],
                            vec![algo_mm_feed::FeedBookLevel::new(
                                bid + 1.0,
                                vec![algo_mm_feed::BookOrder::new("2", 1.0)],
                            )],
                        ),
                    ))
                }),
            };
        (runtime, start_ns, kuru2)
    }

    fn kuru2_best_bid(runtime: &ShadowRuntime) -> f64 {
        runtime
            .runner
            .engine
            .market_data
            .feeds
            .get(&InstrumentId::from("KURU2.XAUT0USDC"))
            .and_then(|feed| feed.best_bid())
            .unwrap()
            .price
    }

    /// One envelope claiming a new publisher session, followed by a book
    /// snapshot, used to swap a whole book into a valid feed without a trace.
    /// Now the session change holds the feed and cancels open orders, and
    /// the real recorder's next envelope, still on its own session, is a
    /// session change too: the feed, order-by-order, holds again until the
    /// real recorder's own snapshot replaces the forged book, which can be a
    /// minute away. Its gap's 10 s running out first releases nothing.
    #[test]
    fn a_forged_new_session_on_a_valid_feed_holds_it_and_cancels_orders() {
        let kuru2_id = InstrumentId::from("KURU2.XAUT0USDC");
        let (mut runtime, start_ns, kuru2) = quoting_runtime_for_session_tests();
        assert!(runtime.runner.engine.market_data.feed_is_valid(&kuru2_id));

        // The forged session's first envelope: held, orders cancelled.
        let cycles = runtime
            .on_envelope(kuru2("forged", 0, None, start_ns), start_ns + 1_000)
            .unwrap();
        assert!(timed_event_triggers(&cycles).contains(&ActionTriggerType::FeedGap));
        assert!(!runtime.runner.engine.market_data.feed_is_valid(&kuru2_id));
        // Anything but a book snapshot leaves it held.
        assert!(runtime.feed_sequences.reseeding.contains(&kuru2_id));

        // Its snapshot re-seeds the feed: that much a forger with publish
        // access can still do, but not silently.
        runtime.poll_venue().unwrap();
        runtime
            .on_envelope(kuru2("forged", 1, Some(1000.0), start_ns), start_ns + 2_000)
            .unwrap();
        assert_eq!(kuru2_best_bid(&runtime), 1000.0);

        // The real recorder's next envelope: its session differs from the
        // forged one, so the feed holds again, with a gap's 10 s too, since
        // its sequence is past zero.
        runtime.poll_venue().unwrap();
        let cycles = runtime
            .on_envelope(kuru2("session-1", 2, None, start_ns), start_ns + 3_000)
            .unwrap();
        assert!(timed_event_triggers(&cycles).contains(&ActionTriggerType::FeedGap));
        assert!(!runtime.runner.engine.market_data.feed_is_valid(&kuru2_id));
        assert_eq!(
            runtime.feed_sequences.next_hold_expiry_ns(),
            Some(start_ns + 3_000 + FEED_GAP_HOLD_NS),
            "the gap's 10 s first, then the snapshot's bound"
        );

        // The gap's 10 s pass: still held on the forged book, waiting for
        // the real recorder's next minute snapshot.
        assert!(!runtime.release_expired_feed_holds(start_ns + 3_000 + FEED_GAP_HOLD_NS));
        assert!(!runtime.runner.engine.market_data.feed_is_valid(&kuru2_id));
        assert_eq!(
            runtime.feed_sequences.next_hold_expiry_ns(),
            Some(start_ns + 3_000 + MINUTE_BOOK_RESEED_TIMEOUT_NS)
        );

        // The real recorder's minute snapshot replaces the forged book and
        // releases the feed in the same packet.
        let minute = start_ns + 60_000_000_000;
        runtime
            .on_envelope(kuru2("session-1", 3, Some(2400.0), minute), minute)
            .unwrap();
        assert_eq!(kuru2_best_bid(&runtime), 2400.0);
        assert!(runtime.runner.engine.market_data.feed_is_valid(&kuru2_id));
        assert_eq!(runtime.feed_sequences.next_hold_expiry_ns(), None);
    }

    /// An order-by-order feed whose new session never sends a snapshot,
    /// such as a forged session the real recorder never answers, stays held
    /// through the minute snapshots it could have sent, and is released only
    /// at `MINUTE_BOOK_RESEED_TIMEOUT_NS`, with an error.
    #[test]
    fn an_order_by_order_feed_without_its_snapshot_is_held_to_the_long_bound() {
        let kuru2_id = InstrumentId::from("KURU2.XAUT0USDC");
        let (mut runtime, start_ns, kuru2) = quoting_runtime_for_session_tests();
        runtime
            .on_envelope(kuru2("session-2", 0, None, start_ns), start_ns + 1_000)
            .unwrap();
        let deadline = start_ns + 1_000 + MINUTE_BOOK_RESEED_TIMEOUT_NS;
        assert_eq!(runtime.feed_sequences.next_hold_expiry_ns(), Some(deadline));
        // Past a level venue's 10 s, and past two minute boundaries: held.
        assert!(!runtime.release_expired_feed_holds(start_ns + 1_000 + SESSION_RESEED_TIMEOUT_NS));
        assert!(!runtime.release_expired_feed_holds(deadline - 1));
        assert!(!runtime.runner.engine.market_data.feed_is_valid(&kuru2_id));
        // The bound: released, and the loop owes the strategy a cycle.
        assert!(runtime.release_expired_feed_holds(deadline));
        assert!(runtime.runner.engine.market_data.feed_is_valid(&kuru2_id));
        assert!(runtime.feed_sequences.release_cycle_due);
        assert!(runtime.feed_sequences.errors.is_empty(), "reported");
    }

    /// The traded order-by-order book can cross only through a snapshot, as
    /// a restarted recorder's re-seed: the strategy then quotes nothing
    /// until the next session's snapshot uncrosses it.
    #[test]
    fn a_crossed_reseed_of_the_traded_book_holds_quoting_until_it_uncrosses() {
        use algo_mm_engine::MarketDataUpdate;
        let kuru2_id = InstrumentId::from("KURU2.XAUT0USDC");
        let (mut runtime, start_ns, kuru2) = quoting_runtime_for_session_tests();
        let crossed = ParsedEnvelope {
            meta: envelope_meta("KURU2.XAUT0USDC", Some(0), "session-2"),
            packet: Some(MarketDataPacket::single(
                MarketDataUpdate::kuru2_order_book_snapshot(algo_mm_engine::BookSnapshot::new(
                    start_ns,
                    "KURU2.XAUT0USDC",
                    vec![algo_mm_feed::FeedBookLevel::new(
                        2402.0,
                        vec![algo_mm_feed::BookOrder::new("1", 1.0)],
                    )],
                    vec![algo_mm_feed::FeedBookLevel::new(
                        2401.0,
                        vec![algo_mm_feed::BookOrder::new("2", 1.0)],
                    )],
                )),
            )),
        };
        runtime.on_envelope(crossed, start_ns + 1_000).unwrap();
        runtime.poll_venue().unwrap();
        assert!(runtime.runner.engine.market_data.feed_is_crossed(&kuru2_id));
        assert!(!runtime.runner.engine.feeds_valid());
        let open_orders = |runtime: &ShadowRuntime| {
            runtime
                .runner
                .engine
                .order_manager
                .orders()
                .values()
                .filter(|order| order.is_open())
                .count()
        };
        assert_eq!(open_orders(&runtime), 0, "nothing is quoted while crossed");

        // The next session's snapshot uncrosses it, and the strategy quotes.
        let cycles = runtime
            .on_envelope(
                kuru2("session-3", 0, Some(2400.0), start_ns),
                start_ns + 2_000,
            )
            .unwrap();
        assert!(!runtime.runner.engine.market_data.feed_is_crossed(&kuru2_id));
        assert!(runtime.runner.engine.feeds_valid());
        assert!(submits(&cycles) > 0, "the strategy quotes again");
    }

    /// A seeded order-by-order feed that went stale is marked fresh by its
    /// recorder's next minute snapshot before the snapshot filter looks, so
    /// the filter sees a valid feed and drops the snapshot, as on main,
    /// rather than letting it replace the book.
    #[test]
    fn a_stale_feed_recovering_on_its_minute_snapshot_keeps_its_book() {
        let kuru2_id = InstrumentId::from("KURU2.XAUT0USDC");
        let (mut runtime, start_ns, kuru2) = quoting_runtime_for_session_tests();
        let now = start_ns + 60_000_000_000;
        // A minute-old update: stale.
        runtime
            .on_envelope(kuru2("session-1", 2, Some(2400.0), start_ns), now)
            .unwrap();
        assert!(runtime.runner.engine.market_data.feed_is_stale(&kuru2_id));
        // Its recorder's fresh minute snapshot, of a different book.
        runtime
            .on_envelope(kuru2("session-1", 3, Some(1000.0), now), now)
            .unwrap();
        assert!(!runtime.runner.engine.market_data.feed_is_stale(&kuru2_id));
        assert!(runtime.runner.engine.market_data.feed_is_valid(&kuru2_id));
        assert_eq!(kuru2_best_bid(&runtime), 2400.0, "the snapshot was dropped");
    }

    /// A gap's hold from the previous session is about a stream that has
    /// ended: a new session from sequence 0 replaces it with its own wait,
    /// so the new session's snapshot releases the feed at once.
    #[test]
    fn a_new_session_drops_the_previous_sessions_gap_hold() {
        let kuru2_id = InstrumentId::from("KURU2.XAUT0USDC");
        let (mut runtime, start_ns, kuru2) = quoting_runtime_for_session_tests();
        // The old session skips a sequence: a 10 s gap hold.
        runtime
            .on_envelope(kuru2("session-1", 5, None, start_ns), start_ns + 1_000)
            .unwrap();
        assert!(!runtime.runner.engine.market_data.feed_is_valid(&kuru2_id));
        // A restart and its snapshot, well inside those 10 s.
        runtime
            .on_envelope(kuru2("session-2", 0, None, start_ns), start_ns + 2_000)
            .unwrap();
        runtime
            .on_envelope(
                kuru2("session-2", 1, Some(2402.0), start_ns),
                start_ns + 3_000,
            )
            .unwrap();
        assert!(runtime.runner.engine.market_data.feed_is_valid(&kuru2_id));
        assert_eq!(kuru2_best_bid(&runtime), 2402.0);
    }

    /// A recorder that restarts begins a new session from zero: the feed is
    /// held and its orders cancelled until the new session's first book
    /// snapshot, and the packet carrying that snapshot re-seeds the feed and
    /// quotes again in its own cycle.
    #[test]
    fn a_restarted_recorder_holds_its_feed_until_its_snapshot_then_quotes_again() {
        let kuru2_id = InstrumentId::from("KURU2.XAUT0USDC");
        let (mut runtime, start_ns, kuru2) = quoting_runtime_for_session_tests();

        let cycles = runtime
            .on_envelope(kuru2("session-2", 0, None, start_ns), start_ns + 1_000)
            .unwrap();
        assert!(timed_event_triggers(&cycles).contains(&ActionTriggerType::FeedGap));
        assert!(!runtime.runner.engine.market_data.feed_is_valid(&kuru2_id));
        assert_eq!(
            runtime.feed_sequences.next_hold_expiry_ns(),
            Some(start_ns + 1_000 + MINUTE_BOOK_RESEED_TIMEOUT_NS)
        );
        runtime.poll_venue().unwrap();

        let cycles = runtime
            .on_envelope(
                kuru2("session-2", 1, Some(2402.0), start_ns),
                start_ns + 2_000,
            )
            .unwrap();
        assert!(runtime.runner.engine.market_data.feed_is_valid(&kuru2_id));
        assert_eq!(kuru2_best_bid(&runtime), 2402.0);
        assert!(submits(&cycles) > 0, "the strategy quotes again");
        assert!(runtime.feed_sequences.reseeding.is_empty());
    }

    #[test]
    fn data_older_than_thirty_seconds_marks_its_feed_stale_until_it_has_caught_up() {
        let mut market_data = MarketDataEngine::from_signal_configs(
            &[],
            [InstrumentId::from("OKX.TEST")],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        let okx = InstrumentId::from("OKX.TEST");
        let now = 1_000_000_000_000;
        let update = |age_ns: u64| {
            MarketDataPacket::book_update(
                "OKX.TEST",
                algo_mm_feed::BookUpdate::new(now - age_ns, algo_mm_core::Side::Buy, 1.0, 1.0, 0.0),
            )
        };

        assert_eq!(
            update_feed_age(&mut market_data, &update(STALE_FEED_AGE_NS), None, now),
            None
        );
        assert_eq!(
            update_feed_age(&mut market_data, &update(STALE_FEED_AGE_NS + 1), None, now),
            Some(
                FeedAgeChange::Stale {
                    instrument: okx.clone(),
                    age_ns: STALE_FEED_AGE_NS + 1,
                }
                .hold()
            )
        );
        assert!(market_data.feed_is_stale(&okx));
        assert!(!market_data.feed_is_valid(&okx));
        // Still old: no change to report.
        assert_eq!(
            update_feed_age(&mut market_data, &update(60_000_000_000), None, now),
            None
        );
        // Back inside the stale limit but still working through a backlog:
        // the feed stays stale until it has caught up.
        assert_eq!(
            update_feed_age(&mut market_data, &update(29_400_000_000), None, now),
            None
        );
        assert_eq!(
            update_feed_age(&mut market_data, &update(FRESH_FEED_AGE_NS), None, now),
            None
        );
        assert!(market_data.feed_is_stale(&okx));
        assert_eq!(
            update_feed_age(&mut market_data, &update(FRESH_FEED_AGE_NS - 1), None, now),
            Some(
                FeedAgeChange::Fresh {
                    instrument: okx.clone(),
                    age_ns: FRESH_FEED_AGE_NS - 1,
                }
                .hold()
            )
        );
        assert!(!market_data.feed_is_stale(&okx));
        // A fresh feed tolerates data up to the stale limit.
        assert_eq!(
            update_feed_age(&mut market_data, &update(STALE_FEED_AGE_NS), None, now),
            None
        );
        // An instrument the strategy has no feed for is never marked.
        let other = MarketDataPacket::book_update(
            "OTHER.TEST",
            algo_mm_feed::BookUpdate::new(1, algo_mm_core::Side::Buy, 1.0, 1.0, 0.0),
        );
        assert_eq!(update_feed_age(&mut market_data, &other, None, now), None);
    }

    /// An on-chain packet runs on the recorder's receive time, but its data is
    /// as old as its block: a recorder handed old blocks by a lagging RPC node
    /// receives them, and stamps them, late. The block time in the envelope
    /// is what marks the feed stale.
    #[test]
    fn an_onchain_feed_ages_by_block_time_not_receive_time() {
        let kuru = InstrumentId::from("KURU2.MONUSDC");
        let mut market_data = MarketDataEngine::from_signal_configs(
            &[],
            [kuru.clone()],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        let now = 1_000_000_000_000;
        let block_ns = now - STALE_FEED_AGE_NS - 10_000_000_000;
        let received = MarketDataPacket::book_update(
            "KURU2.MONUSDC",
            algo_mm_feed::BookUpdate::new(now, algo_mm_core::Side::Buy, 1.0, 1.0, 0.0),
        );
        let envelope = EnvelopeMeta {
            feed_id: "KURU2.MONUSDC.default".to_owned(),
            exchange: "KURU2".to_owned(),
            instrument: kuru.clone(),
            channel: "default".to_owned(),
            publisher_sequence: Some(1),
            publisher_session_id: None,
            event_ts_ns: Some(block_ns),
            received_ts_ns: Some(now),
            normalized_ts_ns: Some(block_ns),
            published_ts_ns: None,
        };

        assert_eq!(
            update_feed_age(&mut market_data, &received, Some(&envelope), now),
            Some(
                FeedAgeChange::Stale {
                    instrument: kuru.clone(),
                    age_ns: now - block_ns,
                }
                .hold()
            )
        );
        assert!(market_data.feed_is_stale(&kuru));
    }

    /// A stale feed must not leave quotes resting at prices the strategy can
    /// no longer see: every open order is cancelled, nothing is quoted while
    /// it is stale, and the strategy requotes once it is fresh, in its mode.
    #[test]
    fn a_crossed_book_cancels_open_orders_and_the_strategy_requotes_once_it_uncrosses() {
        use algo_mm_engine::MarketDataUpdate;
        let mut config = RuntimeConfig::from_json(runtime_config_json()).unwrap();
        config
            .strategy
            .pnl_monitor_params
            .pnl_mark_resume_delay_seconds = Some(0.0);
        let sink = open_post_trade_sink(&config, &test_output()).unwrap();
        let mut runtime = ShadowRuntime::from_config(&config, sink, 0).unwrap();
        runtime.runner.engine.strategy.state.mode = StrategyMode::Normal;
        let lifecycle = ActionLifecycleTimestamps::default();
        let open_orders = |runtime: &ShadowRuntime| {
            runtime
                .runner
                .engine
                .order_manager
                .orders()
                .values()
                .filter(|order| order.is_open())
                .count()
        };
        let snapshot = |instrument: &str, bid: f64, ask: f64| {
            MarketDataPacket::single(MarketDataUpdate::book_snapshot(
                algo_mm_engine::BookSnapshot::new(
                    now_timestamp_ns(),
                    instrument,
                    vec![algo_mm_feed::FeedBookLevel::aggregate(bid, 1.0)],
                    vec![algo_mm_feed::FeedBookLevel::aggregate(ask, 1.0)],
                ),
            ))
        };

        for instrument in ["OKX.XAUUSDTP", "BINANCE.XAUTUSDTP", "KURU2.XAUT0USDC"] {
            runtime
                .on_market_data_packet(
                    snapshot(instrument, 2400.0, 2401.0),
                    now_timestamp_ns(),
                    lifecycle,
                    None,
                )
                .unwrap();
        }
        runtime.poll_venue().unwrap();
        assert!(open_orders(&runtime) > 0, "a seeded strategy quotes");

        // A book the strategy reads has its best bid move above its best
        // ask. A venue snapshot carries it: the KURU2 feed, seeded, takes
        // book snapshots only from its recorder.
        let cycles = runtime
            .on_market_data_packet(
                snapshot("BINANCE.XAUTUSDTP", 2402.0, 2401.0),
                now_timestamp_ns(),
                lifecycle,
                None,
            )
            .unwrap();
        let records = cycles
            .iter()
            .flat_map(|cycle| &cycle.action_records)
            .collect::<Vec<_>>();
        assert!(!records.is_empty());
        assert!(
            records
                .iter()
                .all(|record| record.action_type == ActionType::Cancel
                    && record.trigger_type == algo_mm_post_trade::ActionTriggerType::CrossedBook)
        );
        runtime.poll_venue().unwrap();
        assert_eq!(open_orders(&runtime), 0, "every open order is cancelled");
        assert!(!runtime.runner.engine.feeds_valid());

        // Another feed moving quotes nothing while the book is crossed.
        runtime
            .on_market_data_packet(
                snapshot("OKX.XAUUSDTP", 2405.0, 2406.0),
                now_timestamp_ns(),
                lifecycle,
                None,
            )
            .unwrap();
        runtime.poll_venue().unwrap();
        assert_eq!(open_orders(&runtime), 0, "nothing is quoted while crossed");

        // An uncrossed book releases the hold.
        runtime
            .on_market_data_packet(
                snapshot("BINANCE.XAUTUSDTP", 2400.0, 2401.0),
                now_timestamp_ns(),
                lifecycle,
                None,
            )
            .unwrap();
        runtime.poll_venue().unwrap();
        assert!(runtime.runner.engine.feeds_valid());
        assert!(open_orders(&runtime) > 0, "the strategy quotes again");
    }

    /// Live clocks fire on the wall clock, not with packets: a packet that
    /// arrives after a tick is due leaves it for the loop, which fires it
    /// stamped with when it did, off the grid, and `TimeClock` pulses.
    #[test]
    fn a_live_clock_fires_on_the_wall_clock_not_with_a_packet() {
        use algo_mm_engine::MarketDataUpdate;
        let mut config = RuntimeConfig::from_json(runtime_config_json()).unwrap();
        config.strategy.signals.push(
            serde_json::from_value(serde_json::json!({
                "id": "TimeClock:100ms",
                "type": "TimeClock",
                "interval_seconds": 0.1
            }))
            .unwrap(),
        );
        let sink = open_post_trade_sink(&config, &test_output()).unwrap();
        let mut runtime = ShadowRuntime::from_config(&config, sink, 0).unwrap();
        let snapshot = || {
            MarketDataPacket::single(MarketDataUpdate::book_snapshot(
                algo_mm_engine::BookSnapshot::new(
                    1,
                    "OKX.XAUUSDTP",
                    vec![algo_mm_feed::FeedBookLevel::aggregate(2400.0, 1.0)],
                    vec![algo_mm_feed::FeedBookLevel::aggregate(2401.0, 1.0)],
                ),
            ))
        };
        let grid_ns = now_timestamp_ns() / 100_000_000 * 100_000_000;
        let fired = |cycles: &[StrategyEngineCycle]| {
            cycles
                .iter()
                .flat_map(|cycle| &cycle.signal_notifications)
                .any(|notification| notification.id.as_str() == "TimeClock:100ms")
        };

        // No clock runs before the first packet starts them.
        assert!(runtime.on_live_clock(grid_ns).unwrap().is_empty());
        let lifecycle = ActionLifecycleTimestamps::default();
        let cycles = runtime
            .on_market_data_packet(snapshot(), grid_ns + 30_000_123, lifecycle, None)
            .unwrap();
        assert!(!fired(&cycles));
        assert_eq!(
            runtime.event_loop.next_live_clock_ns(),
            Some(grid_ns + 100_000_000)
        );
        assert!(
            runtime
                .on_live_clock(grid_ns + 99_999_999)
                .unwrap()
                .is_empty()
        );

        // A packet that arrives with the tick overdue goes first and fires
        // nothing.
        let cycles = runtime
            .on_market_data_packet(snapshot(), grid_ns + 100_000_500, lifecycle, None)
            .unwrap();
        assert!(!fired(&cycles), "packets do not fire clocks");

        let fired_ns = grid_ns + 100_001_000;
        assert!(fired(&runtime.on_live_clock(fired_ns).unwrap()));
        assert_eq!(runtime.runner.engine.market_data.now_ns(), fired_ns);
        assert!(runtime.on_live_clock(fired_ns).unwrap().is_empty());
        assert_eq!(
            runtime.event_loop.next_live_clock_ns(),
            Some(grid_ns + 200_000_000)
        );
    }

    /// The loop waits for a message only until the next tick is due, within
    /// the socket's shortest and its usual timeout.
    #[test]
    fn the_live_loop_waits_until_the_next_clock_tick() {
        assert_eq!(live_poll_timeout(None, 1_000), LIVE_NATS_POLL_TIMEOUT);
        assert_eq!(
            live_poll_timeout(Some(1_000 + 30_000_000), 1_000),
            Duration::from_millis(30)
        );
        assert_eq!(
            live_poll_timeout(Some(1_000 + 500_000_000), 1_000),
            LIVE_NATS_POLL_TIMEOUT
        );
        assert_eq!(
            live_poll_timeout(Some(500), 1_000),
            MIN_LIVE_NATS_POLL_TIMEOUT
        );
        assert!(!live_event_due(None, 1_000));
        assert!(!live_event_due(Some(1_001), 1_000));
        assert!(live_event_due(Some(1_000), 1_000));
    }

    /// A packet runs on the one time this process received it: its `now_ns`
    /// and every action it sets off carry that time, not the recorder's
    /// timestamp, and a receive time behind the last one holds it.
    #[test]
    fn a_packet_runs_on_the_time_this_process_received_it() {
        use algo_mm_engine::MarketDataUpdate;
        let mut config = RuntimeConfig::from_json(runtime_config_json()).unwrap();
        config
            .strategy
            .pnl_monitor_params
            .pnl_mark_resume_delay_seconds = Some(0.0);
        let sink = open_post_trade_sink(&config, &test_output()).unwrap();
        let mut runtime = ShadowRuntime::from_config(&config, sink, 0).unwrap();
        runtime.runner.engine.strategy.state.mode = StrategyMode::Normal;
        let recorded_ns = now_timestamp_ns();
        let snapshot = |instrument: &str| {
            MarketDataPacket::single(MarketDataUpdate::book_snapshot(
                algo_mm_engine::BookSnapshot::new(
                    recorded_ns,
                    instrument,
                    vec![algo_mm_feed::FeedBookLevel::aggregate(2400.0, 1.0)],
                    vec![algo_mm_feed::FeedBookLevel::aggregate(2401.0, 1.0)],
                ),
            ))
        };

        let mut records = Vec::new();
        for (received_ns, instrument) in [
            (recorded_ns + 1_000, "OKX.XAUUSDTP"),
            (recorded_ns + 2_000, "BINANCE.XAUTUSDTP"),
            (recorded_ns + 3_000, "KURU2.XAUT0USDC"),
        ] {
            let cycles = runtime
                .on_market_data_packet(
                    snapshot(instrument),
                    received_ns,
                    ActionLifecycleTimestamps::default(),
                    None,
                )
                .unwrap();
            assert_eq!(runtime.runner.engine.market_data.now_ns(), received_ns);
            records.extend(
                cycles
                    .into_iter()
                    .flat_map(|cycle| cycle.action_records)
                    .map(|record| (record.timestamp, received_ns)),
            );
        }
        assert!(!records.is_empty(), "a seeded strategy quotes");
        for (timestamp, received_ns) in records {
            assert_eq!(timestamp, received_ns);
        }

        // The wall clock stepped back: the packet holds the last time.
        runtime
            .on_market_data_packet(
                snapshot("OKX.XAUUSDTP"),
                recorded_ns,
                ActionLifecycleTimestamps::default(),
                None,
            )
            .unwrap();
        assert_eq!(
            runtime.runner.engine.market_data.now_ns(),
            recorded_ns + 3_000
        );
    }

    /// A trade below a resting bid proves the bid stale, so the feed removes
    /// it. The runtime takes the record to log it, leaving none to pile up.
    #[test]
    fn a_trade_through_a_resting_bid_removes_it_and_the_runtime_logs_it() {
        use algo_mm_engine::MarketDataUpdate;
        let config = RuntimeConfig::from_json(runtime_config_json()).unwrap();
        let sink = open_post_trade_sink(&config, &test_output()).unwrap();
        let mut runtime = ShadowRuntime::from_config(&config, sink, 0).unwrap();
        let lifecycle = ActionLifecycleTimestamps::default();
        let kuru = InstrumentId::from("KURU2.XAUT0USDC");
        runtime
            .on_market_data_packet(
                MarketDataPacket::single(MarketDataUpdate::book_snapshot(
                    algo_mm_engine::BookSnapshot::new(
                        now_timestamp_ns(),
                        kuru.clone(),
                        vec![
                            algo_mm_feed::FeedBookLevel::new(
                                2400.0,
                                vec![algo_mm_feed::BookOrder::new("1", 1.0)],
                            ),
                            algo_mm_feed::FeedBookLevel::new(
                                2398.0,
                                vec![algo_mm_feed::BookOrder::new("2", 1.0)],
                            ),
                        ],
                        vec![algo_mm_feed::FeedBookLevel::aggregate(2401.0, 1.0)],
                    ),
                )),
                now_timestamp_ns(),
                lifecycle,
                None,
            )
            .unwrap();

        runtime
            .on_market_data_packet(
                MarketDataPacket::trade_update(
                    kuru.clone(),
                    algo_mm_feed::TradeUpdate::new(
                        now_timestamp_ns(),
                        algo_mm_core::Side::Sell,
                        2399.0,
                        1.0,
                    ),
                ),
                now_timestamp_ns(),
                lifecycle,
                None,
            )
            .unwrap();

        let market_data = &mut runtime.runner.engine.market_data;
        assert_eq!(market_data.feeds[&kuru].best_bid().unwrap().price, 2398.0);
        assert!(market_data.take_stale_order_removals().is_empty());
    }

    #[test]
    fn feed_cross_changes_name_the_crossed_prices() {
        let session = "crystal-4120-1790000000000000000";
        let origin = |publisher_sequence, publisher_session_id: Option<&str>| EnvelopeOrigin {
            publisher_sequence,
            publisher_session_id: publisher_session_id.map(str::to_owned),
        };
        let crossed = |origin| FeedCrossChange::Crossed {
            instrument: InstrumentId::from("CRYSTAL.MONUSDC"),
            bid: 0.021685,
            ask: 0.021556,
            origin,
        };
        let uncrossed = |origin| FeedCrossChange::Uncrossed {
            instrument: InstrumentId::from("CRYSTAL.MONUSDC"),
            origin,
        };
        // The envelope behind each change, named as the live stream names it:
        // the sequence counts from zero per session, so the line carries the
        // session that gives it a meaning. The pair brackets the envelopes to
        // look at for a book that crossed and later came back.
        let named = crossed(origin(Some(948_215), Some(session)));
        assert_eq!(
            named.message(),
            "feed CRYSTAL.MONUSDC crossed at publisher_sequence 948215, publisher_session_id crystal-4120-1790000000000000000: best bid 0.021685 above best ask 0.021556; cancelling open orders and holding until it uncrosses"
        );
        assert!(named.is_crossed());
        assert_eq!(
            uncrossed(origin(Some(948_402), Some(session))).message(),
            "feed CRYSTAL.MONUSDC uncrossed at publisher_sequence 948402, publisher_session_id crystal-4120-1790000000000000000"
        );
        // Whatever the envelope carried, and nothing at all in a replay.
        assert!(
            crossed(origin(Some(948_215), None))
                .message()
                .starts_with("feed CRYSTAL.MONUSDC crossed at publisher_sequence 948215: ")
        );
        assert!(
            crossed(origin(None, Some(session)))
                .message()
                .starts_with(
                    "feed CRYSTAL.MONUSDC crossed at publisher_session_id crystal-4120-1790000000000000000: "
                )
        );
        assert_eq!(
            crossed(EnvelopeOrigin::default()).message(),
            "feed CRYSTAL.MONUSDC crossed: best bid 0.021685 above best ask 0.021556; cancelling open orders and holding until it uncrosses"
        );
        assert_eq!(
            uncrossed(EnvelopeOrigin::default()).message(),
            "feed CRYSTAL.MONUSDC uncrossed"
        );
    }

    #[test]
    fn a_stale_feed_cancels_open_orders_and_the_strategy_requotes_once_it_is_fresh() {
        use algo_mm_engine::MarketDataUpdate;
        let mut config = RuntimeConfig::from_json(runtime_config_json()).unwrap();
        // Quote as soon as the PnL mark is valid, rather than 10 s later.
        config
            .strategy
            .pnl_monitor_params
            .pnl_mark_resume_delay_seconds = Some(0.0);
        let sink = open_post_trade_sink(&config, &test_output()).unwrap();
        let mut runtime = ShadowRuntime::from_config(&config, sink, 0).unwrap();
        runtime.runner.engine.strategy.state.mode = StrategyMode::Normal;
        let lifecycle = ActionLifecycleTimestamps::default();
        let open_orders = |runtime: &ShadowRuntime| {
            runtime
                .runner
                .engine
                .order_manager
                .orders()
                .values()
                .filter(|order| order.is_open())
                .count()
        };
        let snapshot = |instrument: &str, timestamp| {
            MarketDataPacket::single(MarketDataUpdate::book_snapshot(
                algo_mm_engine::BookSnapshot::new(
                    timestamp,
                    instrument,
                    vec![algo_mm_feed::FeedBookLevel::aggregate(2400.0, 1.0)],
                    vec![algo_mm_feed::FeedBookLevel::aggregate(2401.0, 1.0)],
                ),
            ))
        };

        let now = now_timestamp_ns();
        for instrument in ["OKX.XAUUSDTP", "BINANCE.XAUTUSDTP", "KURU2.XAUT0USDC"] {
            runtime
                .on_market_data_packet(
                    snapshot(instrument, now),
                    now_timestamp_ns(),
                    lifecycle,
                    None,
                )
                .unwrap();
        }
        runtime.poll_venue().unwrap();
        let quoted = open_orders(&runtime);
        assert!(quoted > 0, "a seeded strategy quotes");

        // A reference feed delivers data a minute old.
        let stale = now_timestamp_ns() - 60_000_000_000;
        let cycles = runtime
            .on_market_data_packet(
                snapshot("OKX.XAUUSDTP", stale),
                now_timestamp_ns(),
                lifecycle,
                None,
            )
            .unwrap();
        assert!(
            cycles
                .iter()
                .flat_map(|cycle| &cycle.action_records)
                .all(|record| record.trigger_type
                    == algo_mm_post_trade::ActionTriggerType::StaleFeed),
            "only the stale-feed cancels act"
        );
        runtime.poll_venue().unwrap();
        assert_eq!(open_orders(&runtime), 0, "every open order is cancelled");
        assert!(!runtime.runner.engine.feeds_valid());

        // Fresh data on another feed moves the book but quotes nothing. A
        // level venue's: the seeded KURU2 feed takes no venue snapshot.
        runtime
            .on_market_data_packet(
                snapshot("BINANCE.XAUTUSDTP", now_timestamp_ns()),
                now_timestamp_ns(),
                lifecycle,
                None,
            )
            .unwrap();
        runtime.poll_venue().unwrap();
        assert_eq!(
            open_orders(&runtime),
            0,
            "nothing is quoted while a feed is stale"
        );

        // Fresh data on the stale feed releases the hold.
        runtime
            .on_market_data_packet(
                snapshot("OKX.XAUUSDTP", now_timestamp_ns()),
                now_timestamp_ns(),
                lifecycle,
                None,
            )
            .unwrap();
        runtime.poll_venue().unwrap();
        assert!(runtime.runner.engine.feeds_valid());
        assert_eq!(
            runtime.runner.engine.strategy.state.mode,
            StrategyMode::Normal
        );
        assert_eq!(open_orders(&runtime), quoted, "the strategy requotes");
    }

    #[test]
    fn derives_shadow_subjects_from_strategy_feeds() {
        let config = RuntimeConfig::from_json(runtime_config_json()).unwrap();

        assert_eq!(
            shadow_subjects(&config, &[]).unwrap(),
            vec![
                "md.binance.xautusdtp.default".to_owned(),
                "md.kuru2.xaut0usdc.default".to_owned(),
                "md.okx.xauusdtp.default".to_owned(),
            ]
        );
    }

    #[test]
    fn configured_subjects_must_give_each_feed_one_channel() {
        let config = RuntimeConfig::from_json(runtime_config_json()).unwrap();
        let subjects = |subjects: &[&str]| {
            let subjects: Vec<_> = subjects.iter().map(|s| (*s).to_owned()).collect();
            shadow_subjects(&config, &subjects).map_err(|error| error.to_string())
        };

        // Off-chain venues publish only `default`, so a wildcard is fine.
        let allowed = ["md.kuru2.xaut0usdc.proposed", "md.binance.*.*", "md.okx.>"];
        assert_eq!(subjects(&allowed).unwrap(), allowed);
        assert!(subjects(&["md.*.*.default"]).is_ok());

        for both in [
            &["md.>"][..],
            &["md.*.*.*"],
            &[
                "md.kuru2.xaut0usdc.default",
                "md.kuru2.xaut0usdc.proposed",
                "md.binance.*.*",
                "md.okx.*.*",
            ],
        ] {
            let error = subjects(both).unwrap_err();
            assert!(
                error.contains(
                    "feed KURU2.XAUT0USDC on more than one channel \
                     (md.kuru2.xaut0usdc.default, md.kuru2.xaut0usdc.proposed)"
                ),
                "{both:?}: {error}"
            );
        }

        // Two patterns on one channel are two subscriptions, each delivered.
        for (overlap, feed, subject) in [
            (
                &["md.kuru2.xaut0usdc.default", "md.*.*.default"][..],
                "KURU2.XAUT0USDC",
                "md.kuru2.xaut0usdc.default",
            ),
            (
                &["md.*.*.default", "md.okx.>"],
                "OKX.XAUUSDTP",
                "md.okx.xauusdtp.default",
            ),
            (
                &[
                    "md.kuru2.*.proposed",
                    "md.okx.*.*",
                    "md.binance.*.*",
                    "md.binance.*.*",
                ],
                "BINANCE.XAUTUSDTP",
                "md.binance.xautusdtp.default",
            ),
        ] {
            let error = subjects(overlap).unwrap_err();
            assert!(
                error.contains(&format!("feed {feed} to {subject} more than once")),
                "{overlap:?}: {error}"
            );
        }

        let error = subjects(&["md.kuru2.*.*.default", "md.binance.>"]).unwrap_err();
        assert!(
            error.contains("no live stream subject of feed KURU2.XAUT0USDC"),
            "{error}"
        );
    }

    /// `onchain_blocks` moves only on-chain feeds to the proposed channel; no
    /// other recorder publishes one.
    #[test]
    fn proposed_onchain_blocks_subscribe_on_chain_feeds_to_the_proposed_channel() {
        let mut config: Value = serde_json::from_str(runtime_config_json()).unwrap();
        config["onchain_blocks"] = serde_json::json!("proposed");
        let config = RuntimeConfig::from_json(&config.to_string()).unwrap();

        assert_eq!(
            shadow_subjects(&config, &[]).unwrap(),
            vec![
                "md.binance.xautusdtp.default".to_owned(),
                "md.kuru2.xaut0usdc.proposed".to_owned(),
                "md.okx.xauusdtp.default".to_owned(),
            ]
        );
    }

    #[test]
    fn status_line_includes_post_trade_metrics() {
        let mut stats = ShadowLiveStats {
            messages: 10,
            packets: 9,
            action_records: 2,
            ..ShadowLiveStats::default()
        };
        stats
            .last_event_ts_by_instrument
            .insert("KURU2.XAUT0USDC".to_owned(), 123);

        let line = stats.status_line(algo_mm_post_trade::AsyncPostTradeMetrics {
            enqueued: 4,
            dropped_full: 1,
            dropped_disconnected: 2,
            write_errors: 3,
        });

        assert!(line.contains("post_trade_enqueued=4"));
        assert!(line.contains("post_trade_dropped_full=1"));
        assert!(line.contains("post_trade_dropped_disconnected=2"));
        assert!(line.contains("post_trade_write_errors=3"));
        assert!(line.contains("last_event_ts=[KURU2.XAUT0USDC:123]"));
        assert!(line.contains(" envelopes_timed=0 "), "{line}");
        assert!(line.contains(" delivery_timed=0 "), "{line}");
    }

    #[test]
    fn fatal_live_error_includes_successful_shutdown_summary() {
        let error = live_error_after_shutdown_result(
            CliError::Live("rpc send failed".to_owned()),
            Ok("live graceful shutdown reason=venue_error open_orders=0".to_owned()),
        );

        assert_eq!(
            error.to_string(),
            "fatal live error: rpc send failed; graceful shutdown completed: live graceful shutdown reason=venue_error open_orders=0"
        );
    }

    #[test]
    fn fatal_live_error_includes_shutdown_failure() {
        let error = live_error_after_shutdown_result(
            CliError::Live("rpc send failed".to_owned()),
            Err(CliError::Live("cancel failed".to_owned())),
        );

        assert_eq!(
            error.to_string(),
            "fatal live error: rpc send failed; graceful shutdown failed: cancel failed"
        );
    }

    #[test]
    fn shadow_venue_accepts_submits_and_cancels_without_venue_ids() {
        let mut venue = ShadowExecutionVenue::default();
        venue
            .submit(SubmitOrderRequest {
                timestamp: 10,
                internal_order_id: "client-1".into(),
                actor_id: "Quoter:q".into(),
                instrument: "KURU2.XAUT0USDC".into(),
                side: algo_mm_core::Side::Buy,
                order_type: algo_mm_core::OrderType::Limit,
                time_in_force: algo_mm_core::TimeInForce::Gtc,
                price: 1.0,
                quantity: 2.0,
                post_only: false,
            })
            .unwrap();

        assert_eq!(
            venue.poll(),
            vec![OrderEvent::Accepted {
                timestamp: 10,
                internal_order_id: "client-1".into(),
                venue_order_id: "shadow-1".into(),
                transaction_hash: None,
            }]
        );

        venue
            .cancel(CancelOrderRequest {
                timestamp: 11,
                internal_order_id: "client-1".into(),
                venue_order_id: None,
                actor_id: "Quoter:q".into(),
                instrument: "KURU2.XAUT0USDC".into(),
                side: algo_mm_core::Side::Buy,
            })
            .unwrap();

        assert_eq!(
            venue.poll(),
            vec![OrderEvent::CancelAccepted {
                timestamp: 11,
                internal_order_id: "client-1".into(),
                transaction_hash: None,
            }]
        );
    }

    #[derive(Default)]
    struct RecordingKuruClient {
        cancels: Vec<KuruCancelOrderRequest>,
        events: VecDeque<KuruOrderEvent>,
        gone: Vec<VenueOrderId>,
    }

    impl KuruExecutionClient for RecordingKuruClient {
        fn submit_limit(&mut self, _request: KuruLimitOrderRequest) -> Result<(), KuruClientError> {
            Ok(())
        }

        fn submit_ioc(&mut self, _request: KuruIocOrderRequest) -> Result<(), KuruClientError> {
            Ok(())
        }

        fn cancel_order(&mut self, request: KuruCancelOrderRequest) -> Result<(), KuruClientError> {
            self.cancels.push(request);
            Ok(())
        }

        fn poll_events(&mut self) -> Vec<KuruOrderEvent> {
            self.events.drain(..).collect()
        }

        fn on_venue_orders_gone(&mut self, venue_order_ids: &[VenueOrderId]) {
            self.gone.extend_from_slice(venue_order_ids);
        }
    }

    /// KURU2 frees an order's slot only on an explicit removal: a snapshot
    /// can predate an order a receipt has already confirmed.
    #[test]
    fn kuru_live_safety_venue_reports_removed_orders_to_the_client_but_not_snapshots() {
        let inner = KuruExecutionVenue::new(
            RecordingKuruClient::default(),
            KuruMarket::new("KURU2.TEST", "0xmarket"),
        );
        let mut venue = KuruLiveSafetyVenue::new(inner);
        let update = |order_id: &str, qty_after: f64| {
            algo_mm_engine::MarketDataUpdate::kuru2_order_update(
                "KURU2.TEST",
                algo_mm_engine::Kuru2SourceEventType::OrderRemoved,
                algo_mm_feed::OrderBookUpdate::new(
                    algo_mm_feed::BookUpdate::new(11, algo_mm_core::Side::Buy, 1.0, 2.0, 1.0),
                    order_id,
                    qty_after,
                ),
            )
        };
        venue.apply_market_data_packet(&MarketDataPacket::new(vec![
            update("41", 0.0),
            update("42", 1.0),
            algo_mm_engine::MarketDataUpdate::kuru2_order_book_snapshot(
                algo_mm_engine::BookSnapshot::new(
                    11,
                    "KURU2.TEST",
                    Vec::<algo_mm_feed::FeedBookLevel>::new(),
                    Vec::<algo_mm_feed::FeedBookLevel>::new(),
                ),
            ),
        ]));
        assert_eq!(venue.inner.client().gone, vec![VenueOrderId::from("41")]);
    }

    #[test]
    fn live_runtimes_ignore_recorder_snapshots_of_seeded_feeds() {
        use algo_mm_engine::MarketDataUpdate;
        let mut market_data = MarketDataEngine::from_signal_configs(
            &[],
            [
                InstrumentId::from("KURU2.TEST"),
                InstrumentId::from("COINBASE.TEST"),
                InstrumentId::from("BINANCE.TEST"),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        let snapshot = |timestamp, price| {
            MarketDataUpdate::kuru2_order_book_snapshot(algo_mm_engine::BookSnapshot::new(
                timestamp,
                "KURU2.TEST",
                vec![algo_mm_feed::FeedBookLevel::new(
                    price,
                    vec![algo_mm_feed::BookOrder::new("1", 1.0)],
                )],
                vec![algo_mm_feed::FeedBookLevel::new(
                    price + 1.0,
                    vec![algo_mm_feed::BookOrder::new("2", 1.0)],
                )],
            ))
        };
        let venue_snapshot = |timestamp, price| {
            MarketDataUpdate::book_snapshot(algo_mm_engine::BookSnapshot::new(
                timestamp,
                "BINANCE.TEST",
                vec![algo_mm_feed::FeedBookLevel::aggregate(price, 1.0)],
                vec![algo_mm_feed::FeedBookLevel::aggregate(price + 1.0, 1.0)],
            ))
        };
        let level = |timestamp| {
            MarketDataUpdate::book_update(
                "COINBASE.TEST",
                algo_mm_feed::BookUpdate::new(timestamp, algo_mm_core::Side::Buy, 1.0, 1.0, 0.0),
            )
        };

        let mut sequences = FeedSequences::default();
        // The first snapshot seeds the feed, so it passes through.
        let seed = MarketDataPacket::single(snapshot(10, 100.0));
        assert_eq!(
            without_seeded_recorder_snapshots(seed.clone(), &market_data, &mut sequences),
            Some(seed.clone())
        );
        market_data.on_packet(seed);
        assert!(market_data.feed_is_valid(&InstrumentId::from("KURU2.TEST")));

        // A venue snapshot is how Binance sends every book update, so it is
        // applied however long the feed has been seeded.
        let binance = MarketDataPacket::single(venue_snapshot(15, 50.0));
        market_data.on_packet(binance.clone());
        assert!(market_data.feed_is_valid(&InstrumentId::from("BINANCE.TEST")));
        let binance = MarketDataPacket::single(venue_snapshot(16, 51.0));
        assert_eq!(
            without_seeded_recorder_snapshots(binance.clone(), &market_data, &mut sequences),
            Some(binance)
        );

        // Later book snapshots of the seeded feed are dropped; everything
        // else is kept.
        assert_eq!(
            without_seeded_recorder_snapshots(
                MarketDataPacket::new(vec![snapshot(20, 200.0), level(20)]),
                &market_data,
                &mut sequences,
            ),
            Some(MarketDataPacket::single(level(20)))
        );
        assert_eq!(
            without_seeded_recorder_snapshots(
                MarketDataPacket::single(snapshot(30, 300.0)),
                &market_data,
                &mut sequences,
            ),
            None
        );

        // After its publisher session changes, the feed's next book snapshot
        // re-seeds it, once; those after are dropped again.
        sequences.reseeding.insert(InstrumentId::from("KURU2.TEST"));
        let reseed = MarketDataPacket::new(vec![level(40), snapshot(40, 400.0)]);
        assert_eq!(
            without_seeded_recorder_snapshots(reseed.clone(), &market_data, &mut sequences),
            Some(reseed)
        );
        assert!(sequences.reseeding.is_empty());
        assert_eq!(
            without_seeded_recorder_snapshots(
                MarketDataPacket::single(snapshot(50, 500.0)),
                &market_data,
                &mut sequences,
            ),
            None
        );

        // A venue whose whole books are venue snapshots re-seeds from one, so
        // its session change does not wait for a recorder snapshot it never
        // sends. Other updates leave it re-seeding.
        sequences
            .reseeding
            .insert(InstrumentId::from("BINANCE.TEST"));
        let trade = MarketDataPacket::single(level(55));
        assert_eq!(
            without_seeded_recorder_snapshots(trade.clone(), &market_data, &mut sequences),
            Some(trade)
        );
        assert!(!sequences.reseeding.is_empty());
        let binance = MarketDataPacket::single(venue_snapshot(60, 52.0));
        assert_eq!(
            without_seeded_recorder_snapshots(binance.clone(), &market_data, &mut sequences),
            Some(binance)
        );
        assert!(sequences.reseeding.is_empty());
        assert_eq!(
            sequences.reseeded,
            [
                InstrumentId::from("KURU2.TEST"),
                InstrumentId::from("BINANCE.TEST")
            ]
        );

        // An order-by-order feed's recorder types its own snapshots, so a
        // venue snapshot on one came from elsewhere: dropped whether or not
        // the feed is re-seeding, and logged once.
        let forged = || {
            MarketDataUpdate::book_snapshot(algo_mm_engine::BookSnapshot::new(
                70,
                "KURU2.TEST",
                vec![algo_mm_feed::FeedBookLevel::aggregate(1.0, 1.0)],
                vec![algo_mm_feed::FeedBookLevel::aggregate(2.0, 1.0)],
            ))
        };
        sequences.reseeded.clear();
        sequences.reseeding.insert(InstrumentId::from("KURU2.TEST"));
        assert_eq!(
            without_seeded_recorder_snapshots(
                MarketDataPacket::new(vec![forged(), level(70)]),
                &market_data,
                &mut sequences,
            ),
            Some(MarketDataPacket::single(level(70)))
        );
        assert!(
            sequences
                .reseeding
                .contains(&InstrumentId::from("KURU2.TEST"))
        );
        assert!(sequences.reseeded.is_empty());
        assert_eq!(sequences.errors.len(), 1);
        assert!(
            sequences.errors[0].contains("dropped a venue book snapshot"),
            "{}",
            sequences.errors[0]
        );
        assert_eq!(
            without_seeded_recorder_snapshots(
                MarketDataPacket::single(forged()),
                &market_data,
                &mut sequences,
            ),
            None
        );
        assert_eq!(sequences.errors.len(), 1, "logged once per feed");
    }

    /// Market data lags our receipts (the KURU2 recorder follows finalized
    /// blocks), so a snapshot can predate an order we already know is live.
    /// Dropping it would expire the cancel locally and orphan the order on
    /// chain.
    #[test]
    fn kuru_live_safety_venue_sends_cancel_for_order_missing_from_a_stale_snapshot() {
        let inner = KuruExecutionVenue::new(
            RecordingKuruClient::default(),
            KuruMarket::new("KURU2.TEST", "0xmarket"),
        );
        let mut venue = KuruLiveSafetyVenue::new(inner);
        venue
            .inner
            .client_mut()
            .events
            .push_back(KuruOrderEvent::Accepted {
                timestamp: 9,
                internal_order_id: "client-1".into(),
                venue_order_id: "443452".into(),
                transaction_hash: Some("0xsubmit".to_owned()),
            });
        venue.poll();

        venue.apply_market_data_packet(&MarketDataPacket::single(
            algo_mm_engine::MarketDataUpdate::kuru2_order_book_snapshot(
                algo_mm_engine::BookSnapshot::new(
                    11,
                    "KURU2.TEST",
                    vec![algo_mm_feed::FeedBookLevel::new(
                        1.0,
                        vec![algo_mm_feed::BookOrder::new("443400", 1.0)],
                    )],
                    Vec::<algo_mm_feed::FeedBookLevel>::new(),
                ),
            ),
        ));
        let mut cancel = cancel_request("client-1", "443452");
        cancel.instrument = "KURU2.TEST".into();
        venue.cancel(cancel).unwrap();

        assert_eq!(venue.inner.client().cancels.len(), 1);
        assert_eq!(
            venue.inner.client().cancels[0].venue_order_id,
            VenueOrderId::from("443452")
        );
    }

    #[test]
    fn kuru_live_safety_venue_expires_cancel_missing_from_local_book() {
        let inner = KuruExecutionVenue::new(
            RecordingKuruClient::default(),
            KuruMarket::new("KURU2.TEST", "0xmarket"),
        );
        let mut venue = KuruLiveSafetyVenue::new(inner);

        venue.cancel(cancel_request("client-1", "venue-1")).unwrap();

        assert!(venue.inner.client().cancels.is_empty());
        assert_eq!(
            venue.poll(),
            vec![OrderEvent::Expired {
                timestamp: 10,
                internal_order_id: "client-1".into(),
                transaction_hash: None,
            }]
        );
    }

    /// A packet whose trades fill two of our orders reaches the strategy one
    /// fill at a time, so it can cancel the second before that order's own
    /// fill arrives. The cancel of an order a trade took off the book is
    /// rejected as already filled, which stays valid once the fill lands; an
    /// expiry would not. An order removed without a
    /// trade still expires.
    #[test]
    fn kuru_live_safety_venue_rejects_a_cancel_of_an_order_this_packet_filled() {
        use algo_mm_core::Side;
        use algo_mm_feed::{BookUpdate, OrderBookUpdate, TradeUpdate};
        let inner = KuruExecutionVenue::new(
            RecordingKuruClient::default(),
            KuruMarket::new("KURU2.TEST", "0xmarket"),
        );
        let mut venue = KuruLiveSafetyVenue::new(inner);
        venue.live_venue_order_ids.insert("41".into());
        venue.live_venue_order_ids.insert("42".into());
        let filled = algo_mm_engine::MarketDataUpdate::kuru2_trade_order(
            "KURU2.TEST",
            algo_mm_engine::Kuru2TradeOrderUpdate {
                order_book_update: OrderBookUpdate::new(
                    BookUpdate::new(11, Side::Sell, 2052.6, 0.0, 0.005),
                    "41",
                    0.0,
                ),
                trade_update: TradeUpdate::new(11, Side::Buy, 2052.6, 0.005),
                trade_id: 7,
                order_id: 41,
                maker_account_id: 54,
                taker_account_id: 9,
                maker_side: Side::Sell,
                taker_side: Side::Buy,
                price_raw: 205_260,
                price: 2052.6,
                filled_size_raw: 5,
                filled_size: 0.005,
                remaining_size_raw: 0,
                remaining_size: 0.0,
                notional: 10.263,
                maker_fee_pps: 1_000,
                maker_fee_quote: 0.001,
            },
        );
        let removed = algo_mm_engine::MarketDataUpdate::kuru2_order_update(
            "KURU2.TEST",
            algo_mm_engine::Kuru2SourceEventType::OrderRemoved,
            OrderBookUpdate::new(
                BookUpdate::new(11, Side::Sell, 2052.62, 1.0, 0.0),
                "42",
                0.0,
            ),
        );
        venue.apply_market_data_packet(&MarketDataPacket::new(vec![filled, removed]));

        for (client, venue_order_id) in [("client-41", "41"), ("client-42", "42")] {
            let mut cancel = cancel_request(client, venue_order_id);
            cancel.instrument = "KURU2.TEST".into();
            venue.cancel(cancel).unwrap();
        }

        assert!(venue.inner.client().cancels.is_empty());
        assert_eq!(
            venue.poll(),
            vec![
                OrderEvent::CancelRejected {
                    timestamp: 10,
                    internal_order_id: "client-41".into(),
                    reason: RejectReason::OrderAlreadyFilled,
                    transaction_hash: None,
                },
                OrderEvent::Expired {
                    timestamp: 10,
                    internal_order_id: "client-42".into(),
                    transaction_hash: None,
                },
            ]
        );
    }

    #[test]
    fn batch_failure_preserves_locally_expired_cancel_timing() {
        let inner = KuruExecutionVenue::new(
            RecordingKuruClient::default(),
            KuruMarket::new("KURU2.TEST", "0xmarket"),
        );
        let mut venue = KuruLiveSafetyVenue::new(inner);
        venue.live_venue_order_ids.insert("venue-2".into());
        let mut invalid = cancel_request("client-2", "venue-2");
        invalid.instrument = "WRONG.INSTRUMENT".into();
        let error = venue
            .send_batch(&[
                OrderRequest::Cancel(cancel_request("client-1", "venue-1")),
                OrderRequest::Cancel(invalid),
            ])
            .unwrap_err();
        assert_eq!(
            error.sent_internal_order_ids,
            vec![InternalOrderId::from("client-1")]
        );
        assert!(matches!(
            venue.poll().as_slice(),
            [OrderEvent::Expired { .. }]
        ));
        let timing = venue.poll_action_lifecycle_timestamps();
        assert_eq!(timing.len(), 1);
        assert_eq!(timing[0].internal_order_id.as_str(), "client-1");
    }

    fn held_fill(venue_order_id: &str, timestamp: u64, left_book: bool) -> Kuru2PassiveFill {
        Kuru2PassiveFill {
            venue_order_id: venue_order_id.into(),
            timestamp,
            fill_id: format!("kuru2:{venue_order_id}"),
            side: algo_mm_core::Side::Buy,
            price: 1829.85,
            quantity: 0.006,
            fee_quote: 0.0,
            transaction_hash: Some("0xtrade".to_owned()),
            left_book,
        }
    }

    fn accepted(internal_order_id: &str, venue_order_id: &str) -> KuruOrderEvent {
        KuruOrderEvent::Accepted {
            timestamp: 20,
            internal_order_id: internal_order_id.into(),
            venue_order_id: venue_order_id.into(),
            transaction_hash: None,
        }
    }

    /// An order placed and filled in one block: market data reports the fill
    /// before the receipt names the order. The fill follows the acceptance,
    /// and the order's slot, which the receipt re-occupied, is freed again.
    #[test]
    fn kuru_live_safety_venue_applies_a_fill_reported_before_its_acceptance() {
        let inner = KuruExecutionVenue::new(
            RecordingKuruClient::default(),
            KuruMarket::new("KURU2.TEST", "0xmarket"),
        );
        let mut venue = KuruLiveSafetyVenue::new(inner);
        venue.hold_fills(vec![held_fill("10", 15, true)], 15);
        venue.inner.client_mut().gone.clear();
        venue
            .inner
            .client_mut()
            .events
            .extend([accepted("client-1", "10"), accepted("client-2", "11")]);

        let events = venue.poll();

        assert_eq!(events.len(), 3);
        assert!(
            matches!(&events[0], OrderEvent::Accepted { internal_order_id, .. }
            if internal_order_id.as_str() == "client-1")
        );
        assert_eq!(
            events[1],
            OrderEvent::Filled {
                timestamp: 15,
                internal_order_id: "client-1".into(),
                fill_id: "kuru2:10".to_owned(),
                liquidity: FillLiquidity::Passive,
                side: algo_mm_core::Side::Buy,
                price: 1829.85,
                quantity: 0.006,
                fee_quote: 0.0,
                transaction_hash: Some("0xtrade".to_owned()),
                left_book: true,
            }
        );
        assert!(
            matches!(&events[2], OrderEvent::Accepted { internal_order_id, .. }
            if internal_order_id.as_str() == "client-2")
        );
        assert_eq!(venue.inner.client().gone, vec![VenueOrderId::from("10")]);
        assert!(
            !venue
                .live_venue_order_ids
                .contains(&VenueOrderId::from("10"))
        );
        assert!(
            venue
                .live_venue_order_ids
                .contains(&VenueOrderId::from("11"))
        );
        // Released once: a later acceptance of the same id gets nothing.
        venue
            .inner
            .client_mut()
            .events
            .push_back(accepted("client-3", "10"));
        assert_eq!(venue.poll().len(), 1);
    }

    #[test]
    fn kuru_live_safety_venue_keeps_a_partial_fill_resting_and_drops_stale_fills() {
        let inner = KuruExecutionVenue::new(
            RecordingKuruClient::default(),
            KuruMarket::new("KURU2.TEST", "0xmarket"),
        );
        let mut venue = KuruLiveSafetyVenue::new(inner);
        venue.hold_fills(vec![held_fill("10", 1, true)], 1);
        venue.hold_fills(vec![held_fill("11", 25_000_000_000, false)], 25_000_000_000);
        // 31s after the first fill: it is dropped, the second still held.
        venue.hold_fills(Vec::new(), 31_000_000_001);
        venue
            .inner
            .client_mut()
            .events
            .extend([accepted("client-1", "10"), accepted("client-2", "11")]);

        let events = venue.poll();

        assert_eq!(events.len(), 3);
        assert!(
            matches!(&events[2], OrderEvent::Filled { internal_order_id, fill_id, .. }
            if internal_order_id.as_str() == "client-2" && fill_id == "kuru2:11")
        );
        // A partial fill leaves the order resting: its slot stays taken.
        assert!(venue.inner.client().gone.is_empty());
    }

    /// A released held fill reaches the strategy behind its acceptance, so a
    /// cancel the strategy sends on that acceptance is refused as already
    /// filled. An expiry would close the order before its own fill lands.
    #[test]
    fn kuru_live_safety_venue_refuses_a_cancel_of_an_order_a_held_fill_emptied() {
        let inner = KuruExecutionVenue::new(
            RecordingKuruClient::default(),
            KuruMarket::new("KURU2.TEST", "0xmarket"),
        );
        let mut venue = KuruLiveSafetyVenue::new(inner);
        let removed = |order_id: &str, timestamp: u64| {
            MarketDataPacket::new(vec![algo_mm_engine::MarketDataUpdate::kuru2_order_update(
                "KURU2.TEST",
                algo_mm_engine::Kuru2SourceEventType::OrderRemoved,
                algo_mm_feed::OrderBookUpdate::new(
                    algo_mm_feed::BookUpdate::new(
                        timestamp,
                        algo_mm_core::Side::Buy,
                        1829.85,
                        0.0,
                        0.0,
                    ),
                    order_id,
                    0.0,
                ),
            )])
        };
        // The packet carrying the fill, before any receipt names order 10.
        venue.apply_market_data_packet(&removed("10", 15));
        venue.hold_fills(vec![held_fill("10", 15, true)], 15);
        // A packet lands before the receipt does, clearing `filled_by_packet`.
        // Receipts lag their block, so this is the ordinary case.
        venue.apply_market_data_packet(&removed("41", 16));
        venue
            .inner
            .client_mut()
            .events
            .push_back(accepted("client-1", "10"));

        let events = venue.poll();
        assert_eq!(events.len(), 2);
        assert!(matches!(&events[1], OrderEvent::Filled { .. }));

        venue
            .cancel(CancelOrderRequest {
                timestamp: 21,
                internal_order_id: "client-1".into(),
                venue_order_id: Some(VenueOrderId::from("10")),
                actor_id: "Quoter:q".into(),
                instrument: "KURU2.TEST".into(),
                side: algo_mm_core::Side::Buy,
            })
            .unwrap();

        assert_eq!(
            venue.poll(),
            vec![OrderEvent::CancelRejected {
                timestamp: 21,
                internal_order_id: "client-1".into(),
                reason: RejectReason::OrderAlreadyFilled,
                transaction_hash: None,
            }]
        );
        // The cancel is answered here, not sent on chain.
        assert!(venue.inner.client().cancels.is_empty());
    }

    #[test]
    fn batch_rollbacks_do_not_count_or_reset_standalone_cancel_failures() {
        let mut policy = CancelRejectPolicy::default();
        policy.record_applied_order_event(&cancel_rejected("old"));
        for _ in 0..6 {
            let mut event = cancel_rejected("old");
            if let OrderEvent::CancelRejected { reason, .. } = &mut event {
                *reason = RejectReason::BatchRolledBack;
            }
            policy.record_applied_order_event(&event);
        }
        assert!(policy.take_shutdown_reason().is_none());
        assert!(policy.stop_reason().is_none());
        assert_eq!(policy.counts.get(&InternalOrderId::from("old")), Some(&1));
        policy.record_applied_order_event(&cancel_rejected("old"));
        policy.record_applied_order_event(&cancel_rejected("old"));
        assert!(policy.take_shutdown_reason().is_some());
        for _ in 0..3 {
            policy.record_applied_order_event(&cancel_rejected("old"));
        }
        assert!(policy.stop_reason().is_some());
    }

    #[test]
    fn already_filled_cancel_rejects_wait_for_the_fill_instead_of_counting() {
        let already_filled = |internal_order_id: &str| OrderEvent::CancelRejected {
            timestamp: 0,
            internal_order_id: internal_order_id.into(),
            reason: RejectReason::OrderAlreadyFilled,
            transaction_hash: Some("0xcancel".to_owned()),
        };
        let mut policy = CancelRejectPolicy::default();
        policy.record_applied_order_event(&already_filled("picked"));
        policy.record_applied_order_event(&already_filled("missed"));
        let start = Instant::now();
        assert!(policy.counts.is_empty());

        // A picked-off order whose fill arrives 16 s late, as KURU2's did,
        // leaves PendingFill and is forgotten.
        let waiting = |internal_order_id: &InternalOrderId| internal_order_id.as_str() == "missed";
        policy.check_filled_unconfirmed(start + Duration::from_secs(16), waiting);
        policy.check_filled_unconfirmed(start + Duration::from_secs(59), waiting);
        assert!(policy.take_shutdown_reason().is_none());

        // A fill that never arrives: the position is wrong, so shut down, even
        // though nothing about the order happens after the one reject.
        policy.check_filled_unconfirmed(start + Duration::from_secs(61), waiting);
        assert_eq!(
            policy.take_shutdown_reason(),
            Some("fill_unconfirmed internal_order_id=missed seconds=60".to_owned())
        );
        assert!(policy.stop_reason().is_none());
    }

    #[test]
    fn cancel_reject_policy_escalates_only_applied_rejects() {
        let mut policy = CancelRejectPolicy::default();
        policy.record_cycles(&[order_event_cycle(None)]);
        assert!(policy.take_shutdown_reason().is_none());

        policy.record_cycles(&[order_event_cycle(Some(cancel_rejected("client-1")))]);
        policy.record_cycles(&[order_event_cycle(Some(cancel_rejected("client-1")))]);
        assert!(policy.take_shutdown_reason().is_none());

        policy.record_cycles(&[order_event_cycle(Some(cancel_rejected("client-1")))]);
        assert_eq!(
            policy.take_shutdown_reason(),
            Some("cancel_rejected_threshold internal_order_id=client-1 rejects=3".to_owned())
        );
        assert!(policy.stop_reason().is_none());

        policy.record_cycles(&[
            order_event_cycle(Some(cancel_rejected("client-1"))),
            order_event_cycle(Some(cancel_rejected("client-1"))),
            order_event_cycle(Some(cancel_rejected("client-1"))),
        ]);
        assert_eq!(
            policy.stop_reason(),
            Some("cancel_rejected_limit internal_order_id=client-1 rejects=6".to_owned())
        );
    }

    #[test]
    fn order_event_diagnostics_count_applied_fills_and_rejects() {
        let filled = |price: f64, quantity: f64| OrderEvent::Filled {
            timestamp: 10,
            internal_order_id: "client-1".into(),
            fill_id: "fill-1".to_owned(),
            liquidity: algo_mm_execution::FillLiquidity::Passive,
            side: algo_mm_core::Side::Buy,
            price,
            quantity,
            fee_quote: 0.0,
            transaction_hash: None,
            left_book: false,
        };
        let mut diagnostics = strategy_control::StrategyActionDiagnostics::default();
        for cycle in [
            order_event_cycle(Some(filled(2.0, 3.0))),
            order_event_cycle(None),
            order_event_cycle(Some(cancel_rejected("client-1"))),
            order_event_cycle(Some(OrderEvent::CancelRejected {
                timestamp: 10,
                internal_order_id: "client-1".into(),
                reason: RejectReason::BatchRolledBack,
                transaction_hash: None,
            })),
            order_event_cycle(Some(filled(4.0, 0.5))),
            order_event_cycle(Some(OrderEvent::Rejected {
                timestamp: 10,
                internal_order_id: "client-2".into(),
                reason: RejectReason::PostOnlyWouldCross("post-only order would cross".to_owned()),
                transaction_hash: None,
            })),
        ] {
            record_order_event_diagnostics(&mut diagnostics, &cycle);
        }
        assert_eq!(diagnostics.fills, 2);
        assert_eq!(diagnostics.fill_volume_quote, 8.0);
        // A cancel the venue refused is not a rejected order.
        assert_eq!(diagnostics.rejects, 1);
        // It is a cancel reject, unless its batch rolled back.
        assert_eq!(diagnostics.cancel_rejects, 1);
    }

    #[test]
    fn rejects_missing_mode() {
        let error = CliArgs::parse([
            "--config".to_owned(),
            "bot.json".to_owned(),
            "--strategy".to_owned(),
            "strategy.json".to_owned(),
        ])
        .unwrap_err();

        assert!(error.to_string().contains("choose exactly one mode"));
    }

    #[test]
    fn rejects_missing_strategy_path() {
        let error = CliArgs::parse([
            "--config".to_owned(),
            "bot.json".to_owned(),
            "--validate-only".to_owned(),
        ])
        .unwrap_err();

        assert!(error.to_string().contains("missing --strategy <PATH>"));
    }

    #[test]
    fn rejects_removed_venue_live_flags() {
        for flag in ["--kuru-live", "--crystal-live"] {
            let error = CliArgs::parse([
                "--config".to_owned(),
                "bot.json".to_owned(),
                "--strategy".to_owned(),
                "strategy.json".to_owned(),
                flag.to_owned(),
            ])
            .unwrap_err();
            assert!(error.to_string().contains("use --live"), "{flag}: {error}");
        }
    }

    /// Validation and a dry run must not need RPC, keys, or funding.
    #[test]
    fn crystal_config_validates_and_dry_runs_offline() {
        let dir = test_dir("crystal-dry-run");
        assert_validates_and_dry_runs_offline(
            &dir,
            &crystal_runtime_config_json(),
            &crystal_strategy_json(),
        );
    }

    /// Nor a connection to Perpl: the market ID lookup and the chain's units
    /// wait for --live.
    #[test]
    fn perpl_config_validates_and_dry_runs_offline() {
        let dir = test_dir("perpl-dry-run");
        let config = format!(
            r#"{{
              "strategy_id": "Strategy:perpl",
              "venue": {{
                "type": "Perpl",
                "instrument": "PERPL.MONAUSDP",
                "tick_size": 0.000001,
                "leverage": 5,
                "max_order_quantity": 10000,
                "max_order_quote_notional": 200
              }}
            }}"#
        );
        let strategy = crystal_strategy_json().replace("CRYSTAL.MONUSDC", "PERPL.MONAUSDP");
        assert_validates_and_dry_runs_offline(&dir, &config, &strategy);
    }

    /// Nor a connection to HelloTrade or a key.
    #[test]
    fn hellotrade_config_validates_and_dry_runs_offline() {
        let dir = test_dir("hellotrade-dry-run");
        let config = format!(
            r#"{{
              "strategy_id": "Strategy:hellotrade",
              "venue": {{
                "type": "HelloTrade",
                "instrument": "HELLOTRADE.BTCUSDCP",
                "tick_size": 0.5,
                "native_id": "BTC",
                "leverage": 5,
                "max_order_quantity": 0.01,
                "max_order_quote_notional": 1000
              }}
            }}"#
        );
        let strategy = strategy_json().replace("KURU2.XAUT0USDC", "HELLOTRADE.BTCUSDCP");
        assert_validates_and_dry_runs_offline(&dir, &config, &strategy);
    }

    fn assert_validates_and_dry_runs_offline(
        dir: &std::path::Path,
        runtime_json: &str,
        strategy_json: &str,
    ) {
        let config = dir.join("runtime.json");
        let strategy = dir.join("strategy.json");
        fs::write(&config, runtime_json).unwrap();
        fs::write(&strategy, strategy_json).unwrap();
        let base = [
            "--config".to_owned(),
            config.to_string_lossy().into_owned(),
            "--strategy".to_owned(),
            strategy.to_string_lossy().into_owned(),
        ];
        for (mode, expected) in [
            ("--validate-only", "valid runtime config"),
            ("--dry-run", "dry-run runtime assembled"),
        ] {
            let output = run(base.iter().cloned().chain([mode.to_owned()])).unwrap();
            assert!(output.starts_with(expected), "{mode}: {output}");
        }
    }

    fn crystal_runtime_config_json() -> String {
        format!(
            r#"{{
              "strategy_id": "Strategy:crystal",
              "venue": {{
                "type": "Crystal",
                "instrument": "CRYSTAL.MONUSDC",
                "tick_size": 0.000001,
                "market_address": "0x39fAE95717cfD4bdA22317F1c124660A166b6BEc",
                "deposited_balances": true,
                "max_order_quantity": 500,
                "max_order_quote_notional": 20
              }}
            }}"#
        )
    }

    fn crystal_strategy_json() -> String {
        strategy_json()
            .replace("KURU2.XAUT0USDC", "CRYSTAL.MONUSDC")
            .replace(
                "\"price_change_mode\": \"cancel_and_submit\"",
                "\"price_change_mode\": \"cancel_and_submit\",\n              \"post_only\": true",
            )
    }

    #[test]
    fn rejects_conflicting_modes() {
        let error = CliArgs::parse([
            "--config".to_owned(),
            "bot.json".to_owned(),
            "--validate-only".to_owned(),
            "--dry-run".to_owned(),
        ])
        .unwrap_err();

        assert!(error.to_string().contains("choose only one mode"));
    }

    #[test]
    fn rejects_start_stopped_flag() {
        let error = CliArgs::parse([
            "--config".to_owned(),
            "bot.json".to_owned(),
            "--strategy".to_owned(),
            "strategy.json".to_owned(),
            "--live".to_owned(),
            "--start-stopped".to_owned(),
        ])
        .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("unknown argument --start-stopped")
        );
    }

    #[test]
    fn rejects_invalid_prod_strategy_id() {
        let error = CliArgs::parse([
            "--config".to_owned(),
            "bot.json".to_owned(),
            "--dry-run".to_owned(),
            "--prod-strategy-id".to_owned(),
            "prod".to_owned(),
        ])
        .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("--prod-strategy-id requires an unsigned integer")
        );
    }

    fn cancel_request(
        internal_order_id: impl Into<InternalOrderId>,
        venue_order_id: impl Into<VenueOrderId>,
    ) -> CancelOrderRequest {
        CancelOrderRequest {
            timestamp: 10,
            internal_order_id: internal_order_id.into(),
            venue_order_id: Some(venue_order_id.into()),
            actor_id: "Quoter:q".into(),
            instrument: "KURU2.TEST".into(),
            side: algo_mm_core::Side::Buy,
        }
    }

    fn cancel_rejected(internal_order_id: impl Into<InternalOrderId>) -> OrderEvent {
        OrderEvent::CancelRejected {
            timestamp: 10,
            internal_order_id: internal_order_id.into(),
            reason: RejectReason::Reverted("execution reverted".to_owned()),
            transaction_hash: Some("0xcancel".to_owned()),
        }
    }

    fn order_event_cycle(applied_order_event: Option<OrderEvent>) -> StrategyEngineOrderEventCycle {
        StrategyEngineOrderEventCycle {
            response_order_event: applied_order_event.clone(),
            applied_order_event,
            metrics: None,
            response_bbo: None,
            order_intents: Vec::new(),
            order_requests: Vec::new(),
            action_records: Vec::new(),
            fill_record: None,
        }
    }

    pub(super) fn runtime_config_json() -> &'static str {
        r#"
        {
          "strategy_id": "Strategy:test",
          "venue": {
            "type": "Kuru2",
            "instrument": "KURU2.XAUT0USDC",
            "tick_size": 0.000001,
            "market_address": "0xmarket",
            "order_entry": "direct"
          },
          "strategy": {
            "actors": [
              {
                "id": "Quoter:q",
                "type": "Quoter",
                "valuation": "Midpoint:fair",
                "instrument": "KURU2.XAUT0USDC",
                "quantity": 0.05,
                "iterations_widen": 4,
                "iterations_max": 8,
                "baseline_edge_bps": 2,
                "prop_skew_entry": 0.3,
                "prop_skew_exit": 0.15,
                "prop_maintain": 0.1,
                "price_change_mode": "cancel_and_submit"
              }
            ],
            "signals": [
              {
                "id": "Midpoint:fair",
                "type": "Midpoint",
                "instrument": "KURU2.XAUT0USDC"
              }
            ],
            "feeds": [
              {"instrument": "KURU2.XAUT0USDC"},
              {"instrument": "OKX.XAUUSDTP"},
              {"instrument": "BINANCE.XAUTUSDTP"}
            ],
            "pnl_mark_signal": "Midpoint:fair",
            "pnl_monitor_params": {
              "drawdown_reduce": 500,
              "drawdown_shutdown": 1000
            }
          }
        }
        "#
    }

    fn runtime_config_with_strategy_path_json() -> &'static str {
        r#"
        {
          "strategy_id": "Strategy:test",
          "venue": {
            "type": "Kuru2",
            "instrument": "KURU2.XAUT0USDC",
            "tick_size": 0.000001,
            "market_address": "0xmarket",
            "order_entry": "direct"
          },
          "strategy_path": "strategy.json"
        }
        "#
    }

    fn runtime_config_without_strategy_json() -> &'static str {
        r#"
        {
          "strategy_id": "Strategy:test",
          "venue": {
            "type": "Kuru2",
            "instrument": "KURU2.XAUT0USDC",
            "tick_size": 0.000001,
            "market_address": "0xmarket",
            "order_entry": "direct"
          }
        }
        "#
    }

    fn strategy_json() -> &'static str {
        r#"
        {
          "actors": [
            {
              "id": "Quoter:q",
              "type": "Quoter",
              "valuation": "Midpoint:fair",
              "instrument": "KURU2.XAUT0USDC",
              "quantity": 0.05,
              "iterations_widen": 4,
              "iterations_max": 8,
              "baseline_edge_bps": 2,
              "prop_skew_entry": 0.3,
              "prop_skew_exit": 0.15,
              "prop_maintain": 0.1,
              "price_change_mode": "cancel_and_submit"
            }
          ],
          "signals": [
            {
              "id": "Midpoint:fair",
              "type": "Midpoint",
              "instrument": "KURU2.XAUT0USDC"
            }
          ],
          "feeds": [
            {"instrument": "KURU2.XAUT0USDC"},
            {"instrument": "OKX.XAUUSDTP"},
            {"instrument": "BINANCE.XAUTUSDTP"}
          ],
          "pnl_mark_signal": "Midpoint:fair",
          "pnl_monitor_params": {
            "drawdown_reduce": 500,
            "drawdown_shutdown": 1000
          }
        }
        "#
    }

    fn test_dir(name: &str) -> PathBuf {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("algo-mm-{name}-{id}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
