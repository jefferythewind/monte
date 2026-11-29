# Control Repo

The private configuration of one algo-trading installation: its colos, each
host's deployment configs, and its prod strategies. Rules for changing it are
in [AGENTS.md](AGENTS.md); how strategies are version-controlled is in
[prod/README.md](prod/README.md).

This folder is algo-trading's example of one. Its configs use placeholder
values (documentation addresses, a `your-org` repo URL, and
`rclone.conf.example`), which the deployment helper refuses, so nothing can be
deployed from it as it is.

## Set Up Your Own

1. Copy this folder into a new private repo, beside your algo-trading
   checkout:

   ```sh
   cp -R algo-trading/control-repo-example ~/git/algo-control
   cd ~/git/algo-control
   git init -b main
   git remote add origin git@github.com:<your-org>/algo-control.git
   ```

2. Point your shell at it, on every control host (laptop or sandbox):

   ```sh
   export ALGO_CONTROL_REPO=~/git/algo-control
   ```

3. List your colos in `deploy/colos.csv`.
4. For each host, rename or copy a folder under `deploy/hosts/` and replace
   its example values: `host`, `repo_url`, and the services config's `colo`
   and `recorders`. Copy `deploy/rclone.conf.example` to `deploy/rclone.conf`
   (git-ignored), fill it in, and point `local_rclone_config_path` at
   `../../rclone.conf`.
5. Validate and deploy from algo-trading; see [AGENTS.md](AGENTS.md#deploying)
   and algo-trading's `docs/operations/deployment.md`.
6. Commit and push. The deployment helper executes only committed configs.
