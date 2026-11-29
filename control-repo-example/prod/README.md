# Prod Strategies

What runs in prod, version-controlled, so "what changed, when, and why" has
an answer. Without it, the only copy of a live strategy is in `/data/runtime/`
on the host. The principles behind this layout are in algo-trading's
`docs/operations/strategy-repo.md`.

Two rules are not optional:

- `runtime.json` must not embed the strategy or set `strategy_path`;
  `algo_mm_bot` takes the strategy separately.
- Secrets, including `secrets.env`, never go in git.

## Layout

```text
prod/
  index.json
  strategies/
    NNNNN_<name>/
      strategy.json
      runtime.json
      changelog.md
      build.py             optional: what generates strategy.json
      research/            optional
```

Name each directory `NNNNN_<name>`, where `NNNNN` is the five-digit prod
strategy id (the `--prod-strategy-id` value). Never reuse a retired id. A
different instrument or venue, or a separate unit of risk on the same one,
gets a new id; parameters may change under one.

## Strategy Registry

`index.json` lists every prod strategy id and its state. An entry:

```json
{
  "id": 1,
  "product_traded": "<VENUE>.<INSTRUMENT>",
  "strategy_json": "prod/strategies/00001_<name>/strategy.json",
  "runtime_json": "prod/strategies/00001_<name>/runtime.json",
  "notes": "<systemd unit>, <trading in Normal | Stopped | not deployed>. <wallet or account, and how it is funded>. <size, inventory limits, edge>. <caveats>"
}
```

`notes` holds what an operator needs before touching the strategy:

- the systemd unit, and whether it is trading, `Stopped`, or not deployed;
- the wallet or venue account and how it is funded;
- current size, inventory limits, and edge;
- known caveats, such as parameters never validated in strategy simulation or
  drawdown limits larger than the account's collateral.

Update the entry in the same commit as any change that adds, retires,
renames, or materially changes a strategy.

## Strategy Directory

- `strategy.json` and `runtime.json`, byte-for-byte identical to the host
  copies (algo-trading's `docs/architecture/prod-strategy-architecture.md`,
  "Artifacts").
- Put the prod strategy id into `runtime.json` too, in `strategy_id`
  (`Strategy:<name>_00001`). The strategy process writes the strategy's files
  to `/data/post_trade/<name>_00001/`, named after it, so records from
  different strategies never mix.
- A strategy built by a script keeps the script beside the JSON. Commit the
  generated JSON too, since that is what was deployed.

## Changelog

`changelog.md` gets one entry per deployed version, newest last:

```markdown
# v<N> - <what changed> - <YYYY-MM-DD> GMT

- <parameter> <old> -> <new>. <Why, with evidence: a strategy simulation
  result, live fills, or a venue reject.>
- Validated in strategy simulation over <range>: <result>. (Or: not
  validated, and why.)
- Deployed to <runtime directory> as <systemd unit>, loaded in Stopped at
  <time> GMT, switched to Normal at <time> GMT after <check>.
- algo-trading commit: <git_commit= from the startup log>.
- Strategy hash: <sha256sum of strategy.json>.
```

Each entry records:

- **What changed, as `old -> new`**, for every parameter touched, or "No
  behaviour change".
- **Why**, with evidence.
- **Whether it was validated in strategy simulation.** Say so if not;
  otherwise an unvalidated change looks the same as a validated one.
- **How it was deployed**: runtime directory, systemd unit, and the mode it
  loaded in.
- **The `sha256sum` of the deployed `strategy.json`**, to check the host copy
  against this repo.
- **The algo-trading commit the process ran**, from the `git_commit=` line it
  logs at startup.

When first adding a strategy that is already running, copy both files from
the host unchanged, record their hashes, and note no behaviour change. Make
parameter changes in later versions.

## Research

`research/` holds what is needed to reproduce the decision to deploy:

- `README.md`: the question, the method, and the exact commands to rerun it.
- `REPORT.md`: results, including negative ones (simulation lost money after
  fees, or the market traded too little to measure fill PnL).
- Scripts that use an algo-trading checkout found through an environment
  variable such as `ALGO_TRADING_ROOT`. Name any algo-trading fix the results
  depend on.
- `artifacts/`: small outputs such as the fitted valuation, the fit report,
  and the runtime audit, plus `data_sha256.txt` with hashes of the sample
  tables (which can be gigabytes, so are not committed).

## What Not To Commit

- `secrets.env`, `STRATEGY_PRIVATE_KEY`, or anything holding keys or RPC
  credentials. `.gitignore` covers the usual names.
- Market data, sample tables, and post-trade outputs; commit hashes or
  summaries.
- Build output and Python caches.

Wallet addresses and venue account numbers are public and belong in the
registry notes.

## Workflow

1. One PR per strategy change, titled with the strategy (for example
   `strategy 7 - narrow edge to 6 bps`), with the `strategy.json` and
   `runtime.json` diff, the changelog entry, and the registry update.
2. Run strategy simulation on the new `strategy.json` before merging. Put the
   result in the changelog or `research/REPORT.md`, or record why it was
   skipped.
3. After merging, copy the files to the host's runtime directory and check
   `sha256sum` against the changelog.
4. Load in `Stopped` and check the strategy before switching to `Normal`
   (algo-trading's `docs/operations/live-strategies.md`, "Check Before
   Trading").
5. If the host was changed directly during an incident, copy the host files
   back into this repo as a new version.
