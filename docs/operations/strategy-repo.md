# Tracking Production Strategies

Suggestions for keeping a versioned record of what runs in prod, so "what
changed, when, and why" has an answer. Without one, the only copy of a live
strategy is in `/data/runtime/` on the host. None of this is required by
`algo-trading`; adapt it to your team.

Two rules are not optional:

- `runtime.json` must not embed the strategy or set `strategy_path`;
  `algo_mm_bot` takes the strategy separately.
- Secrets, including `secrets.env`, never go in Git.

## Principles

- **Keep prod strategies in the control repo.** Library, runtime, and test
  code belongs in `algo-trading`; a strategy's configs, research, and record
  of what ran belong in the installation's control repo, under `prod/`,
  beside its deployment configs (see
  [Control Hosts](host-roles.md#the-control-repo)).
  This repo's [`control-repo-example/`](../../control-repo-example/README.md)
  starts one with this layout.
- **Give each strategy an id.** Use it as `--prod-strategy-id`, in the
  strategy's directory name, and in its `strategy_id`, which names its output
  directory.
- **Behavior may change under an id; what it trades may not.** Valuation,
  actor parameters, sizes, and limits can change over time. A different
  instrument or venue, or a separate self-contained unit of risk (even on the
  same instrument), gets a new id, so each id has one meaningful PnL history
  and set of post-trade records.
- **Version-control the configs.** Commit `strategy.json` and `runtime.json`
  on every parameter change, so repo history is deployment history.
- **One folder per strategy, enough to rebuild it**: the build scripts,
  research and fitting code, and fitted outputs such as the valuation.
- **Do not commit fit data or trade records.** Sample tables, market data, and
  post-trade records are too large; commit hashes or summaries.

## Layout, Formats, And Workflow

[`control-repo-example/prod/README.md`](../../control-repo-example/prod/README.md)
has the details, so that a control repo copied from the example carries
them:

- the `prod/` layout and how strategy directories are named;
- the `index.json` registry entry, and what its `notes` must say;
- what each strategy directory holds, and the `strategy_id` that names its
  post-trade records;
- the `changelog.md` entry for each deployed version;
- the `research/` folder;
- what not to commit;
- the workflow from PR to loading on the host in `Stopped`.
