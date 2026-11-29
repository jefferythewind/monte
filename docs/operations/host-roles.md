# Host Roles

- **There are two kinds of host:** prod hosts record market data and trade,
  and research hosts run signal sampling and strategy simulation over the
  archive. One host can do both.
- **Record each colo on exactly one prod host.** A colo's recordings are a
  single copy under `{colo}/` in object storage, so two hosts recording the
  same markets in one colo would write over each other's segments.
- **Strategies run on the prod host whose recorders they read.** NATS listens
  on `127.0.0.1`, so the live stream never leaves the host.
- **Everything production runs, and every research job sent to a host, is a
  release build** from `/srv/algo-mm/target/release`. Only tests, and Python
  wrappers left at their default, build `dev`.
- **Research is driven from your own machine.** Python builds the spec and
  sends it to a host, which fetches the archive and replays it with that
  host's release binaries. To replay code that is not deployed there, run in
  your own checkout with `ALGO_MM_CARGO_PROFILE=release`.

Setting up each kind: [Deployment](deployment.md). Accounts and file modes:
[Users And Permissions](users-and-permissions.md). How the services fit
together: [Live Deployment Design](../architecture/live-deployment-design.md).

## Contents

- [A Typical Setup](#a-typical-setup)
- [Prod Hosts](#prod-hosts)
- [Colos](#colos)
  - [Adding a colo](#adding-a-colo)
- [Research Hosts](#research-hosts)
- [A Host That Does Both](#a-host-that-does-both)
- [Build Profiles](#build-profiles)
- [Running Research](#running-research)
- [Environment Variables](#environment-variables)

## A Typical Setup

```mermaid
flowchart LR
    subgraph fal[Colo fal]
        P1[Prod host: recorders, NATS, strategies, LiveViewer]
    end
    subgraph tok[Colo tok]
        P2[Prod host: recorders, NATS, strategies, LiveViewer]
    end
    P1 -->|fal/ segments| Store[(Object storage)]
    P2 -->|tok/ segments| Store
    P1 --> DB[(Segment index)]
    P2 --> DB
    Store --> R[Research host]
    Laptop[Your machine] -->|spec over SSH| R
    R -->|sample table, simulation outputs| Laptop
```

- One prod host per colo records that colo's markets, runs the strategies
  that trade from them, and uploads the segments.
- One or more research hosts fetch segments from object storage and replay
  them. They run no services, so a heavy replay never competes with
  recording or trading.
- Your machine builds specs and strategy configs, sends them to a research
  host, and fits models on the outputs that come back.
- With few markets and light research, one prod host can also be the
  research host; see [A Host That Does Both](#a-host-that-does-both).

## Prod Hosts

Set up with `deploy/production-host.json` and the services config; see
[Set Up a Host](deployment.md#set-up-a-host).

| Process | What it does | Runs as | Build |
| --- | --- | --- | --- |
| Recorders (`algo-mm-recorder-<name>.service`) | One per venue, per category for Binance, Bybit, and OKX: record segments and publish the live stream | systemd service | `target/release/<venue>_recorder` |
| NATS server | Carries the live stream on `127.0.0.1:4222` | systemd service | Ubuntu's `nats-server` package |
| Strategy processes (`algo_mm_bot`) | One per strategy, reading the live stream and sending orders | systemd service per strategy; see [Running Live Strategies](live-strategies.md) | `target/release/algo_mm_bot` |
| LiveViewer (`algo-mm-live-viewer.service`) | Live ladders, strategy status, operator controls | systemd service | `target/release/live_viewer` |
| Spool ingestion (`algo-mm-spool-ingest.timer`) | Registers finalized segments in the segment index | timer | Python |
| Upload and manifest export (`algo-mm-catalog-upload.timer`, `algo-mm-manifest-export.timer`) | Copy segments to the colo's trees in object storage | timers | Python and rclone |
| Segment compactor (`algo-mm-segment-compactor`) | Recompresses segments off the recorders' threads, when `segment_compaction.enabled` | systemd service | `target/release/segment_compactor` |
| Hourly market stats (`algo-mm-hourly-market-stats.timer`) | Hourly statistics for the Data Dashboard, when `market_stats_job.enabled` | timer | Python and `target/release/signal_sampling` |

- Every unit runs as the service user `algo` from `/srv/algo-mm`.
  `build-release.sh --pull`, run as `algo`, is the only build, and a service
  picks up a new binary only when it restarts.
- Strategies must run here, next to the recorders whose live stream they
  read: NATS listens only on `127.0.0.1`. A prod host in a colo that already
  has its recording host would have no live stream of its own, so today
  there is one prod host per colo.

## Colos

A colo is a site that records market data: `fal` (Falkenstein) or `tok`
(Tokyo). Each prod host's services config names its colo (`"colo"`), and
that decides where its segments go: `/data/market_data/{colo}` on disk and
`{colo}/market-data/v1/` in object storage. Details:
[Colos](../architecture/segment-index.md#colos).

- **Record each colo on one host.** Segment names come from the market and
  the 15-minute window, not the host, so a second host recording the same
  markets in the same colo would upload the same object keys over the first
  host's segments.
- **Colos exist for latency.** Put a prod host near the venues its
  strategies trade; a venue recorded in both colos has two independent
  copies, each with that colo's receive times.
- **Research names the colo it replays.** There is no default:
  `RemoteHistoricalResearchConfig.from_deployment_files(..., colo="fal")`.
  Fit and simulate on the colo the strategy will trade from, since its
  receive times are the ones the strategy will see.

### Adding a colo

Each colo's prod host uploads straight to object storage and registers its
segments in the shared segment index, so a new colo needs no relay host
and no copying between hosts: the bucket and the index are the central
store, and research fetches every colo from there.

1. **Name the colo.** Add its code to `COLOS` in
   `src/algo_trading/market_data/colo.py`, then merge and deploy that
   before any host uses the name: config validation, the migration tool,
   and the Data Dashboard refuse a colo they do not know. The dashboard has
   its own list (`COLOS` in `data-dashboard/lib/coverage-core.js`).
2. **Set up the host** as any prod host
   ([Set Up a Host](deployment.md#set-up-a-host)), with its own host config
   and services config, not a copy of another colo's in place:
   - `"colo"`: the new code.
   - `recorders`: what this colo records. A venue recorded in two colos is
     two independent copies, each with its own receive times.
   - `market_stats_job`: leave it disabled. The stats table has no colo
     column, so only one colo's job may load it.
3. **Let it upload.** A host that records but never uploads leaves its
   segments on its own disk, unregistered and invisible to research. It
   needs what every uploading host has:
   - `local_rclone_config_path` in the host config, so the helper installs
     `/etc/algo-mm/rclone.conf`, and `rclone_remote` and
     `rclone_config_path` in the services config.
   - In `/etc/algo-mm/algo-mm.env`, `RCLONE_CONFIG` and
     `MARKET_DATA_SEGMENTS_DATABASE_URL`, the index every colo shares. The
     env file template sets the first, but the helper installs it only when
     the file is missing: a host whose env file predates uploading needs
     both added by hand.
4. **Check it end to end.** After the first 15-minute window closes, the
   index has rows with the new colo and keys under `{colo}/market-data/v1/`,
   they reach `uploaded`, and the objects are in the bucket. The next
   morning's manifest export writes `{colo}/catalog/v1/`, after which
   `RemoteHistoricalResearchConfig.from_deployment_files(..., colo=...)`
   can fetch it.

A host that already recorded before it had a colo moves into its tree with
[Moving a host into its colo](deployment.md#moving-a-host-into-its-colo).

## Research Hosts

Set up with `deploy/research-host.json` (`install_services: false`); see
[Research Host](deployment.md#research-host).

- The same checkout at `/srv/algo-mm`, built with the same
  `build-release.sh --pull`, owned by `algo`, with the rclone config at
  `/etc/algo-mm/rclone.conf`.
- No NATS, recorders, strategies, LiveViewer, or upload timers. It never
  writes to object storage.
- It runs the jobs `RemoteHistoricalResearchClient` sends: each fetches the
  colo's segments for the requested range into `/data/market_data/{colo}`,
  runs `target/release/signal_sampling` or
  `target/release/strategy_simulation`, and leaves its outputs for the
  client to copy back.
- It can also run the hourly market stats job, with
  `"market_stats_job": true` in its host config, fetching each day from
  object storage.

## A Host That Does Both

A prod host can take research jobs too: point `RemoteHistoricalResearchConfig`
at it. Jobs run the same `target/release` binaries its services run, and
fetch into the same `/data/market_data/{colo}` tree its recorders write; a
fetch skips any segment already there with the expected hash.

- Research then competes with recording and trading for CPU, memory, disk,
  and network. A long replay can delay recorders' writes and strategies'
  decisions. Move research to a research host once it does.
- Never build in `/srv/algo-mm` for research on a prod host. Services and
  the stats job run `target/release` from it, so a research build there
  replaces the binaries production runs. Use your own checkout; see
  [Running Research](#running-research).

## Build Profiles

| Job | Build | Where it comes from |
| --- | --- | --- |
| Recorders, strategies, LiveViewer, compactor, stats job | release | `target/release`, built by `build-release.sh` |
| Research jobs sent with `RemoteHistoricalResearchClient` | release | The research host's `target/release` |
| Python wrappers (`SignalSampling.run`, `StrategySimulation`) in your own checkout | `dev`, or release with `ALGO_MM_CARGO_PROFILE=release` | Built by the wrapper in that checkout |
| Historical dispatch, and backfill without `--binary-dir` | release | `cargo run --release` in that checkout |
| `cargo test`, the Python test suite, and CI | `dev` | Built by the tests |

- Release and `dev` produce identical output; release runs replays 5-7x
  faster. `dev` compiles faster and keeps overflow checks and
  `debug_assert!`s, which is why tests use it.
- Performance work profiles release binaries; see
  [Profiling](../core-workflow/profiling.md).

## Running Research

### On a research host, from your machine

The usual path. The host replays with whatever its `target/release` holds.

1. Deploy the code you want to replay to the research host: merge it, then
   run `build-release.sh --pull` there as `algo`. A job replays the host's
   build, not your checkout.
2. On your machine, put the git-ignored `production-host.json` (or
   `research-host.json`) and `production-services.json` under `deploy/`.
   Scripts under `scripts/research/` also look in `ALGO_DEPLOY_DIR`.
3. Build the spec in Python and send it:

   ```python
   from algo_trading.signal_sampling.historical_research import (
       RemoteHistoricalResearchClient,
       RemoteHistoricalResearchConfig,
   )

   client = RemoteHistoricalResearchClient(
       RemoteHistoricalResearchConfig.from_deployment_files(
           "deploy/research-host.json",
           "deploy/production-services.json",
           colo="fal",
       )
   )
   client.sample_signals(spec, output_path="target/samples/fit.csv")
   ```

   The client SSHes in as the host config's `ssh_user`, fetches the
   partitions the spec needs, runs the binary, and copies the output back.
   `run_simulation` and `run_simulation_batch` do the same for strategy
   simulations.

### In your own checkout

For code the host has not built: a branch, or a change you are trying.

- On your machine with a local copy of the data, or on a research host in a
  checkout of your own, never in `/srv/algo-mm`.
- Set the variables in [Environment Variables](#environment-variables),
  including `ALGO_MM_CARGO_PROFILE=release`; the wrappers build and run that
  checkout's binaries.
- Fetch data with `scripts/signal_sampling/historical_research.py prefetch`,
  which reads `RCLONE_CONFIG`, into a root you then pass as
  `MARKET_DATA_ROOT`.
- Split a long range by UTC day and run the days in parallel. Day shards share no Signal state, so give each one
  warmup (`init_ts`). One replay keeps roughly one core busy.

## Environment Variables

A job sent with `RemoteHistoricalResearchClient` needs nothing set on the
host: the client sets `MARKET_DATA_ROOT` and `RCLONE_CONFIG` in each command.
In your own checkout:

| Variable | Set it to | Read by |
| --- | --- | --- |
| `ALGO_MM_CARGO_PROFILE` | `release` for replays of real data; unset for tests | `SignalSampling.run`, `StrategySimulation` |
| `MARKET_DATA_ROOT` | The colo's tree, such as `/data/market_data/fal`, or wherever you fetched it | `signal_sampling`, `strategy_simulation` |
| `RCLONE_CONFIG` | `/etc/algo-mm/rclone.conf` on a host, or your own copy | `historical_research.py prefetch`, rclone |
| `PYTHONPATH` | `src` | Every Python entry point |
| `SIGNAL_SAMPLING_ROOT` | A directory for outputs, if a spec has no `output_path` | `SignalSampling.run` |
| `ALGO_DEPLOY_DIR` | A directory with the deploy configs, if not `deploy/` | Scripts under `scripts/research/` |

- On a prod host, never point `ALGO_MM_CARGO_PROFILE=release` at
  `/srv/algo-mm`: a wrapper build there replaces production's binaries.
- Services read their own variables from `/etc/algo-mm/algo-mm.env`; see
  [Live Recording Setup](recorder-setup/README.md).
