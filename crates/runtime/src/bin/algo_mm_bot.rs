use algo_mm_config::{RuntimeConfig, VenueConfig};
use algo_mm_core::{ActionLifecycleTimestamps, ClientOrderId, InstrumentId, VenueOrderId};
use algo_mm_engine::{
    ClockTick, EventLoopClockConfig, EventLoopHandler, MarketDataEngine, MarketDataPacket,
    VenueEventLoop,
};
use algo_mm_execution::{
    BatchSendError, CANCEL_BATCH_ROLLBACK_REASON, CancelOrderRequest, ExecutionError,
    ExecutionVenue, ModifyOrderRequest, OrderEvent, OrderManager, OrderRequest, SubmitOrderRequest,
    TimedActionLifecycle, TimedOrderEvent,
};
use algo_mm_market_data::live_consume::{
    EnvelopeMeta, NatsClient, market_data_subject_for_instrument, parse_market_data_envelope,
};
use algo_mm_market_data::live_publish::nats_addr_from_url;
use algo_mm_post_trade::{ActionRecord, ActionType};
use algo_mm_runtime::{
    RuntimeBuildError, RuntimePostTradeSink, build_guarded_kuru_runner_with_prod_strategy_id,
    build_kuru_market, build_strategy_engine_with_prod_strategy_id, kuru2_account_id,
    open_post_trade_sink, process_kuru_market_data_order_fills,
};
use algo_mm_signals::SignalRegistry;
use algo_mm_strategy::{
    StrategyEngine, StrategyEngineCycle, StrategyEngineOrderEventCycle, StrategyMetrics,
    StrategyMode, StrategyRunner, StrategyRunnerError,
};
use algo_mm_venues::kuru::v2::{Kuru2Gas, fetch_kuru2_params};
use algo_mm_venues::kuru::{
    GuardedKuruExecutionClient, KuruAsyncExecutionClient, KuruCancelOrderRequest, KuruClientError,
    KuruExecutionClient, KuruExecutionVenue, KuruIocOrderRequest, KuruLimitOrderRequest,
    KuruMarket, KuruModifyOrderRequest, KuruOrderBookParams, KuruOrderEvent, KuruProtocol,
    KuruRpcTransactionClient,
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

#[path = "algo_mm_bot/crystal_live.rs"]
mod crystal_live;
#[path = "algo_mm_bot/kuru_live.rs"]
mod kuru_live;
#[path = "algo_mm_bot/live.rs"]
mod live;
#[path = "algo_mm_bot/strategy_control.rs"]
mod strategy_control;

use crystal_live::crystal_live_runtime;
#[cfg(test)]
use kuru_live::KuruLiveSafetyVenue;
use kuru_live::{kuru_live_runtime, kuru2_live_runtime};
use live::run_live;
#[cfg(test)]
use live::{CancelRejectPolicy, live_error_after_shutdown_result};

const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(250);
const STRATEGY_STATUS_INTERVAL: Duration = Duration::from_millis(250);
const LIVE_NATS_POLL_TIMEOUT: Duration = Duration::from_millis(100);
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

    match args.mode {
        CliMode::ValidateOnly => Ok(format!(
            "valid runtime config: {}",
            args.config_path.to_string_lossy()
        )),
        CliMode::DryRun => {
            let sink = open_post_trade_sink(&config)?;
            match &config.venue {
                // KURU2's market, account, and slots are read from chain, which
                // a dry run does not need; the order mapping is Kuru's either way.
                VenueConfig::Kuru(_) | VenueConfig::Kuru2(_) => {
                    let _runner = build_guarded_kuru_runner_with_prod_strategy_id(
                        &config,
                        NoopKuruClient,
                        sink,
                        &SignalRegistry::with_builtins(),
                        args.prod_strategy_id,
                    )?;
                }
                // Assembling the venue means RPC startup checks, which a dry run
                // must not need; build the strategy engine only.
                VenueConfig::Crystal(_) => {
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
        CliMode::ShadowLive(settings) => {
            run_shadow_live(&config, &args.config_path, args.prod_strategy_id, settings)
        }
        // The config names the venue, so it alone picks order entry and fill
        // handling; the command line only says "trade".
        CliMode::Live(settings) => match &config.venue {
            VenueConfig::Kuru(_) => run_live(
                &config,
                &args.config_path,
                args.prod_strategy_id,
                settings,
                |sink| kuru_live_runtime(&config, sink, args.prod_strategy_id),
            ),
            VenueConfig::Kuru2(_) => run_live(
                &config,
                &args.config_path,
                args.prod_strategy_id,
                settings,
                |sink| kuru2_live_runtime(&config, sink, args.prod_strategy_id),
            ),
            VenueConfig::Crystal(_) => run_live(
                &config,
                &args.config_path,
                args.prod_strategy_id,
                settings,
                |sink| crystal_live_runtime(&config, sink, args.prod_strategy_id),
            ),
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
    mode: CliMode,
    prod_strategy_id: u64,
}

impl CliArgs {
    fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, CliError> {
        let mut config_path = None;
        let mut strategy_path = None;
        let mut secrets_env_path = None;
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
        let mut strategy_log_dir = None;
        let mut initial_strategy_mode = Some(StrategyMode::Stopped);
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
                "--strategy-log-dir" => {
                    strategy_log_dir = Some(PathBuf::from(next_cli_value(
                        &mut args,
                        "--strategy-log-dir",
                    )?));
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
            let nats_addr = nats_addr_from_url(&nats_label).map_err(|error| {
                CliError::Usage(format!("invalid NATS address {nats_label}: {error}"))
            })?;
            let settings = ShadowLiveSettings {
                nats_label,
                nats_addr,
                subjects,
                max_messages,
                status_every_messages,
                strategy_status_subject,
                strategy_control_subject,
                strategy_log_dir,
                initial_strategy_mode,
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ShadowLiveSettings {
    nats_label: String,
    nats_addr: String,
    subjects: Vec<String>,
    max_messages: Option<u64>,
    status_every_messages: u64,
    strategy_status_subject: Option<String>,
    strategy_control_subject: Option<String>,
    /// `--strategy-log-dir` as given: unset means the default beside the
    /// post-trade output, `none` means no file.
    strategy_log_dir: Option<PathBuf>,
    initial_strategy_mode: Option<StrategyMode>,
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
    "usage: algo_mm_bot --config <RUNTIME_JSON> --strategy <STRATEGY_JSON> [--secrets-env PATH] [--prod-strategy-id ID] (--validate-only | --dry-run | --shadow-live | --live [--nats-url URL] [--subject SUBJECT]... [--max-messages N] [--initial-strategy-mode MODE] [--strategy-status-subject SUBJECT] [--strategy-control-subject SUBJECT] [--strategy-log-dir DIR|none])"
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
) -> Result<String, CliError> {
    let sink = open_post_trade_sink(config)?;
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

    println!(
        "shadow-live connecting to {} subscribed to {}",
        settings.nats_label,
        subjects.join(",")
    );
    let mut client = NatsClient::connect(&settings.nats_addr, "algo-mm-shadow-bot", &subjects)
        .map_err(|error| CliError::Shadow(format!("{error:#}")))?;
    let mut stats = ShadowLiveStats::default();
    let comms = start_strategy_comms(config, prod_strategy_id, &settings)?;
    runtime.strategy_log.attach(&comms);
    runtime.publish_status_force(&comms, now_timestamp_ns());

    // However the loop ends, the strategy log's tail is only worth having if it
    // goes out before the process does.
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
        let Some(message) = client
            .next_message_timeout(LIVE_NATS_POLL_TIMEOUT)
            .map_err(|error| CliError::Shadow(format!("{error:#}")))?
        else {
            continue;
        };
        let packet_receive_ts = now_timestamp_ns();
        stats.messages += 1;

        match parse_market_data_envelope(&message.payload) {
            Ok(Some(envelope)) => {
                stats.record_meta(&envelope.meta);
                if let Some(packet) = envelope.packet {
                    stats.packets += 1;
                    let cycles = runtime
                        .on_envelope_packet(
                            &envelope.meta,
                            packet,
                            action_lifecycle_from_envelope(&envelope.meta, packet_receive_ts),
                        )
                        .map_err(|error| CliError::Shadow(format!("{error:?}")))?;
                    stats.record_market_cycles(&cycles);
                    drain_shadow_venue(runtime, stats)?;
                    runtime.publish_status_if_due(comms, now_timestamp_ns());
                }
            }
            Ok(None) => stats.heartbeats += 1,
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

fn start_strategy_comms(
    config: &RuntimeConfig,
    prod_strategy_id: u64,
    settings: &ShadowLiveSettings,
) -> Result<strategy_control::StrategyComms, CliError> {
    Ok(strategy_control::StrategyComms::start(
        settings.nats_addr.clone(),
        strategy_id_for_config(config)?,
        prod_strategy_id,
        settings.strategy_status_subject.clone(),
        settings.strategy_control_subject.clone(),
        strategy_log_dir(config, settings),
    ))
}

/// Where this run's strategy log file goes. `--strategy-log-dir` wins; `none`
/// turns the file off; otherwise it sits beside the post-trade output, the
/// directory the runtime config already names for this strategy's per-run files.
fn strategy_log_dir(config: &RuntimeConfig, settings: &ShadowLiveSettings) -> Option<PathBuf> {
    match settings.strategy_log_dir.as_deref() {
        Some(dir) if dir == Path::new(strategy_control::NO_LOG_DIR) => None,
        Some(dir) => Some(dir.to_path_buf()),
        None => Some(
            Path::new(config.post_trade.as_ref()?.jsonl_path.as_ref()?)
                .parent()?
                .join("strategy_log"),
        ),
    }
}

fn next_status_snapshot(
    engine: &StrategyEngine,
    last_metrics: Option<StrategyMetrics>,
    status_sequence: &mut u64,
    comms: &strategy_control::StrategyComms,
    timestamp: u64,
    action_diagnostics: strategy_control::StrategyActionDiagnostics,
) -> strategy_control::StrategyStatusSnapshot {
    *status_sequence = status_sequence.saturating_add(1);
    strategy_control::build_status_snapshot(
        engine,
        &comms.context,
        *status_sequence,
        timestamp,
        last_metrics,
        action_diagnostics,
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

fn market_cycle_log_entries(
    cycles: &[StrategyEngineCycle],
) -> Vec<strategy_control::StrategyLogEntry> {
    cycles
        .iter()
        .flat_map(|cycle| strategy_control::action_entries(&cycle.action_records))
        .collect()
}

/// The order event first, then the actions it triggered.
fn order_event_cycle_log_entries(
    cycles: &[StrategyEngineOrderEventCycle],
    orders: &OrderManager,
) -> Vec<strategy_control::StrategyLogEntry> {
    cycles
        .iter()
        .flat_map(|cycle| {
            cycle
                .applied_order_event
                .as_ref()
                .and_then(|event| strategy_control::order_event_entry(event, orders))
                .into_iter()
                .chain(strategy_control::action_entries(&cycle.action_records))
        })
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
            ActionType::Modify => {}
        }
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
    strategy_log: strategy_control::StrategyLog,
    publisher_sequences: PublisherSequences,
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
        let event_loop = VenueEventLoop::live(EventLoopClockConfig::from_signal_configs(
            &config.strategy.signals,
        )?);
        let mut runner = StrategyRunner::new(engine, ShadowExecutionVenue::default(), sink);
        runner.enable_wall_clock_lifecycle_timestamps();
        Ok(Self {
            runner,
            event_loop,
            last_metrics: None,
            status_sequence: 0,
            last_status_publish: None,
            status_dirty: false,
            action_diagnostics: strategy_control::StrategyActionDiagnostics::default(),
            strategy_log: strategy_control::StrategyLog::disabled(),
            publisher_sequences: PublisherSequences::default(),
        })
    }

    /// Apply one envelope's packet, first holding its feed if the envelope
    /// shows a message from the recorder was missed.
    fn on_envelope_packet(
        &mut self,
        meta: &EnvelopeMeta,
        packet: MarketDataPacket,
        action_lifecycle_timestamps: ActionLifecycleTimestamps,
    ) -> Result<Vec<StrategyEngineCycle>, CliError> {
        let mut cycles = Vec::new();
        let mut check = check_sequence_gap(
            &mut self.runner,
            &mut self.publisher_sequences,
            &mut self.strategy_log,
            "shadow-live",
            meta,
            &packet,
        )
        .map_err(CliError::Shadow)?;
        if let Some(cycle) = check.cancel.take() {
            self.status_dirty = true;
            self.record_market_cycles(std::slice::from_ref(&cycle));
            cycles.push(cycle);
        }
        cycles.extend(self.on_market_data_packet(packet, action_lifecycle_timestamps)?);
        if check.report_cleared(
            &self.runner.engine.market_data,
            &mut self.strategy_log,
            "shadow-live",
        ) {
            self.status_dirty = true;
        }
        Ok(cycles)
    }

    fn on_market_data_packet(
        &mut self,
        packet: MarketDataPacket,
        action_lifecycle_timestamps: ActionLifecycleTimestamps,
    ) -> Result<Vec<StrategyEngineCycle>, CliError> {
        let mut cycles = Vec::new();
        let now = now_timestamp_ns();
        if let Some(change) = update_feed_age(&mut self.runner.engine.market_data, &packet, now) {
            println!("shadow-live {}", change.message());
            self.status_dirty = true;
            if matches!(change, FeedAgeChange::Fresh { .. }) {
                self.strategy_log.info(now, change.message());
            } else {
                self.strategy_log.error(now, change.message());
                cycles.push(
                    self.runner
                        .cancel_all_for_stale_feed(now)
                        .map_err(|error| CliError::Shadow(format!("{error:?}")))?,
                );
            }
        }
        let crossed_before = self.runner.engine.crossed_feeds().clone();
        let mut handler = ShadowRuntimeLoopHandler {
            runner: &mut self.runner,
            action_lifecycle_timestamps,
            cycles: Vec::new(),
        };
        let result = self
            .event_loop
            .process_live_packet(packet, &mut handler)
            .map_err(|error| CliError::Shadow(format!("{error:?}")));
        cycles.extend(handler.cycles);
        // Reported even if the packet failed, since a resync may have applied.
        let resyncs = self.runner.engine.market_data.take_packet_resyncs();
        log_recorder_resyncs(&mut self.strategy_log, "shadow-live", now, &resyncs);
        result?;
        for change in feed_cross_changes(&self.runner.engine, &crossed_before) {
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
            self.runner.engine.strategy.state.mode = mode;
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
        for cycle in cycles {
            record_action_diagnostics(&mut self.action_diagnostics, &cycle.action_records);
            self.last_metrics = cycle.metrics;
        }
        self.strategy_log.publish(market_cycle_log_entries(cycles));
    }

    fn record_order_event_cycles(&mut self, cycles: &[StrategyEngineOrderEventCycle]) {
        if order_event_cycles_change_order_state(cycles) {
            self.status_dirty = true;
        }
        for cycle in cycles {
            record_action_diagnostics(&mut self.action_diagnostics, &cycle.action_records);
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
    action_lifecycle_timestamps: ActionLifecycleTimestamps,
    cycles: Vec<StrategyEngineCycle>,
}

impl EventLoopHandler for ShadowRuntimeLoopHandler<'_> {
    type Error = CliError;

    fn on_clock_tick(&mut self, tick: ClockTick) -> Result<(), Self::Error> {
        if tick.time_clock {
            self.cycles.push(
                self.runner
                    .on_time_clock(tick.timestamp_ns)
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

/// Data that arrives older than this marks its feed stale, and so invalid,
/// until an update younger than this arrives.
const STALE_FEED_AGE_NS: u64 = 30_000_000_000;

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
    fn message(&self) -> String {
        match self {
            Self::Stale { instrument, age_ns } => format!(
                "feed {instrument} stale: data arrived {:.1}s old (limit {}s); cancelling open orders and holding until it is fresh",
                *age_ns as f64 / 1e9,
                STALE_FEED_AGE_NS / 1_000_000_000
            ),
            Self::Fresh { instrument, age_ns } => format!(
                "feed {instrument} fresh again: data arrived {:.1}s old",
                *age_ns as f64 / 1e9
            ),
        }
    }
}

/// Mark the packet's feed stale or fresh by how old its data is on arrival:
/// wall clock minus the packet's timestamp, which is the block time for an
/// on-chain venue and the recorder's receive time for the others. A quiet
/// market sends nothing and so never goes stale; a recorder that has fallen
/// behind delivers old data and does. See docs/architecture/feed-validity.md.
fn update_feed_age(
    market_data: &mut MarketDataEngine,
    packet: &MarketDataPacket,
    now_ns: u64,
) -> Option<FeedAgeChange> {
    let instrument = packet.instrument().clone();
    let age_ns = now_ns.saturating_sub(packet.timestamp());
    let stale = age_ns > STALE_FEED_AGE_NS;
    if !market_data.set_feed_stale(&instrument, stale) {
        return None;
    }
    Some(match stale {
        true => FeedAgeChange::Stale { instrument, age_ns },
        false => FeedAgeChange::Fresh { instrument, age_ns },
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
        /// An order-by-order feed, held until a recorder snapshot shows it
        /// uncrossed rather than until an update uncrosses it.
        until_snapshot: bool,
    },
    Uncrossed {
        instrument: InstrumentId,
    },
}

impl FeedCrossChange {
    fn message(&self) -> String {
        match self {
            Self::Crossed {
                instrument,
                bid,
                ask,
                until_snapshot,
            } => format!(
                "feed {instrument} crossed: best bid {bid} above best ask {ask}; cancelling open orders and holding until {}",
                if *until_snapshot {
                    "a recorder snapshot shows it uncrossed"
                } else {
                    "it uncrosses"
                }
            ),
            Self::Uncrossed { instrument } => format!("feed {instrument} uncrossed"),
        }
    }

    fn is_crossed(&self) -> bool {
        matches!(self, Self::Crossed { .. })
    }
}

/// The feeds that crossed or uncrossed between `before` and the engine's
/// crossed feeds now. The engine cancels the orders; this only reports it.
/// See docs/architecture/feed-validity.md.
fn feed_cross_changes(
    engine: &StrategyEngine,
    before: &BTreeSet<InstrumentId>,
) -> Vec<FeedCrossChange> {
    let after = engine.crossed_feeds();
    let crossed = after.difference(before).map(|instrument| {
        let feed = &engine.market_data.feeds[instrument];
        FeedCrossChange::Crossed {
            instrument: instrument.clone(),
            bid: feed.best_bid().map_or(f64::NAN, |level| level.price),
            ask: feed.best_ask().map_or(f64::NAN, |level| level.price),
            until_snapshot: engine.market_data.feed_is_held_until_snapshot(instrument),
        }
    });
    let uncrossed = before
        .difference(after)
        .map(|instrument| FeedCrossChange::Uncrossed {
            instrument: instrument.clone(),
        });
    crossed.chain(uncrossed).collect()
}

/// A feed that missed a message from its recorder, found by its publisher
/// sequence. The on-chain recorders (Kuru, KURU2, Crystal, Perpl, Drake)
/// number each market's messages from 0 within a session.
#[derive(Debug, PartialEq)]
enum SequenceGap {
    Missed {
        instrument: InstrumentId,
        after: u64,
        at: u64,
    },
    NewSession {
        instrument: InstrumentId,
    },
}

impl SequenceGap {
    fn instrument(&self) -> &InstrumentId {
        match self {
            Self::Missed { instrument, .. } | Self::NewSession { instrument } => instrument,
        }
    }

    fn message(&self) -> String {
        let hold = "cancelling open orders and holding until the next recorder snapshot";
        match self {
            Self::Missed {
                instrument,
                after,
                at,
            } => format!(
                "feed {instrument} missed {} message(s) from its recorder (publisher sequence {at} after {after}); {hold}",
                at - after - 1
            ),
            Self::NewSession { instrument } => {
                format!("feed {instrument} recorder restarted; {hold}")
            }
        }
    }
}

/// The last publisher sequence and session seen per feed.
#[derive(Default)]
struct PublisherSequences {
    last: BTreeMap<InstrumentId, (String, u64)>,
}

impl PublisherSequences {
    fn observe(&mut self, meta: &EnvelopeMeta) -> Option<SequenceGap> {
        let (Some(at), Some(session)) = (meta.publisher_sequence, &meta.publisher_session_id)
        else {
            return None;
        };
        // Updated in place, so only a feed's first message or a new session
        // allocates.
        let Some((last_session, last)) = self.last.get_mut(&meta.instrument) else {
            self.last
                .insert(meta.instrument.clone(), (session.clone(), at));
            return None;
        };
        if last_session != session {
            last_session.clone_from(session);
            *last = at;
            return Some(SequenceGap::NewSession {
                instrument: meta.instrument.clone(),
            });
        }
        // A repeat or reorder changes nothing; NATS keeps a subject in order.
        if at <= *last {
            return None;
        }
        let after = std::mem::replace(last, at);
        (at > after + 1).then(|| SequenceGap::Missed {
            instrument: meta.instrument.clone(),
            after,
            at,
        })
    }
}

/// Check a packet's envelope for a missed message. A gap on a feed built
/// from recorder snapshots holds it invalid until the next recorder snapshot
/// and is returned, for the caller to log and cancel open orders. A packet
/// that is itself a recorder snapshot restores the book, so it needs no hold.
/// Other feeds are not tracked at all. See docs/architecture/feed-validity.md.
fn hold_feed_on_sequence_gap(
    market_data: &mut MarketDataEngine,
    sequences: &mut PublisherSequences,
    meta: &EnvelopeMeta,
    packet: &MarketDataPacket,
) -> Option<SequenceGap> {
    let restores_book = || {
        packet
            .updates()
            .iter()
            .any(|update| update.is_recorder_book_snapshot())
    };
    // A feed's first recorder snapshot arrives before the engine knows the
    // feed is built from them, and sets the baseline.
    if !market_data.is_recorder_snapshot_feed(&meta.instrument) && !restores_book() {
        return None;
    }
    let gap = sequences.observe(meta)?;
    if restores_book() {
        return None;
    }
    market_data
        .mark_sequence_gap(gap.instrument())
        .then_some(gap)
}

/// What the sequence-gap check did before a packet was applied, shared by
/// the live and shadow runtimes.
struct SequenceGapCheck {
    /// The cancel-all cycle for a gap this envelope revealed.
    cancel: Option<StrategyEngineCycle>,
    /// The packet's feed, if it was held for a gap going into the packet.
    held: Option<InstrumentId>,
}

impl SequenceGapCheck {
    /// After the packet is applied: if it lifted its feed's hold (a recorder
    /// snapshot), log that. Returns whether it did.
    fn report_cleared(
        &self,
        market_data: &MarketDataEngine,
        strategy_log: &mut strategy_control::StrategyLog,
        log_prefix: &str,
    ) -> bool {
        let Some(instrument) = &self.held else {
            return false;
        };
        if market_data.feed_has_sequence_gap(instrument) {
            return false;
        }
        let message = sequence_gap_cleared_message(market_data, instrument);
        println!("{log_prefix} {message}");
        strategy_log.info(now_timestamp_ns(), message);
        true
    }
}

/// Before a packet is applied: hold its feed if the envelope shows a missed
/// message, logging the gap and cancelling every open order. The caller
/// records the cancel cycle and calls [`SequenceGapCheck::report_cleared`]
/// once the packet is applied.
fn check_sequence_gap<V: ExecutionVenue>(
    runner: &mut StrategyRunner<V, RuntimePostTradeSink>,
    sequences: &mut PublisherSequences,
    strategy_log: &mut strategy_control::StrategyLog,
    log_prefix: &str,
    meta: &EnvelopeMeta,
    packet: &MarketDataPacket,
) -> Result<SequenceGapCheck, String> {
    let mut cancel = None;
    if let Some(gap) =
        hold_feed_on_sequence_gap(&mut runner.engine.market_data, sequences, meta, packet)
    {
        let now = now_timestamp_ns();
        println!("{log_prefix} {}", gap.message());
        strategy_log.error(now, gap.message());
        cancel = Some(
            runner
                .cancel_all_for_sequence_gap(now)
                .map_err(|error| format!("{error:?}"))?,
        );
    }
    let instrument = packet.instrument();
    let held = runner
        .engine
        .market_data
        .feed_has_sequence_gap(instrument)
        .then(|| instrument.clone());
    Ok(SequenceGapCheck { cancel, held })
}

/// The log line for a feed whose sequence-gap hold a recorder snapshot
/// lifted. The snapshot can leave the feed invalid for another reason, such
/// as a crossed book, and then the line says so rather than claim recovery.
fn sequence_gap_cleared_message(
    market_data: &MarketDataEngine,
    instrument: &InstrumentId,
) -> String {
    if market_data.feed_is_valid(instrument) {
        return format!(
            "feed {instrument} recovered at a recorder snapshot after missing messages"
        );
    }
    let reason = if market_data.feed_is_crossed(instrument) {
        "crossed"
    } else if market_data.feed_is_stale(instrument) {
        "stale"
    } else {
        "invalid"
    };
    format!(
        "feed {instrument} resynced at a recorder snapshot after missing messages but is still {reason}; orders stay cancelled"
    )
}

/// Log each feed a recorder snapshot resynced, under the runtime's `prefix`.
/// The engine has already replaced the book; a resync means an update was
/// missed or misread on the way from the recorder.
fn log_recorder_resyncs(
    strategy_log: &mut strategy_control::StrategyLog,
    prefix: &str,
    now: u64,
    instruments: &[InstrumentId],
) {
    for instrument in instruments {
        let message = format!(
            "feed {instrument} resynced from a recorder snapshot: the book had drifted from the recorder's"
        );
        println!("{prefix} {message}");
        strategy_log.error(now, message);
    }
}

fn shadow_subjects(
    config: &RuntimeConfig,
    configured_subjects: &[String],
) -> Result<Vec<String>, CliError> {
    if !configured_subjects.is_empty() {
        return Ok(configured_subjects.to_vec());
    }

    let mut subjects = Vec::new();
    for feed in &config.strategy.feeds {
        let Some(instrument) = feed.params.get("instrument").and_then(Value::as_str) else {
            return Err(CliError::Shadow(
                "strategy feed is missing string instrument".to_owned(),
            ));
        };
        subjects.push(market_data_subject_for_instrument(
            &InstrumentId::from(instrument),
            "default",
        ));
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

    fn status_line(&self, post_trade: algo_mm_post_trade::AsyncPostTradeMetrics) -> String {
        let feeds = self
            .last_event_ts_by_instrument
            .iter()
            .map(|(instrument, timestamp)| format!("{instrument}:{timestamp}"))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "shadow-live messages={} packets={} heartbeats={} bad_envelopes={} market_cycles={} order_event_cycles={} order_requests={} action_records={} fills={} post_trade_enqueued={} post_trade_dropped_full={} post_trade_dropped_disconnected={} post_trade_write_errors={} last_event_ts=[{}]",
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

    fn modify_order(&mut self, _request: KuruModifyOrderRequest) -> Result<(), KuruClientError> {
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
        let client_order_id = request.client_order_id;
        let time_in_force = request.time_in_force;
        self.events.push_back(OrderEvent::Accepted {
            timestamp,
            client_order_id: client_order_id.clone(),
            venue_order_id,
            transaction_hash: None,
        });
        if time_in_force == algo_mm_core::TimeInForce::Ioc {
            self.events.push_back(OrderEvent::Expired {
                timestamp,
                client_order_id,
                transaction_hash: None,
            });
        }
        Ok(())
    }

    fn modify(&mut self, request: ModifyOrderRequest) -> Result<(), ExecutionError> {
        self.events.push_back(OrderEvent::ModifyAccepted {
            timestamp: request.timestamp,
            client_order_id: request.client_order_id,
            price: request.price,
            quantity: request.quantity,
            transaction_hash: None,
        });
        Ok(())
    }

    fn cancel(&mut self, request: CancelOrderRequest) -> Result<(), ExecutionError> {
        self.events.push_back(OrderEvent::CancelAccepted {
            timestamp: request.timestamp,
            client_order_id: request.client_order_id,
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
                mode: CliMode::ValidateOnly,
                prod_strategy_id: 0,
            }
        );
    }

    #[test]
    fn parses_dry_run_args() {
        assert_eq!(
            CliArgs::parse([
                "--dry-run".to_owned(),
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
                mode: CliMode::DryRun,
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
                "md.kuru.xaut0usdc.default".to_owned(),
                "--max-messages".to_owned(),
                "10".to_owned(),
                "--status-every-messages".to_owned(),
                "5".to_owned(),
            ])
            .unwrap(),
            CliArgs {
                config_path: PathBuf::from("bot.json"),
                strategy_path: PathBuf::from("strategy.json"),
                secrets_env_path: None,
                mode: CliMode::ShadowLive(ShadowLiveSettings {
                    nats_label: "nats://localhost:4223".to_owned(),
                    nats_addr: "localhost:4223".to_owned(),
                    subjects: vec!["md.kuru.xaut0usdc.default".to_owned()],
                    max_messages: Some(10),
                    status_every_messages: 5,
                    strategy_status_subject: None,
                    strategy_control_subject: None,
                    strategy_log_dir: None,
                    initial_strategy_mode: Some(StrategyMode::Stopped),
                }),
                prod_strategy_id: 0,
            }
        );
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
                mode: CliMode::Live(ShadowLiveSettings {
                    nats_label: "nats://localhost:4223".to_owned(),
                    nats_addr: "localhost:4223".to_owned(),
                    subjects: Vec::new(),
                    max_messages: Some(10),
                    status_every_messages: 1_000,
                    strategy_status_subject: None,
                    strategy_control_subject: None,
                    strategy_log_dir: None,
                    initial_strategy_mode: Some(StrategyMode::Stopped),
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
    fn parses_initial_strategy_mode_normal_for_live_mode() {
        assert_eq!(
            CliArgs::parse([
                "--config".to_owned(),
                "bot.json".to_owned(),
                "--strategy".to_owned(),
                "strategy.json".to_owned(),
                "--live".to_owned(),
                "--initial-strategy-mode".to_owned(),
                "normal".to_owned(),
            ])
            .unwrap(),
            CliArgs {
                config_path: PathBuf::from("bot.json"),
                strategy_path: PathBuf::from("strategy.json"),
                secrets_env_path: None,
                mode: CliMode::Live(ShadowLiveSettings {
                    nats_label: "nats://127.0.0.1:4222".to_owned(),
                    nats_addr: "127.0.0.1:4222".to_owned(),
                    subjects: Vec::new(),
                    max_messages: None,
                    status_every_messages: 1_000,
                    strategy_status_subject: None,
                    strategy_control_subject: None,
                    strategy_log_dir: None,
                    initial_strategy_mode: Some(StrategyMode::Normal),
                }),
                prod_strategy_id: 0,
            }
        );
    }

    #[test]
    fn parses_initial_strategy_mode_for_live_mode() {
        assert_eq!(
            CliArgs::parse([
                "--config".to_owned(),
                "bot.json".to_owned(),
                "--strategy".to_owned(),
                "strategy.json".to_owned(),
                "--shadow-live".to_owned(),
                "--initial-strategy-mode".to_owned(),
                "ReducePosition".to_owned(),
            ])
            .unwrap(),
            CliArgs {
                config_path: PathBuf::from("bot.json"),
                strategy_path: PathBuf::from("strategy.json"),
                secrets_env_path: None,
                mode: CliMode::ShadowLive(ShadowLiveSettings {
                    nats_label: "nats://127.0.0.1:4222".to_owned(),
                    nats_addr: "127.0.0.1:4222".to_owned(),
                    subjects: Vec::new(),
                    max_messages: None,
                    status_every_messages: 1_000,
                    strategy_status_subject: None,
                    strategy_control_subject: None,
                    strategy_log_dir: None,
                    initial_strategy_mode: Some(StrategyMode::ReducePosition),
                }),
                prod_strategy_id: 0,
            }
        );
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
                "/data/runtime/kuru_xaut0usdc/qty_0p05_edge_2bps/secrets.env".to_owned(),
                "--live".to_owned(),
            ])
            .unwrap(),
            CliArgs {
                config_path: PathBuf::from("bot.json"),
                strategy_path: PathBuf::from("strategy.json"),
                secrets_env_path: Some(PathBuf::from(
                    "/data/runtime/kuru_xaut0usdc/qty_0p05_edge_2bps/secrets.env"
                )),
                mode: CliMode::Live(ShadowLiveSettings {
                    nats_label: "nats://127.0.0.1:4222".to_owned(),
                    nats_addr: "127.0.0.1:4222".to_owned(),
                    subjects: Vec::new(),
                    max_messages: None,
                    status_every_messages: 1_000,
                    strategy_status_subject: None,
                    strategy_control_subject: None,
                    strategy_log_dir: None,
                    initial_strategy_mode: Some(StrategyMode::Stopped),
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
    fn strategy_log_dir_defaults_beside_the_post_trade_output() {
        let config = RuntimeConfig::from_json(runtime_config_json()).unwrap();
        let mut settings = ShadowLiveSettings::default();

        assert_eq!(
            strategy_log_dir(&config, &settings),
            Some(PathBuf::from("target/strategy_log"))
        );

        settings.strategy_log_dir = Some(PathBuf::from("/data/logs/kuru"));
        assert_eq!(
            strategy_log_dir(&config, &settings),
            Some(PathBuf::from("/data/logs/kuru"))
        );

        settings.strategy_log_dir = Some(PathBuf::from(strategy_control::NO_LOG_DIR));
        assert_eq!(strategy_log_dir(&config, &settings), None);
    }

    #[test]
    fn parses_strategy_log_dir_after_mode_flag() {
        let args = CliArgs::parse([
            "--config".to_owned(),
            "bot.json".to_owned(),
            "--strategy".to_owned(),
            "strategy.json".to_owned(),
            "--live".to_owned(),
            "--strategy-log-dir".to_owned(),
            "/data/logs/kuru".to_owned(),
        ])
        .unwrap();

        let CliMode::Live(settings) = args.mode else {
            panic!("expected live mode");
        };
        assert_eq!(
            settings.strategy_log_dir,
            Some(PathBuf::from("/data/logs/kuru"))
        );
    }

    #[test]
    fn data_older_than_thirty_seconds_marks_its_feed_stale_until_fresh_data_arrives() {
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
            update_feed_age(&mut market_data, &update(STALE_FEED_AGE_NS), now),
            None
        );
        assert_eq!(
            update_feed_age(&mut market_data, &update(STALE_FEED_AGE_NS + 1), now),
            Some(FeedAgeChange::Stale {
                instrument: okx.clone(),
                age_ns: STALE_FEED_AGE_NS + 1,
            })
        );
        assert!(market_data.feed_is_stale(&okx));
        assert!(!market_data.feed_is_valid(&okx));
        // Still old: no change to report.
        assert_eq!(
            update_feed_age(&mut market_data, &update(60_000_000_000), now),
            None
        );
        assert_eq!(
            update_feed_age(&mut market_data, &update(1_000_000_000), now),
            Some(FeedAgeChange::Fresh {
                instrument: okx.clone(),
                age_ns: 1_000_000_000,
            })
        );
        assert!(!market_data.feed_is_stale(&okx));
        // An instrument the strategy has no feed for is never marked.
        let other = MarketDataPacket::book_update(
            "OTHER.TEST",
            algo_mm_feed::BookUpdate::new(1, algo_mm_core::Side::Buy, 1.0, 1.0, 0.0),
        );
        assert_eq!(update_feed_age(&mut market_data, &other, now), None);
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
        let sink = open_post_trade_sink(&config).unwrap();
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

        for instrument in ["OKX.XAUUSDTP", "BINANCE.XAUTUSDTP", "KURU.XAUT0USDC"] {
            runtime
                .on_market_data_packet(snapshot(instrument, 2400.0, 2401.0), lifecycle)
                .unwrap();
        }
        runtime.poll_venue().unwrap();
        assert!(open_orders(&runtime) > 0, "a seeded strategy quotes");

        // The traded book's best bid moves above its best ask.
        let cycles = runtime
            .on_market_data_packet(snapshot("KURU.XAUT0USDC", 2402.0, 2401.0), lifecycle)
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

        // A reference feed moving quotes nothing while the book is crossed.
        runtime
            .on_market_data_packet(snapshot("OKX.XAUUSDTP", 2405.0, 2406.0), lifecycle)
            .unwrap();
        runtime.poll_venue().unwrap();
        assert_eq!(open_orders(&runtime), 0, "nothing is quoted while crossed");

        // An uncrossed book releases the hold.
        runtime
            .on_market_data_packet(snapshot("KURU.XAUT0USDC", 2400.0, 2401.0), lifecycle)
            .unwrap();
        runtime.poll_venue().unwrap();
        assert!(runtime.runner.engine.feeds_valid());
        assert!(open_orders(&runtime) > 0, "the strategy quotes again");
    }

    pub(super) fn envelope_meta(instrument: &str, session: &str, sequence: u64) -> EnvelopeMeta {
        EnvelopeMeta {
            feed_id: format!("{instrument}.default"),
            exchange: "kuru".to_owned(),
            instrument: InstrumentId::from(instrument),
            channel: "default".to_owned(),
            publisher_sequence: Some(sequence),
            publisher_session_id: Some(session.to_owned()),
            event_ts_ns: None,
            received_ts_ns: None,
            normalized_ts_ns: None,
            published_ts_ns: None,
        }
    }

    #[test]
    fn publisher_sequences_report_a_missed_message_or_a_new_session() {
        let mut sequences = PublisherSequences::default();
        let kuru = InstrumentId::from("KURU.MONUSDC");
        let observe = |sequences: &mut PublisherSequences, session, sequence| {
            sequences.observe(&envelope_meta("KURU.MONUSDC", session, sequence))
        };
        assert_eq!(
            observe(&mut sequences, "a", 5),
            None,
            "the first message sets the baseline"
        );
        assert_eq!(observe(&mut sequences, "a", 6), None);
        assert_eq!(observe(&mut sequences, "a", 6), None, "a repeat is ignored");
        assert_eq!(
            observe(&mut sequences, "a", 9),
            Some(SequenceGap::Missed {
                instrument: kuru.clone(),
                after: 6,
                at: 9
            })
        );
        assert_eq!(
            SequenceGap::Missed {
                instrument: kuru.clone(),
                after: 6,
                at: 9
            }
            .message(),
            "feed KURU.MONUSDC missed 2 message(s) from its recorder (publisher sequence 9 after 6); cancelling open orders and holding until the next recorder snapshot"
        );
        assert_eq!(
            observe(&mut sequences, "b", 0),
            Some(SequenceGap::NewSession { instrument: kuru })
        );
        assert_eq!(observe(&mut sequences, "b", 1), None);
        let mut unnumbered = envelope_meta("KURU.MONUSDC", "b", 9);
        unnumbered.publisher_sequence = None;
        assert_eq!(sequences.observe(&unnumbered), None);
    }

    /// A runtime the sequence-gap scenario drives: `ShadowRuntime` here and
    /// `LiveRuntime` in live.rs, which share the gap handling.
    pub(super) trait SequenceGapRuntime {
        fn engine(&mut self) -> &mut StrategyEngine;
        fn apply_envelope(
            &mut self,
            meta: &EnvelopeMeta,
            packet: MarketDataPacket,
        ) -> Vec<StrategyEngineCycle>;
        fn poll(&mut self);
    }

    impl SequenceGapRuntime for ShadowRuntime {
        fn engine(&mut self) -> &mut StrategyEngine {
            &mut self.runner.engine
        }

        fn apply_envelope(
            &mut self,
            meta: &EnvelopeMeta,
            packet: MarketDataPacket,
        ) -> Vec<StrategyEngineCycle> {
            self.on_envelope_packet(meta, packet, ActionLifecycleTimestamps::default())
                .unwrap()
        }

        fn poll(&mut self) {
            self.poll_venue().unwrap();
        }
    }

    pub(super) fn sequence_gap_test_config() -> RuntimeConfig {
        let mut config = RuntimeConfig::from_json(runtime_config_json()).unwrap();
        config
            .strategy
            .pnl_monitor_params
            .pnl_mark_resume_delay_seconds = Some(0.0);
        config
    }

    /// A missed message on a feed built from recorder snapshots cancels every
    /// open order and holds the strategy until the next recorder snapshot,
    /// however many deltas arrive in between. A snapshot that lifts the hold
    /// on a crossed book leaves the feed invalid, and the log line says so.
    /// Level feeds are not checked.
    pub(super) fn sequence_gap_scenario(runtime: &mut impl SequenceGapRuntime) {
        use algo_mm_engine::MarketDataUpdate;
        fn open_orders(engine: &StrategyEngine) -> usize {
            engine
                .order_manager
                .orders()
                .values()
                .filter(|order| order.is_open())
                .count()
        }
        let kuru_id = InstrumentId::from("KURU.XAUT0USDC");
        let book = |instrument: &str, bid: f64, ask: f64| {
            algo_mm_engine::BookSnapshot::new(
                now_timestamp_ns(),
                instrument,
                vec![algo_mm_feed::FeedBookLevel::aggregate(bid, 1.0)],
                vec![algo_mm_feed::FeedBookLevel::aggregate(ask, 1.0)],
            )
        };
        let kuru_snapshot = |bid, ask| {
            MarketDataPacket::single(MarketDataUpdate::recorder_book_snapshot(book(
                "KURU.XAUT0USDC",
                bid,
                ask,
            )))
        };
        let kuru_delta = || {
            MarketDataPacket::single(MarketDataUpdate::book_update(
                "KURU.XAUT0USDC",
                algo_mm_feed::BookUpdate::new(
                    now_timestamp_ns(),
                    algo_mm_core::Side::Buy,
                    2399.0,
                    0.0,
                    1.0,
                ),
            ))
        };
        let kuru = |runtime: &mut _, sequence, packet| {
            SequenceGapRuntime::apply_envelope(
                runtime,
                &envelope_meta("KURU.XAUT0USDC", "s", sequence),
                packet,
            )
        };
        let gap_cancels = |cycles: &[StrategyEngineCycle]| {
            cycles
                .iter()
                .flat_map(|cycle| &cycle.action_records)
                .filter(|record| {
                    record.trigger_type == algo_mm_post_trade::ActionTriggerType::SequenceGap
                })
                .count()
        };

        runtime.engine().strategy.state.mode = StrategyMode::Normal;
        for instrument in ["OKX.XAUUSDTP", "BINANCE.XAUTUSDTP"] {
            // Level feeds skip numbers freely and are never held for it.
            for sequence in [0, 5] {
                let packet = MarketDataPacket::single(MarketDataUpdate::book_snapshot(book(
                    instrument, 2400.0, 2401.0,
                )));
                let cycles =
                    runtime.apply_envelope(&envelope_meta(instrument, "s", sequence), packet);
                assert_eq!(gap_cancels(&cycles), 0);
            }
        }
        kuru(runtime, 0, kuru_snapshot(2400.0, 2401.0));
        kuru(runtime, 1, kuru_delta());
        runtime.poll();
        assert!(
            open_orders(runtime.engine()) > 0,
            "a seeded strategy quotes"
        );

        // Message 2 never arrives.
        let cycles = kuru(runtime, 3, kuru_delta());
        assert!(gap_cancels(&cycles) > 0);
        assert!(
            cycles
                .iter()
                .flat_map(|cycle| &cycle.action_records)
                .all(|record| record.trigger_type
                    == algo_mm_post_trade::ActionTriggerType::SequenceGap)
        );
        runtime.poll();
        assert_eq!(
            open_orders(runtime.engine()),
            0,
            "every open order is cancelled"
        );

        kuru(runtime, 4, kuru_delta());
        runtime.poll();
        assert_eq!(
            open_orders(runtime.engine()),
            0,
            "deltas do not release the hold"
        );
        assert!(!runtime.engine().feeds_valid());

        kuru(runtime, 5, kuru_snapshot(2400.0, 2401.0));
        runtime.poll();
        assert!(runtime.engine().feeds_valid());
        assert_eq!(
            sequence_gap_cleared_message(&runtime.engine().market_data, &kuru_id),
            "feed KURU.XAUT0USDC recovered at a recorder snapshot after missing messages"
        );
        assert!(
            open_orders(runtime.engine()) > 0,
            "the snapshot restores quoting"
        );

        // Message 6 never arrives, and the snapshot after it is crossed.
        let cycles = kuru(runtime, 7, kuru_delta());
        assert!(gap_cancels(&cycles) > 0);
        kuru(runtime, 8, kuru_snapshot(2402.0, 2401.0));
        let market_data = &runtime.engine().market_data;
        assert!(!market_data.feed_has_sequence_gap(&kuru_id));
        assert!(!market_data.feed_is_valid(&kuru_id));
        assert_eq!(
            sequence_gap_cleared_message(market_data, &kuru_id),
            "feed KURU.XAUT0USDC resynced at a recorder snapshot after missing messages but is still crossed; orders stay cancelled"
        );
        kuru(runtime, 9, kuru_snapshot(2400.0, 2401.0));
        assert!(runtime.engine().feeds_valid());
    }

    #[test]
    fn a_sequence_gap_cancels_open_orders_until_the_next_recorder_snapshot() {
        let config = sequence_gap_test_config();
        let sink = open_post_trade_sink(&config).unwrap();
        let mut runtime = ShadowRuntime::from_config(&config, sink, 0).unwrap();
        sequence_gap_scenario(&mut runtime);
    }

    #[test]
    fn feed_cross_changes_name_the_crossed_prices() {
        let crossed = |until_snapshot| FeedCrossChange::Crossed {
            instrument: InstrumentId::from("CRYSTAL.MONUSDC"),
            bid: 0.021685,
            ask: 0.021556,
            until_snapshot,
        };
        assert_eq!(
            crossed(false).message(),
            "feed CRYSTAL.MONUSDC crossed: best bid 0.021685 above best ask 0.021556; cancelling open orders and holding until it uncrosses"
        );
        assert_eq!(
            crossed(true).message(),
            "feed CRYSTAL.MONUSDC crossed: best bid 0.021685 above best ask 0.021556; cancelling open orders and holding until a recorder snapshot shows it uncrossed"
        );
        assert!(crossed(true).is_crossed());
        assert_eq!(
            FeedCrossChange::Uncrossed {
                instrument: InstrumentId::from("CRYSTAL.MONUSDC")
            }
            .message(),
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
        let sink = open_post_trade_sink(&config).unwrap();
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
        for instrument in ["OKX.XAUUSDTP", "BINANCE.XAUTUSDTP", "KURU.XAUT0USDC"] {
            runtime
                .on_market_data_packet(snapshot(instrument, now), lifecycle)
                .unwrap();
        }
        runtime.poll_venue().unwrap();
        let quoted = open_orders(&runtime);
        assert!(quoted > 0, "a seeded strategy quotes");

        // A reference feed delivers data a minute old.
        let stale = now_timestamp_ns() - 60_000_000_000;
        let cycles = runtime
            .on_market_data_packet(snapshot("OKX.XAUUSDTP", stale), lifecycle)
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

        // Fresh data on another feed moves the book but quotes nothing.
        runtime
            .on_market_data_packet(snapshot("KURU.XAUT0USDC", now_timestamp_ns()), lifecycle)
            .unwrap();
        runtime.poll_venue().unwrap();
        assert_eq!(
            open_orders(&runtime),
            0,
            "nothing is quoted while a feed is stale"
        );

        // Fresh data on the stale feed releases the hold.
        runtime
            .on_market_data_packet(snapshot("OKX.XAUUSDTP", now_timestamp_ns()), lifecycle)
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
                "md.kuru.xaut0usdc.default".to_owned(),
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
            .insert("KURU.XAUT0USDC".to_owned(), 123);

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
        assert!(line.contains("last_event_ts=[KURU.XAUT0USDC:123]"));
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
                client_order_id: "client-1".into(),
                actor_id: "Quoter:q".into(),
                instrument: "KURU.XAUT0USDC".into(),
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
                client_order_id: "client-1".into(),
                venue_order_id: "shadow-1".into(),
                transaction_hash: None,
            }]
        );

        venue
            .cancel(CancelOrderRequest {
                timestamp: 11,
                client_order_id: "client-1".into(),
                venue_order_id: None,
                actor_id: "Quoter:q".into(),
                instrument: "KURU.XAUT0USDC".into(),
                side: algo_mm_core::Side::Buy,
            })
            .unwrap();

        assert_eq!(
            venue.poll(),
            vec![OrderEvent::CancelAccepted {
                timestamp: 11,
                client_order_id: "client-1".into(),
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

        fn modify_order(
            &mut self,
            _request: KuruModifyOrderRequest,
        ) -> Result<(), KuruClientError> {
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

    /// Market data lags our receipts (the KURU2 recorder follows finalized
    /// blocks), so a snapshot can predate an order we already know is live.
    /// Dropping it then expired the cancel locally and orphaned the order on
    /// chain, live on 2026-10-20.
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
                client_order_id: "client-1".into(),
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
            KuruMarket::new("KURU.TEST", "0xmarket"),
        );
        let mut venue = KuruLiveSafetyVenue::new(inner);

        venue.cancel(cancel_request("client-1", "venue-1")).unwrap();

        assert!(venue.inner.client().cancels.is_empty());
        assert_eq!(
            venue.poll(),
            vec![OrderEvent::Expired {
                timestamp: 10,
                client_order_id: "client-1".into(),
                transaction_hash: None,
            }]
        );
    }

    #[test]
    fn batch_failure_preserves_locally_expired_cancel_timing() {
        let inner = KuruExecutionVenue::new(
            RecordingKuruClient::default(),
            KuruMarket::new("KURU.TEST", "0xmarket"),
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
            error.sent_client_order_ids,
            vec![ClientOrderId::from("client-1")]
        );
        assert!(matches!(
            venue.poll().as_slice(),
            [OrderEvent::Expired { .. }]
        ));
        let timing = venue.poll_action_lifecycle_timestamps();
        assert_eq!(timing.len(), 1);
        assert_eq!(timing[0].client_order_id.as_str(), "client-1");
    }

    #[test]
    fn kuru_live_safety_venue_allows_cancel_after_submit_ack() {
        let inner = KuruExecutionVenue::new(
            RecordingKuruClient::default(),
            KuruMarket::new("KURU.TEST", "0xmarket"),
        );
        let mut venue = KuruLiveSafetyVenue::new(inner);
        venue
            .inner
            .client_mut()
            .events
            .push_back(KuruOrderEvent::Accepted {
                timestamp: 9,
                client_order_id: "client-1".into(),
                venue_order_id: "venue-1".into(),
                transaction_hash: Some("0xsubmit".to_owned()),
            });

        assert_eq!(
            venue.poll(),
            vec![OrderEvent::Accepted {
                timestamp: 9,
                client_order_id: "client-1".into(),
                venue_order_id: "venue-1".into(),
                transaction_hash: Some("0xsubmit".to_owned()),
            }]
        );
        venue.cancel(cancel_request("client-1", "venue-1")).unwrap();

        assert_eq!(venue.inner.client().cancels.len(), 1);
        assert_eq!(
            venue.inner.client().cancels[0].venue_order_id,
            VenueOrderId::from("venue-1")
        );
    }

    #[test]
    fn kuru_live_safety_venue_removes_orders_from_market_data() {
        let inner = KuruExecutionVenue::new(
            RecordingKuruClient::default(),
            KuruMarket::new("KURU.TEST", "0xmarket"),
        );
        let mut venue = KuruLiveSafetyVenue::new(inner);
        venue
            .inner
            .client_mut()
            .events
            .push_back(KuruOrderEvent::Accepted {
                timestamp: 9,
                client_order_id: "client-1".into(),
                venue_order_id: "venue-1".into(),
                transaction_hash: None,
            });
        venue.poll();

        venue.apply_market_data_packet(&MarketDataPacket::single(
            algo_mm_engine::MarketDataUpdate::kuru_cancel_order(
                "KURU.TEST",
                algo_mm_engine::KuruCancelOrderUpdate {
                    order_book_update: algo_mm_feed::OrderBookUpdate::new(
                        algo_mm_feed::BookUpdate::new(11, algo_mm_core::Side::Buy, 1.0, 1.0, 0.0),
                        "venue-1",
                        0.0,
                    ),
                    order_id: 1,
                    owner: "0xowner".to_owned(),
                    side: algo_mm_core::Side::Buy,
                    price_raw: 1,
                    price: 1.0,
                    size_raw: "0".to_owned(),
                    size: 0.0,
                },
            ),
        ));

        venue.cancel(cancel_request("client-1", "venue-1")).unwrap();

        assert!(venue.inner.client().cancels.is_empty());
        assert_eq!(
            venue.poll(),
            vec![OrderEvent::Expired {
                timestamp: 10,
                client_order_id: "client-1".into(),
                transaction_hash: None,
            }]
        );
    }

    #[test]
    fn batch_rollbacks_do_not_count_or_reset_standalone_cancel_failures() {
        let mut policy = CancelRejectPolicy::default();
        policy.record_applied_order_event(&cancel_rejected("old"));
        for _ in 0..6 {
            let mut event = cancel_rejected("old");
            if let OrderEvent::CancelRejected { reason, .. } = &mut event {
                *reason = CANCEL_BATCH_ROLLBACK_REASON.into();
            }
            policy.record_applied_order_event(&event);
        }
        assert!(policy.take_shutdown_reason().is_none());
        assert!(policy.stop_reason().is_none());
        assert_eq!(policy.counts.get(&ClientOrderId::from("old")), Some(&1));
        policy.record_applied_order_event(&cancel_rejected("old"));
        policy.record_applied_order_event(&cancel_rejected("old"));
        assert!(policy.take_shutdown_reason().is_some());
        for _ in 0..3 {
            policy.record_applied_order_event(&cancel_rejected("old"));
        }
        assert!(policy.stop_reason().is_some());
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
            Some("cancel_rejected_threshold client_order_id=client-1 rejects=3".to_owned())
        );
        assert!(policy.stop_reason().is_none());

        policy.record_cycles(&[
            order_event_cycle(Some(cancel_rejected("client-1"))),
            order_event_cycle(Some(cancel_rejected("client-1"))),
            order_event_cycle(Some(cancel_rejected("client-1"))),
        ]);
        assert_eq!(
            policy.stop_reason(),
            Some("cancel_rejected_limit client_order_id=client-1 rejects=6".to_owned())
        );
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
        let config = dir.join("runtime.json");
        let strategy = dir.join("strategy.json");
        fs::write(&config, crystal_runtime_config_json(&dir)).unwrap();
        fs::write(&strategy, crystal_strategy_json()).unwrap();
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

    fn crystal_runtime_config_json(dir: &std::path::Path) -> String {
        format!(
            r#"{{
              "strategy_id": "Strategy:crystal",
              "venue": {{
                "type": "Crystal",
                "instrument": "CRYSTAL.MONUSDC",
                "tick_size": 0.000001,
                "market_address": "0x39fAE95717cfD4bdA22317F1c124660A166b6BEc",
                "deposited_balances": true,
                "confirmations": 2,
                "max_order_quantity": 500,
                "max_order_quote_notional": 20
              }},
              "post_trade": {{"jsonl_path": "{}"}}
            }}"#,
            dir.join("post-trade.jsonl").to_string_lossy()
        )
    }

    fn crystal_strategy_json() -> String {
        strategy_json()
            .replace("KURU.XAUT0USDC", "CRYSTAL.MONUSDC")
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
        client_order_id: impl Into<ClientOrderId>,
        venue_order_id: impl Into<VenueOrderId>,
    ) -> CancelOrderRequest {
        CancelOrderRequest {
            timestamp: 10,
            client_order_id: client_order_id.into(),
            venue_order_id: Some(venue_order_id.into()),
            actor_id: "Quoter:q".into(),
            instrument: "KURU.TEST".into(),
            side: algo_mm_core::Side::Buy,
        }
    }

    fn cancel_rejected(client_order_id: impl Into<ClientOrderId>) -> OrderEvent {
        OrderEvent::CancelRejected {
            timestamp: 10,
            client_order_id: client_order_id.into(),
            reason: "execution reverted".to_owned(),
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

    fn runtime_config_json() -> &'static str {
        r#"
        {
          "strategy_id": "Strategy:test",
          "venue": {
            "type": "Kuru",
            "instrument": "KURU.XAUT0USDC",
            "tick_size": 0.000001,
            "market_address": "0xmarket",
            "symbol": "XAUT0_USDC"
          },
          "strategy": {
            "actors": [
              {
                "id": "Quoter:q",
                "type": "Quoter",
                "valuation": "Midpoint:fair",
                "instrument": "KURU.XAUT0USDC",
                "quantity": 0.05,
                "max_position": 0.4,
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
                "instrument": "KURU.XAUT0USDC"
              }
            ],
            "feeds": [
              {"instrument": "KURU.XAUT0USDC"},
              {"instrument": "OKX.XAUUSDTP"},
              {"instrument": "BINANCE.XAUTUSDTP"}
            ],
            "starting_position": 0,
            "pnl_mark_signal": "Midpoint:fair",
            "pnl_monitor_params": {
              "drawdown_reduce": 500,
              "drawdown_shutdown": 1000
            }
          },
          "post_trade": {
            "jsonl_path": "target/test-post-trade.jsonl"
          }
        }
        "#
    }

    fn runtime_config_with_strategy_path_json() -> &'static str {
        r#"
        {
          "strategy_id": "Strategy:test",
          "venue": {
            "type": "Kuru",
            "instrument": "KURU.XAUT0USDC",
            "tick_size": 0.000001,
            "market_address": "0xmarket",
            "symbol": "XAUT0_USDC"
          },
          "strategy_path": "strategy.json",
          "post_trade": {
            "jsonl_path": "target/test-post-trade.jsonl"
          }
        }
        "#
    }

    fn runtime_config_without_strategy_json() -> &'static str {
        r#"
        {
          "strategy_id": "Strategy:test",
          "venue": {
            "type": "Kuru",
            "instrument": "KURU.XAUT0USDC",
            "tick_size": 0.000001,
            "market_address": "0xmarket",
            "symbol": "XAUT0_USDC"
          },
          "post_trade": {
            "jsonl_path": "target/test-post-trade.jsonl"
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
              "instrument": "KURU.XAUT0USDC",
              "quantity": 0.05,
              "max_position": 0.4,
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
              "instrument": "KURU.XAUT0USDC"
            }
          ],
          "feeds": [
            {"instrument": "KURU.XAUT0USDC"},
            {"instrument": "OKX.XAUUSDTP"},
            {"instrument": "BINANCE.XAUTUSDTP"}
          ],
          "starting_position": 0,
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
