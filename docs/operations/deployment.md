# Deployment

- **Your control repo drives everything:** a separate private repo holds
  `deploy/colos.csv` plus each host's config and services config.
- **Dry-run by default:** `scripts/deployment/hosts.py` prints the plan; pass
  `--execute` to apply changes.
- **Never build as `root`:** the `algo` user owns `/srv/algo-mm` and builds
  binaries; `root` only installs systemd units and OS-level config.
- **Rebuilds never auto-restart services:** pull and build safely while
  recorders and strategies run, then restart units explicitly.
- **Live strategies are excluded from `needrestart`** so unattended OS upgrades
  do not kill running strategies.

Host roles and research routing: [Host Roles](host-roles.md). Architecture:
[Live Deployment Design](../architecture/live-deployment-design.md). Accounts
and file modes: [Users And Permissions](users-and-permissions.md).

## Contents

- [Set Up a Host](#set-up-a-host)
  - [Research Host](#research-host)
- [Update a Host](#update-a-host)
  - [Pull and rebuild](#pull-and-rebuild)
  - [Build on another host](#build-on-another-host)
  - [Running commit](#running-commit)
- [Reference](#reference)
  - [Services config](#services-config)
  - [Recorded instruments](#recorded-instruments)
  - [What the helper installs](#what-the-helper-installs)
  - [What root installs](#what-root-installs)
  - [Automatic restarts](#automatic-restarts)
  - [LiveViewer](#liveviewer)
  - [CPU weights](#cpu-weights)
  - [CPU isolation](#cpu-isolation)
  - [Segment ingestion and uploads](#segment-ingestion-and-uploads)
  - [Segment compaction](#segment-compaction)
  - [Recorder diagnostics](#recorder-diagnostics)
  - [Missing segment files](#missing-segment-files)
  - [Unresolved markets](#unresolved-markets)

## Set Up a Host

Run every command from a checkout of this repo on a control host: your
laptop or a sandbox, configured as in
[Control Hosts](host-roles.md#control-hosts).

1. **Set up your control repo.** Copy this repo's
   [`control-repo-example/`](../../control-repo-example/README.md) into a
   new private repo beside this checkout, and point `ALGO_CONTROL_REPO` at
   it:

   ```sh
   cp -R control-repo-example ~/git/algo-control
   git -C ~/git/algo-control init -b main
   export ALGO_CONTROL_REPO=~/git/algo-control
   ```

   Its `AGENTS.md` has the rules for changing it. Paths below such as
   `deploy/colos.csv` are in the control repo. The helpers read configs only
   from it, and run a plan only when the configs it reads are committed
   there, so every deploy matches a commit.

2. **Provision the server.** The helper targets Debian or Ubuntu. Size CPU,
   memory, and disk for the instruments you will record, and mount the data
   volume at `/data` so `/data/market_data` is on the intended disk. Make
   sure you can SSH in as root, or as a user with `sudo` (set `become` in
   the host config).

3. **List your colos.** A colo is a location you run servers in, such as a
   data center or cloud region. Each colo keeps its own copy of what its
   hosts record, so pick one name per location, ideally three lowercase
   letters (`fal` for Falkenstein, `tok` for Tokyo), and at most 16 letters
   and digits. Give each colo a row in `deploy/colos.csv`:

   ```csv
   colo_abbrev,description
   fal,"Falkenstein, Germany (Hetzner fsn1)"
   tok,"Tokyo, Japan (AWS ap-northeast-1)"
   ```

   The helper and `services.py validate` refuse a services config whose
   colo is not listed, so a mistyped colo never records into a tree of its
   own. The name ends up in paths and in the segment index; see
   [Colos](../architecture/segment-index.md#colos).

4. **Write the host config.** Each host gets its own folder,
   `deploy/hosts/<alias>/`, named however you like to call the host, such
   as `fal0` (colo plus a number works well). The helpers name the host by
   it in their plans, and it makes a good SSH alias. Start from the example's
   `deploy/hosts/fal0/production-host.json` and set:
   - `host`, `ssh_user`, `ssh_port`: how to reach the server.
   - `repo_url` and `branch`: what the host checks out. For a public
     checkout, use the HTTPS URL and remove `git_ssh_command`. A private
     repository needs a deploy key; see step 7.
   - `local_rclone_config_path`: your real `rclone.conf`, relative to the
     host's folder, such as `../../rclone.conf`, if the host uploads to
     object storage. Remove the key otherwise. The control repo git-ignores
     `rclone.conf`, so each control host keeps its own copy.
   - Leave `bootstrap`, `build_release`, and `enable_recorders` at `true`
     for a first install.

   The helper refuses a host config that still has an example's
   documentation address, `your-org` repo URL, or `.example` rclone config.

5. **Write the services config.** Start from the example's
   `deploy/hosts/fal0/production-services.json` and set:
   - `colo`: the colo this host is in, from `deploy/colos.csv`. The host
     records into `/data/market_data/{colo}` and uploads under
     `{colo}/market-data/v1/`.
   - `recorders`: one entry per recorder unit, each listing exactly the
     instruments it records, as the venue's native IDs; see
     [Recorded instruments](#recorded-instruments). Record every instrument
     a strategy trades or its signals read.
   - `rclone_remote`: your bucket, as `REMOTE:BUCKET_OR_PATH`, if the host
     uploads to object storage.
   - Optional jobs: `viewer_service` ([LiveViewer](#liveviewer)),
     `market_stats_job` ([Market Stats](market-stats.md#deployment)), and
     `segment_compaction` ([Segment compaction](#segment-compaction)).

   Every host needs its own services config, since each records its own
   colo and instruments. The settings hosts share (user, paths, bucket) are
   repeated in each; keep them in step. Then validate it:

   ```sh
   PYTHONPATH=src python3 scripts/deployment/services.py validate \
     --config "$ALGO_CONTROL_REPO/deploy/hosts/<host>/production-services.json" \
     --repo-root .
   ```

6. **Review the plan.** Without `--execute`, the helper only prints what it
   would run, and under `control_repo` the commit its configs come from and
   any of them that are uncommitted:

   ```sh
   PYTHONPATH=src python3 scripts/deployment/hosts.py \
     --host-config "$ALGO_CONTROL_REPO/deploy/hosts/<host>/production-host.json" \
     --services-config "$ALGO_CONTROL_REPO/deploy/hosts/<host>/production-services.json"
   ```

7. **Run it.** Commit the configs in the control repo, then add `--execute`
   to the same command; the helper refuses configs that differ from the
   control repo's commit. It installs build packages, Rust, and NATS,
   creates the `algo` service user, checks out and builds the repo as that
   user, generates the services bundle on the control host, installs it, and
   enables the timers and recorder units; see
   [What the helper installs](#what-the-helper-installs). It stops before
   generating if the host's checkout is not at your checkout's `HEAD`
   (`--allow-commit-mismatch` skips that check).
   - **A private repository** needs the deploy key in the service user's
     home, `~algo/.ssh/algo-trading-deploy`, with `github.com` in
     `~algo/.ssh/known_hosts`. The first run creates that home and then
     fails at the clone; install the key by hand and run it again.
   - **Re-running is safe.** It installs the env file only if it is
     missing, never restarts a running NATS server, and never overwrites an
     edited NATS config.

8. **Fill in the env file.** The first run installs a template at
   `/etc/algo-mm/algo-mm.env`, readable by the `algo` group, and never
   overwrites it afterwards. Set:
   - `MARKET_DATA_SEGMENTS_DATABASE_URL`: the Postgres segment index.
     Without it, spool ingestion skips every run, so nothing reaches the
     segment index or the Data Dashboard.
   - `RPC_URL` and `RPC_WEBSOCKET_URL`, optional: your Monad RPC. The
     on-chain recorders default to `https://rpc.monad.xyz` and
     `wss://rpc.monad.xyz`; set your own for higher rate limits.
   - `MARKET_STATS_DATABASE_URL`, when `market_stats_job.database_upload` is
     true, and `DATABENTO_API_KEY` for Databento recorders.
   - Venue API credentials a recorder needs.

   Then restart the recorders so they read it:

   ```sh
   sudo systemctl restart 'algo-mm-recorder-*'
   ```

9. **Without object storage, disable the upload timers.** They are always
   enabled, and fail without a real `rclone_remote`. Research then replays
   on this host.

   ```sh
   sudo systemctl disable --now algo-mm-catalog-upload.timer algo-mm-manifest-export.timer
   ```

10. **Check it is recording.** Each recorder logs its commit at startup, and
   writes segments under `/data/market_data/{colo}`. Spool ingestion
   registers each finalized segment within a few minutes of its 15-minute
   window closing, and the Data Dashboard shows it.

   ```sh
   systemctl list-units 'algo-mm-recorder-*'
   journalctl -u algo-mm-recorder-<name> -o cat --no-pager | grep git_commit= | tail -1
   journalctl -u algo-mm-spool-ingest.service -n 50 --no-pager
   ```

11. **Run strategies in shadow mode first,** on this host, beside NATS and the
   recorders. See
   [Running Live Strategies](live-strategies.md#shadow-mode). Recording
   needs no NATS (recorders publish the live stream best effort and keep
   writing segments without it), but strategies and LiveViewer do.

### Research Host

A host that only runs historical research jobs (signal sampling and
simulations sent by `RemoteHistoricalResearchClient`) uses the same layout as
a prod host, so jobs need no per-host paths: the checkout at `/srv/algo-mm`,
owned by `algo`, with binaries in `target/release`, market data under
`/data/market_data`, and the rclone config at `/etc/algo-mm/rclone.conf`.

Give it a folder in the control repo like any host, starting from the
example's `deploy/hosts/fal1/research-host.json`, and set `host`,
`repo_url`, and `local_rclone_config_path` (your real `rclone.conf`,
relative to the host's folder).
The helper refuses a host config that still has an example's documentation
address, `your-org` repo URL, or `.example` rclone config. The example sets
`install_services: false`, so the plan bootstraps packages, directories, the
`algo` user and Rust, checks out the repo, installs the rclone config, and
builds, and stops there. It installs no NATS server, services config, env
file, timers, or recorder units, so the host never uploads to or exports from
the shared bucket. The helper still reads `--services-config` for the user,
group, and data paths, so pass any prod host's services config.

```sh
PYTHONPATH=src python3 scripts/deployment/hosts.py \
  --host-config "$ALGO_CONTROL_REPO/deploy/hosts/fal1/research-host.json" \
  --services-config "$ALGO_CONTROL_REPO/deploy/hosts/fal0/production-services.json"
```

Rebuild it like a prod host; see [Pull and rebuild](#pull-and-rebuild).

- A research host can also run the hourly market stats job, fetching each day
  from object storage, with `"market_stats_job": true` in its host config.
  The helper then also installs the services config and that job's script,
  unit, timer, and env file, and nothing else. See
  [Market Stats](market-stats.md#deployment).

## Update a Host

- **Only a restart changes the commit a service runs.** A rebuild replaces
  the binaries; each service logs `git_commit=` when it starts. Nothing
  restarts them for you, package upgrades included; see
  [Automatic restarts](#automatic-restarts).
- **Changing what a recorder records** takes editing its `instruments`,
  committing it in the control repo, re-running the helper with `--execute`,
  and restarting that unit, except on
  the recorders that pick up their file's changes (Hyperliquid, Binance,
  Bybit, OKX, Coinbase, Kraken, and Lighter).
- **Changing the services config** (new recorders, optional jobs) takes
  re-running the helper with `--execute` too.

### Pull and rebuild

The service user (`user` in the services config, `algo` in production) owns
the checkout and its `target/`, and does every pull and build. Whoever SSHes
in, root included, runs them through `sudo -u algo -H`:

```sh
sudo -u algo -H /srv/algo-mm/scripts/deployment/build-release.sh --pull
```

- `--pull` fast-forwards the checkout first; without it the script only
  builds. Services run straight from `target/release`, and the build replaces
  each binary under a new inode, so a running service keeps its old binary
  until it is restarted.
- The script refuses to run as root. A pull or build as root leaves files the
  service user cannot replace, such as fingerprint directories under
  `target/release/.fingerprint`, and every later build as that user fails on
  them.
- The service user needs only its own home: the Rust toolchain in
  `~/.cargo` and `~/.rustup`, and the deploy key in
  `~/.ssh/algo-trading-deploy` (the `git_ssh_command` in the host config
  resolves `~` there), with `github.com` in `~/.ssh/known_hosts`. So an
  operator account needs no root to rebuild, only `sudo -u algo`.
- The helper's bootstrap creates that home if it is missing, installs the
  toolchain there, and hands the checkout back to the service user with
  `chown -R`. That also repairs a checkout an earlier root build left mixed.
  The deploy key and `known_hosts` entry are installed by hand.

### Build on another host

A release build takes every core and several GB of memory for minutes, and
the recorders and strategies on the host feel that as latency. Where there is
another host with the same layout, usually a [research host](#research-host),
build there and install the binaries without building on the hosts that run
services. With a single host, keep rebuilding in place as above.

```sh
PYTHONPATH=src python3 scripts/deployment/ship-release.py \
  --build-host-config "$ALGO_CONTROL_REPO/deploy/hosts/fal1/research-host.json" \
  --host-config "$ALGO_CONTROL_REPO/deploy/hosts/fal0/production-host.json" \
  --host-config "$ALGO_CONTROL_REPO/deploy/hosts/tok0/production-host.json" \
  --services-config "$ALGO_CONTROL_REPO/deploy/hosts/fal0/production-services.json"
```

It prints the plan; add `--execute` to run it, with the configs committed in
the control repo as for the host helper. Repeat `--host-config` to
install on several hosts from one build. The services config gives only the
service user and repo path, which every host shares, so any host's will do.

- The build host runs `build-release.sh --pull --stage`, which builds as
  usual, then copies the binaries it built and their commit into a bundle.
  It refuses a checkout with uncommitted changes, including untracked files
  under `crates/`, which cargo can build. Research jobs running there
  meanwhile slow down.
- The bundle goes through the machine running the plan, so the hosts need no
  SSH access to each other.
- Each target host checks with `ldd` that every binary links against its
  libraries, since a binary built against a newer glibc fails only when its
  service next starts. Then it fast-forwards its checkout to the bundle's
  commit, so scripts and configs match the binaries, and renames each binary
  into `target/release`. The commit must already be on the target's
  configured `branch` at origin, and its checkout on that branch, so a build
  host left on another branch cannot move it. A check that fails, or a
  checkout ahead of or diverged from that commit, leaves the host unchanged.
- Nothing is restarted. As after a rebuild in place, a running service keeps
  its old binary until it restarts, and then logs the bundle's commit.
- Set `"build_release": false` in a target's host config so the deployment
  helper does not build there either. A later in-place build on that host
  still works; cargo rebuilds what it has no record of building.

### Running commit

The recorders, `algo_mm_bot`, and LiveViewer are stamped at build time with
their commit. At startup each logs
`<binary> git_commit=<12-char hash> exe=<path>`, where `exe` is the
executable it started from.

- The hash has a `-dirty` suffix when `crates/` or the workspace manifests
  had uncommitted changes, and is `unknown` outside a git checkout.
- `algo_mm_bot` also posts the line to the strategy log, so the viewer shows
  it.
- Rebuilding does not change what a running service reports; only a restart
  does.

```sh
journalctl -u algo-mm-recorder-kuru2 -o cat --no-pager | grep git_commit= | tail -1
```

## Reference

### Services config

`services.py` validates the services config and generates the bundle the
helper installs. To see what it generates without a host:

```sh
PYTHONPATH=src python3 scripts/deployment/services.py generate \
  --config "$ALGO_CONTROL_REPO/deploy/hosts/<host>/production-services.json" \
  --output-dir "$(mktemp -d)"
```

The generated bundle can include:

- recorders.
- an independent spool ingestion timer (one minute after each completed run).
- the catalog/upload timer.
- the daily manifest export timer.
- the hourly market stats timer; see
  [Market Stats](market-stats.md#deployment).
- the LiveViewer service.
- the segment compactor; see [Segment compaction](#segment-compaction).
- the [CPU weight](#cpu-weights) and [CPU isolation](#cpu-isolation)
  drop-ins.
- an environment-file template.
- install instructions.

### Recorded instruments

Each recorder entry lists the instruments that unit records under
`instruments`:

```json
{
  "name": "kraken",
  "binary": "kraken_recorder",
  "instruments": [{"pair": "BTC/USD"}, {"pair": "ETH/USD"}]
}
```

- Services configs live in your control repo, so choosing different
  instruments never shows up as a diff in this repo.
- Every recorder lists the venue's native IDs, in the entry shape
  `NATIVE_ID_RECORDERS` in `src/algo_trading/deployment/recorded_instruments.py`
  gives its binary; an instrument ID is refused, as is a recorder with no
  shape there. The key is required and there is no "all": every unit lists
  exactly what it records. Each recorder resolves its markets on the venue
  and names them by the checked-in rule; see
  [Market definitions](../architecture/market-definitions.md).
- Kuru, KURU2, and Crystal list `{"market_address": "0x..."}`, Perpl
  `{"market_id": 10}`, UNIV3 `{"chain_id": 143, "pool_address": "0x..."}`,
  and UNIV4 the pool ID with the key it hashes from (`chain_id`, `pool_id`,
  `currency0`, `currency1`, `fee`, `tick_spacing`, `hooks`); see
  [On-chain venues](recorder-setup/onchain.md).
  Since these IDs say nothing to a reader, give each entry a
  `"comment"` naming its market, as the example config does; recorders ignore
  it.
- Recorder entries take no `config_env` or `config_path`: no recorder reads a
  market config, and the generator refuses them. Hyperliquid, for example,
  lists coins; the recorder looks each one up on the venue and names it by
  the checked-in rule, so a new listing needs no commit:

  ```json
  {
    "name": "hyperliquid",
    "binary": "hyperliquid_recorder",
    "instruments": [{"coin": "MON"}, {"coin": "xyz:ANT"}]
  }
  ```

  `validate` checks only the shape of these entries; the recorder refuses to
  start on a coin the venue does not list. See
  [Hyperliquid](../venues/market-data/hyperliquid.md).
- Binance, Bybit, and OKX list their own IDs the same way: Binance
  `{"category": "spot" | "perp", "symbol": "BTCUSDT"}`, Bybit
  `{"category": "spot" | "linear", "symbol": "BTCUSDT"}`, and OKX
  `{"inst_id": "BTC-USDT-SWAP"}`. See
  [Recorder Setup](recorder-setup/README.md#venues).
- Coinbase, Kraken, Lighter, Databento, and HelloTrade do the same with their
  own native IDs: `{"product_id": "MON-USD"}`, `{"pair": "BTC/USD"}`,
  `{"market_index": 91}`, `{"raw_symbol": "SPY"}` (Databento, within
  `DATABENTO_DATASET`), and `{"native_id": "BTC"}` (HelloTrade, the name its
  strategy venue block uses). See each
  venue's section in
  [Recorder Setup](recorder-setup/README.md#venues).
- A one-category unit (`BINANCE_CATEGORY`, `BYBIT_CATEGORY`, `OKX_CATEGORY`)
  lists only instruments of its category; `validate` rejects an entry of the
  other one, and so does the recorder.
- `validate` rejects malformed and duplicate entries; whether an ID exists
  is the recorder's check at startup. `generate` writes each
  list to `etc/recorded-instruments/<name>.json` in the bundle, installed to
  `recorded_instruments_dir` (default `/etc/algo-mm/recorded-instruments`),
  and the unit sets `MARKET_DATA_RECORDED_INSTRUMENTS` to that file's path.
  The recorder checks the list again at startup. The variable is never written to the
  shared environment file, which would override every unit's.
- Changing the list takes a regenerate and, except for the recorders that
  pick up their file's changes (Hyperliquid, Binance, Bybit, OKX, Coinbase,
  Kraken, and Lighter), a restart of that unit.

### What the helper installs

| Piece | Needed for | Installed by the helper |
| --- | --- | --- |
| `/etc/algo-mm/algo-mm.env` | Everything | A template, if missing; fill in its values |
| Recorders (`algo-mm-recorder-<name>.service`) | Recording | Yes, one per entry under `recorders` |
| `algo-mm-spool-ingest.timer` | Coverage in the segment index and on the Data Dashboard | Yes; set `MARKET_DATA_SEGMENTS_DATABASE_URL`, or each run skips |
| NATS server on `127.0.0.1:4222` | The live stream: strategy processes and LiveViewer | Yes, Ubuntu's `nats-server` package |
| Strategy process (`algo_mm_bot`) | Trading | No; see [Running Live Strategies](live-strategies.md) |
| `algo-mm-catalog-upload.timer`, `algo-mm-manifest-export.timer` | Object-storage copies and historical fetch | Always enabled; they fail without a real `rclone_remote` |
| `algo-mm-hourly-market-stats.timer` | Hourly statistics on the Data Dashboard | When `market_stats_job.enabled`, and the host config's `market_stats_job` is unset or true; see [Market Stats](market-stats.md#deployment) |
| `algo-mm-live-viewer.service` | LiveViewer | When `viewer_service.enabled` |
| `/etc/needrestart/conf.d/algo-mm.conf` | Keeping package upgrades from restarting `algo-mm-*` services | Yes, where needrestart is installed; see [Automatic restarts](#automatic-restarts) |

- The minimum to record is the env file, the recorders, and spool ingestion.
  The Data Dashboard shows locally finalized segments, so coverage does not
  wait for uploads.
- The helper writes `/etc/nats-server.conf` (`127.0.0.1:4222`, an 8 MB
  `max_payload` instead of the 1 MB default, and a monitoring endpoint on
  `127.0.0.1:8222`) only while the file is still the package's stock config,
  and a `GOMAXPROCS=2` drop-in only where there is none. A re-run never
  restarts a running NATS server, and a config you have edited is left
  alone. Why each setting is there: [NATS Server](nats-server.md).

### What root installs

The service user owns the checkout and its processes parse network data, so
root never runs code from the checkout or installs from a path the service
user can write. The helper (`src/algo_trading/deployment/staging.py`):

- Generates the services bundle on the machine running the plan, with that
  checkout's `scripts/deployment/services.py` and the same services config it
  uploads, into `algo-mm-bundle-<random>` under its temporary directory. The
  units it writes must match the binaries the host builds, so right after the
  checkout the plan stops unless the host checkout is at this checkout's
  `HEAD`. `--allow-commit-mismatch` skips that check.
- Creates a staging directory on the host with `mkdir -m 0700` under a random
  name, `/tmp/algo-mm-deploy-<random>`, and uploads the services config, the
  rclone config, and the bundle into it. Each config is removed as soon as it
  is installed, whether or not the install succeeds.
- Before installing the bundle, root takes the directory (`chown -R
  root:root`), installs each unit, script, and recorded instruments file by
  its exact name, never by glob, and then removes the directory. A recorder
  name that is not a plain unit name stops the plan before anything runs.
- `ship-release.py` uploads its release bundle the same way, and the service
  user reads it on stdin, since it cannot open the directory.

A run that fails partway still removes both staging directories, best
effort, after the step that failed. Only a run that is killed outright, or
loses its SSH connection, can leave one behind.

### Automatic restarts

Ubuntu's unattended upgrades run needrestart, which restarts every service
whose binary or libraries changed. A rebuild replaces the `algo-mm` binaries
in place, so without an exclusion the next upgrade window (06:00 to 07:00
UTC) restarts every `algo-mm` service still on an old binary:

- a strategy comes back up `Stopped` (its initial mode), and quotes nothing
  until someone sets its mode;
- a recorder ends its open segments and starts new ones mid-window.

The helper therefore writes `/etc/needrestart/conf.d/algo-mm.conf`, which
maps every `algo-mm-*` unit to "do not restart":

```perl
$nrconf{override_rc}->{qr(^algo-mm-)} = 0;
```

- needrestart then lists those units under "Service restarts being deferred".
  Check with `sudo needrestart -r l`, which lists without restarting.
- Restart what a rebuild replaced yourself, at a time you choose: recorders
  at a window boundary, strategies when they can be set back to their mode.

### LiveViewer

Set `viewer_service.enabled` to generate `algo-mm-live-viewer.service`.

- The viewer is not read-only. Anyone who can reach its HTTP port can send
  strategy controls (mode, drawdown limits, high-water mark reset) to the
  running strategy processes, so keep it on loopback or behind an authenticating proxy.
- Behind a proxy, forward the browser's original `Host` header or list the
  proxy's origin in `viewer_service.allowed_origins`; otherwise the viewer
  answers 403 to requests that carry an `Origin`, including strategy
  controls.
- It can be restarted on its own without affecting recording or a running
  strategy:

  ```sh
  systemctl restart algo-mm-live-viewer
  curl -s http://127.0.0.1:8787/healthz
  ```

- The unit caps the viewer at `MemoryMax=2G`. It shares the host with the
  recorders, so if it exceeds that, systemd kills and restarts the viewer
  alone instead of the host running out of memory.
- Config keys `subjects`, `bind`, `book_depth`, and `allowed_origins` map to
  the matching `LIVE_VIEWER_*` variables, and `nats_url` to `NATS_URL`.
- Leave `strategy_subjects` unset unless you mean to override the binary's
  defaults. It replaces them outright, so a list that omits `strategy.*.log`
  silently disables the per-strategy log; validation rejects that case.
- The binary refuses to start while any old `MARKET_DATA_VIEWER_*` variable
  is set; rename those in hand-written env files to `LIVE_VIEWER_*`.

For flags and usage, see [LiveViewer](../core-workflow/live-viewer/README.md).

### CPU weights

Strategies share the host with the recorders. When something wants every core
at once, such as every recorder closing its 15-minute segment together, or a
release build, whatever waits for a core delays the market data a strategy
acts on: tens of milliseconds at segment boundaries, and more during a build.
`CPUWeight` decides who runs first then, and costs nothing while CPUs are
free. There are two tiers: the market-data path, then everything else.

| Who | `CPUWeight` | Set by |
|---|---|---|
| Strategies (`algo-mm-strategy-*`) | 1000 | drop-in `algo-mm-strategy-.service.d/cpu-weight.conf` |
| `nats-server` | 1000 | drop-in `nats-server.service.d/cpu-weight.conf` |
| Recorders | 1000 | the recorder units |
| Segment compactor, viewer, spool ingestion, uploads, manifests, market stats | 20 | their units |
| `user.slice` (SSH sessions, so builds) | 20 | drop-in `user.slice.d/cpu-weight.conf` |

- **Recorders, NATS, and strategies are equal** because data reaches a
  strategy from a recorder through NATS: a strategy ahead of the recorder it
  reads would only wait for its data sooner.
- **Recorders' compression stays out of the way without a lower weight.**
  Inside each recorder, its compression threads run at nice 10, below the
  thread that reads and publishes. With
  [segment compaction](#segment-compaction) on, recorders write at a fast
  level and the archive level is the compactor's, at weight 20. Without it,
  recorders compressing at a high level when every segment closes compete
  with strategies on equal terms for those seconds.
- **`user.slice` needs its own weight.** Weights compare siblings only, and an
  SSH session's processes are in `user.slice`, beside `system.slice`: without
  it a build gets half the host whatever the units are weighted.
- **Strategy units are written by hand**, so theirs comes from a prefix
  drop-in, which applies to every unit whose name starts `algo-mm-strategy-`
  (systemd 246 or later).
- The host install step writes the drop-ins with the units and reloads
  systemd. Check a running unit's weight in its cgroup:

  ```sh
  cat /sys/fs/cgroup/system.slice/algo-mm-strategy-<id>.service/cpu.weight
  cat /sys/fs/cgroup/user.slice/cpu.weight
  ```

### CPU isolation

A busy-polling thread, a recorder's feed thread or a strategy's live loop,
spins on its core all the time, and gains nothing if anything else runs
there. `cpu_isolation` keeps cores for them, one thread to a core, and keeps
everything else off those cores. Without it, nothing is isolated and no
recorder busy polls.

To busy poll one recorder on CPU 7 of an 8-CPU host, add `cpu_isolation` at
the top level of the host's services config and `busy_poll_cpu` to that
recorder's entry (the config's other keys and recorders are left out):

```json
{
  "repo_path": "/srv/algo-mm",
  "colo": "tok",
  "cpu_isolation": {
    "cpu_count": 8,
    "isolated_cpus": [7]
  },
  "recorders": [
    {
      "name": "binance-perp",
      "binary": "binance_recorder",
      "busy_poll_cpu": 7,
      "extra_env": {"BINANCE_CATEGORY": "perp", "SEGMENT_SECONDS": "900"},
      "instruments": [{"category": "perp", "symbol": "BTCUSDT"}]
    }
  ]
}
```

| Key | Where | Meaning |
|---|---|---|
| `cpu_count` | `cpu_isolation` | The host's CPUs, as `nproc --all` prints them. The install stops if the host has another number. |
| `isolated_cpus` | `cpu_isolation` | The cores nothing else runs on. Each has at most one owner below; one with none sits idle. At least one core must stay shared. |
| `strategies` | `cpu_isolation`, optional | A busy-polling strategy unit's name, mapped to its core: `{"algo-mm-strategy-<id>.service": 6}`. |
| `busy_poll_cpu` | a recorder entry, optional | The isolated core that recorder busy polls on. Only the websocket recorders can busy poll. |

- **A recorder's `busy_poll_cpu` sets its unit's `MARKET_DATA_BUSY_POLL=1`
  and `MARKET_DATA_PIN_CPU`**, so its `extra_env` may not set them. See
  [Busy Polling And CPU Pinning](recorder-setup/README.md#busy-polling-and-cpu-pinning)
  for what it buys.
- **A strategy needs two things,** since its unit is written by hand: its
  entry under `strategies`, which gets it a drop-in, and
  `--busy-poll --pin-cpu N` in its `ExecStart`, with the same `N` (see
  [live strategies](live-strategies.md#busy-polling-and-cpu-pinning)). To add
  one beside the recorder above:

  ```json
  "cpu_isolation": {
    "cpu_count": 8,
    "isolated_cpus": [6, 7],
    "strategies": {"algo-mm-strategy-<id>.service": 6}
  }
  ```

- **Choosing cores:** any core will do, but take the highest numbers and
  leave CPU 0, which takes more interrupts. Where `lscpu` shows two threads
  per core, two CPUs share a physical core, and a thread spinning on one
  slows whatever runs on the other.
  `/sys/devices/system/cpu/cpu7/topology/thread_siblings_list` names CPU 7's
  sibling: isolate it too and give it no owner, which keeps it idle.
- **Applying it:** deploy as usual. The install checks the CPU count, writes
  the drop-ins, reloads systemd, which moves running units off the isolated
  cores, and restarts the recorders. Restart each listed strategy yourself.
- **Checking it:**

  ```sh
  journalctl -u algo-mm-recorder-binance-perp | grep "feed thread"
  cat /sys/fs/cgroup/system.slice/cpuset.cpus.effective
  pid=$(systemctl show -p MainPID --value algo-mm-recorder-binance-perp)
  grep Cpus_allowed_list /proc/$pid/task/*/status
  ```

  The recorder logs `feed thread pinned to cpu 7` and
  `feed thread busy polling`. `system.slice` prints the shared cores (`0-6`).
  The recorder's main thread alone lists its core (`7`), and its other
  threads the shared cores. For any other unit, read `Cpus_allowed_list`
  from its process the same way: a unit's own cgroup has no
  `cpuset.cpus.effective` unless something sets CPUs on it, and it then
  takes its slice's. Per-CPU kernel threads (`ksoftirqd/7`, `kworker/7:*`,
  IRQ threads) stay on every core: keeping those off takes kernel boot
  options, not systemd.

How it works:

- **Everything else runs on the shared cores.** Drop-ins limit
  `system.slice`, `user.slice` and `init.scope` to them: every other unit,
  SSH session and build, and PID 1.
- **Each owner runs in `algo-mm-isolated.slice`**, beside `system.slice`, on
  the shared cores and its own. systemd reads a dash in a slice name as
  nesting, so its cgroup is
  `/sys/fs/cgroup/algo.slice/algo-mm.slice/algo-mm-isolated.slice`;
  `systemctl show -p ControlGroup <unit>` gives a unit's. It cannot stay in `system.slice`: a unit
  inherits its slice's CPUs, and the kernel refuses to pin a thread to a CPU
  its unit may not use (`EINVAL`).
- **`validate` and the deploy helper refuse** a core with two owners, an
  owner whose core is not isolated, a CPU at or above `cpu_count`, no
  shared core, a recorder that cannot busy poll, and `extra_env` setting the
  two variables.
- **Turning it off:** remove `cpu_isolation` and every `busy_poll_cpu`, and
  deploy. The slice drop-ins are then written empty, which lifts the limit.
  A strategy's drop-in stays on the host: delete
  `/etc/systemd/system/<unit>.d/cpu-isolation.conf` and restart it.

### Segment ingestion and uploads

- `algo-mm-spool-ingest.timer` registers finalized segments in the segment
  index (PostgreSQL) independently of `algo-mm-catalog-upload.timer`, so
  upload backlogs do not delay new metadata.
- The ingestion script locks the spool to prevent overlapping runs.
- Without a segment database URL, ingestion skips its run and the upload job
  keeps the existing filesystem catalog workflow.
- Upgrading an existing deployment: the upload script no longer ingests spool
  entries, so install and enable the ingestion timer. Let any old combined job
  finish its ingestion phase before starting the new timer; an upload already
  in progress can continue while the new ingestion service runs.

Check the jobs on the host:

```sh
systemctl list-timers algo-mm-spool-ingest.timer algo-mm-catalog-upload.timer
systemctl status algo-mm-spool-ingest.service algo-mm-catalog-upload.service
journalctl -u algo-mm-spool-ingest.service -n 50 --no-pager
```

An inactive ingestion service between timer runs is normal; check its last
result and next run. To ingest immediately, start the installed service so
its environment and spool lock apply:

```sh
sudo systemctl start algo-mm-spool-ingest.service
```

- The upload service may stay active meanwhile. Its current batch does not
  include newly ingested rows; later upload runs pick them up.
- The daily object-store manifest export is separate and normally exports
  only yesterday, so new PostgreSQL rows do not immediately update manifests.

### Segment compaction

Recorders compressing at a high zstd level all do it at once, when every
segment closes on the same boundary, and that burst competes with the live
stream for CPU. Compaction moves the archive level out of the recorders:

```json
"segment_compaction": {"enabled": true}
```

- **Recorders write at `recording_zstd_level`** (default 3) and announce
  finalized segments to `spool_root` (default `/data/algo-mm-compaction-spool`).
  The generator sets both on every recorder unit, so a recorder's `extra_env`
  may not set `AVRO_ZSTD_LEVEL` or `MARKET_DATA_SEGMENT_SPOOL`.
- **`algo-mm-segment-compactor.service`** recompresses each segment to
  `archive_zstd_level` (default 9), `workers` at a time (default 2), then
  forwards its event, unchanged, to `segment_spool_root` for ingestion. It
  runs at `Nice=19`, `CPUWeight=20`, and idle I/O priority.
- **Rows are untouched:** each Avro block is decompressed and compressed
  again, and the header keeps its schema and metadata, plus
  `archive_zstd_level`. A segment already at that level is forwarded
  without being rewritten.
- **A segment that will not read** stays in the compaction spool and is
  retried every pass, with an error in the journal; the rest go on.
- **Level 9 keeps up with room to spare; 19 is tighter.** On the busiest
  15-minute window measured (118 segments, 402 MB at level 3), two workers
  took 57 seconds and 99 CPU seconds to reach level 9 (370 MB), and 405
  seconds and 702 CPU seconds to reach 19 (325 MB). Ingestion and upload
  wait for it, so a window's segments are registered that much later.
- **The install step starts the compactor before it restarts recorders**
  into its spool.
- **Turning it off** points recorders back at the segment spool. Let the
  compactor empty its spool first (`ls /data/algo-mm-compaction-spool`), or
  forward what is left by hand: events there are never ingested.

Check it on the host:

```sh
systemctl status algo-mm-segment-compactor.service
journalctl -u algo-mm-segment-compactor.service -n 50 --no-pager
ls /data/algo-mm-compaction-spool | wc -l
```

### Recorder diagnostics

Recorders with diagnostic-spool support report skipped unconfigured-market
events and keep recording configured markets. Other errors can still stop a
recorder.

- `MARKET_DATA_DIAGNOSTIC_SPOOL` selects the diagnostic spool.
- The spool exists so a database outage never stalls recording: events
  accumulate as files and the ingest job drains them on its next run.
- Diagnostic ingestion runs after segment ingestion in
  `algo-mm-spool-ingest.service` and cannot fail it, since segments are
  already committed by then. An unparseable event stays in the spool.
- Summaries go to `market_data_diagnostics`, keyed by
  `(exchange, kind, detail_key, first_block, first_log_index)`, so
  re-ingesting a summary updates it instead of duplicating it.

```sql
SELECT exchange, kind, detail_key, event_count, first_block, last_block, observed_at
FROM market_data_diagnostics
WHERE kind = 'unconfigured_market'
ORDER BY observed_at DESC;
```

A market listed here had its events skipped and has no data: add it to the
recorder's `instruments` and backfill the range it covers.

### Missing segment files

- Spool ingestion moves an entry whose segment file is missing into
  `<segment_spool_root>/retry/`, preserving the original event. A JSON report
  under `retry/errors/` records the missing path, error, and last check time.
- The job reports `missing_event_count` and `missing_events`, then continues
  with valid entries. Database, permission, and other storage errors still
  fail the job.
- Every ingest run retries both the main queue and the retry queue. Restore
  the segment at its recorded path to retry it automatically.
- Only events imported into PostgreSQL are removed, along with their retry
  reports. Do not delete a retry event until its missing data has been
  investigated.

### Unresolved markets

- A segment's market comes from the `market_definition` its header carries,
  else from its market directory's sidecar (`legacy-market.json`), written
  for segments recorded before their venue wrote definitions; see
  [Older segments: sidecars](../architecture/market-definitions.md#older-segments-sidecars).
  No checked-in config is read.
- The importer never falls back to raw addresses, numeric IDs, or directory
  names as symbols, for any venue.
- Spool ingestion logs the unresolved market directory and event path,
  leaves the event queued, and continues. Write the market directory's
  sidecar to retry on the next run. Entries with an unrecognized segment path
  also stay queued.
- The daily catalog build (`catalog.py build`) logs each unresolved market
  directory once and skips its segments. Local scans (`upsert-local`) and
  manifest imports reject unresolved markets.
