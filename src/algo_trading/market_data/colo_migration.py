"""Move a host's market data into its colo's trees.

Before colos, a host's segments were under ``market-data/v1/`` and its
manifests under ``catalog/v1/`` in object storage, and directly under
``/data/market_data`` and ``/data/algo-mm-catalog`` on disk. Each colo now
has its own trees (see ``colo.py``). This moves one host's data there, in
steps, each a subcommand and each a dry run unless given ``--apply``:

1. ``add-column``: give the segment index its ``colo`` column, defaulting to
   ``fal`` so code from before colos keeps inserting rows, and lead the time
   index with it. Safe to run any time before the new code is deployed.
2. ``copy-objects``: server-side copy ``market-data/v1/`` and ``catalog/v1/``
   to the colo's prefixes, then check every object arrived. Rerunnable: run it
   once ahead of the cutover for the bulk, and again during it for the rest.
3. ``rewrite-index``: in one transaction, prefix every old row's
   ``object_key`` with the colo, move its ``local_path`` into the colo's tree,
   and set its colo. Refuses if the index already holds rows under the colo's
   prefix, which would collide.
4. ``move-local``: rename every entry of a local root into its colo tree, on
   the same filesystem, so nothing is copied. Run it for the market data root
   and the catalog root. Refuses while a segment spool holds events: they name
   the old paths.
5. ``drop-default``: drop the column's default, so a row that does not name
   its colo is refused. Run once every host runs the new code.
6. ``delete-old-objects``: once every old object has a copy and no index row
   names an old key, delete the old prefixes.

Stop the recorders, compactor, spool ingestion, upload, and manifest export
before steps 3 and 4, and deploy the new services config (which names the
colo) before starting them again.
"""

from __future__ import annotations

import argparse
from collections.abc import Callable, Sequence
import os
from pathlib import Path
import subprocess
import tempfile

from algo_trading.market_data import colo as colo_layout
from algo_trading.market_data.metadata_db import (
    DEFAULT_DATABASE_URL_ENV,
    DEFAULT_TABLE_NAME,
    index_name,
)
from algo_trading.market_data.psql import (
    psql_env,
    quote_table_name,
    run_psql_checked,
    run_psql_file,
    sql_literal,
)
from algo_trading.market_data.spool_retry import spool_event_paths

# The colos that existed when the archive moved into colo trees; a local
# move leaves their trees alone.
MIGRATED_COLOS = ("fal", "tok")

# Where segments and manifests were before colos.
OLD_DATA_PREFIX = colo_layout.DATA_PREFIX
OLD_CATALOG_PREFIX = colo_layout.CATALOG_PREFIX
# rclone copies between two prefixes of one bucket server side; these keep
# many such small requests in flight.
RCLONE_PARALLEL_ARGS = ("--transfers", "64", "--checkers", "64")

Runner = Callable[..., subprocess.CompletedProcess[str]]
CommandRunner = Callable[[list[str]], subprocess.CompletedProcess[str]]


class MigrationError(RuntimeError):
    pass


# --- Step 1: add-column -----------------------------------------------------


def build_add_column_script(*, table_name: str) -> str:
    table = quote_table_name(table_name)
    time_index = index_name(table_name, "time")
    return f"""BEGIN;
ALTER TABLE {table} ADD COLUMN IF NOT EXISTS colo TEXT NOT NULL DEFAULT 'fal';
DROP INDEX IF EXISTS {time_index};
CREATE INDEX {time_index}
    ON {table} (colo, exchange, instrument_id, stream, segment_start_ns, segment_end_ns);
COMMIT;
"""


def build_drop_default_script(*, table_name: str) -> str:
    return f"ALTER TABLE {quote_table_name(table_name)} ALTER COLUMN colo DROP DEFAULT;\n"


# --- Step 2: copy-objects ---------------------------------------------------


def object_moves(remote: str, colo: str) -> tuple[tuple[str, str], ...]:
    """Each old prefix and the colo prefix it moves to, as rclone paths."""
    remote = remote.rstrip("/")
    sep = "" if remote.endswith(":") else "/"
    return (
        (f"{remote}{sep}{OLD_DATA_PREFIX}", f"{remote}{sep}{colo_layout.data_prefix(colo)}"),
        (f"{remote}{sep}{OLD_CATALOG_PREFIX}", f"{remote}{sep}{colo_layout.catalog_prefix(colo)}"),
    )


def copy_commands(remote: str, colo: str, *, rclone_bin: str) -> list[list[str]]:
    commands = []
    for source, target in object_moves(remote, colo):
        commands.append([rclone_bin, "copy", source, target, *RCLONE_PARALLEL_ARGS])
    return commands


def check_commands(remote: str, colo: str, *, rclone_bin: str) -> list[list[str]]:
    """Fail unless every old object has a copy of the same size. Sizes, not
    hashes: a multipart object's ETag is not its MD5, so hashes can differ
    between two copies of the same bytes."""
    commands = []
    for source, target in object_moves(remote, colo):
        commands.append(
            [rclone_bin, "check", source, target, "--one-way", "--size-only", *RCLONE_PARALLEL_ARGS]
        )
    return commands


# --- Step 3: rewrite-index --------------------------------------------------


def build_rewrite_index_script(*, table_name: str, colo: str, old_market_data_root: str) -> str:
    """Move every old row to its colo's key and local path in one transaction,
    refusing if a row already sits under the colo's prefix."""
    table = quote_table_name(table_name)
    old_prefix = f"{OLD_DATA_PREFIX}/"
    new_prefix = f"{colo_layout.data_prefix(colo)}/"
    old_root = old_market_data_root.rstrip("/") + "/"
    new_root = f"{colo_layout.colo_root(old_market_data_root, colo)}/"
    return f"""BEGIN;

DO $$
DECLARE existing BIGINT;
BEGIN
    SELECT count(*) INTO existing FROM {table} WHERE object_key LIKE {sql_literal(new_prefix + "%")};
    IF existing > 0 THEN
        RAISE EXCEPTION '% rows are already under {new_prefix}: they would collide', existing;
    END IF;
END $$;

UPDATE {table}
SET object_key = {sql_literal(new_prefix)} || substr(object_key, {len(old_prefix) + 1}),
    local_path = CASE
        WHEN local_path LIKE {sql_literal(old_root + "%")}
        THEN {sql_literal(new_root)} || substr(local_path, {len(old_root) + 1})
        ELSE local_path
    END,
    colo = {sql_literal(colo)},
    updated_at = now()
WHERE object_key LIKE {sql_literal(old_prefix + "%")};

COMMIT;
"""


def build_count_script(*, table_name: str, colo: str) -> str:
    table = quote_table_name(table_name)
    new_prefix = f"{colo_layout.data_prefix(colo)}/"
    return (
        f"SELECT count(*) FILTER (WHERE object_key LIKE {sql_literal(OLD_DATA_PREFIX + '/%')}), "
        f"count(*) FILTER (WHERE object_key LIKE {sql_literal(new_prefix + '%')}) "
        f"FROM {table};\n"
    )


def count_rows(
    *, database_url: str, table_name: str, colo: str, psql_bin: str, runner: Runner
) -> tuple[int, int]:
    """Rows under the old prefix, and rows under the colo's."""
    result = runner(
        [psql_bin, "-X", "-A", "-t", "-F", ",", "-v", "ON_ERROR_STOP=1",
         "-c", build_count_script(table_name=table_name, colo=colo)],
        env=psql_env(database_url),
    )
    old, new = result.stdout.strip().split(",")
    return int(old), int(new)


# --- Step 4: move-local -----------------------------------------------------


def plan_local_move(root: Path, colo: str) -> list[tuple[Path, Path]]:
    """Each entry of ``root`` and where it goes in the colo's tree. Colo
    trees are left alone, so a rerun moves only what is left."""
    target_root = colo_layout.colo_root(root, colo)
    moves = []
    for entry in sorted(root.iterdir()):
        if entry.name == colo or entry.name in MIGRATED_COLOS:
            continue
        target = target_root / entry.name
        if target.exists():
            raise MigrationError(f"{target} already exists; refusing to overwrite it with {entry}")
        moves.append((entry, target))
    return moves


def pending_spool_events(spool_roots: Sequence[Path]) -> list[Path]:
    events: list[Path] = []
    for spool in spool_roots:
        if spool.exists():
            events.extend(spool_event_paths(spool))
    return events


def apply_local_move(root: Path, colo: str, moves: list[tuple[Path, Path]]) -> None:
    target_root = colo_layout.colo_root(root, colo)
    target_root.mkdir(exist_ok=True)
    if os.stat(root).st_dev != os.stat(target_root).st_dev:
        raise MigrationError(f"{target_root} is on another filesystem; a move would copy")
    for source, target in moves:
        os.rename(source, target)


# --- CLI --------------------------------------------------------------------


def _run_sql(args: argparse.Namespace, sql: str, runner: Runner) -> None:
    database_url = os.environ.get(args.database_url_env)
    if not database_url:
        raise MigrationError(f"{args.database_url_env} is not set")
    with tempfile.TemporaryDirectory(prefix="algo-mm-colo-migration-") as tmp:
        script = Path(tmp) / "migration.sql"
        script.write_text(sql, encoding="utf-8")
        run_psql_file(runner, psql_bin=args.psql_bin, script_path=script, env=psql_env(database_url))


def run_add_column(args: argparse.Namespace, runner: Runner = run_psql_checked) -> int:
    sql = build_add_column_script(table_name=args.table)
    if not args.apply:
        print(sql, end="")
        print("dry run: pass --apply to run it")
        return 0
    _run_sql(args, sql, runner)
    print(f"{args.table} has a colo column, defaulting to fal")
    return 0


def run_drop_default(args: argparse.Namespace, runner: Runner = run_psql_checked) -> int:
    sql = build_drop_default_script(table_name=args.table)
    if not args.apply:
        print(sql, end="")
        print("dry run: pass --apply to run it")
        return 0
    _run_sql(args, sql, runner)
    print(f"{args.table}.colo has no default: every row must name its colo")
    return 0


def run_copy_objects(args: argparse.Namespace, command_runner: CommandRunner | None = None) -> int:
    command_runner = command_runner or _run_command
    copies = copy_commands(args.remote, args.colo, rclone_bin=args.rclone_bin)
    checks = check_commands(args.remote, args.colo, rclone_bin=args.rclone_bin)
    if not args.apply:
        for command in copies + checks:
            print(" ".join(command))
        print("dry run: pass --apply to copy and check")
        return 0
    for command in copies + checks:
        command_runner(command)
    print("every old object has a copy under the colo's prefixes")
    return 0


def run_rewrite_index(args: argparse.Namespace, runner: Runner = run_psql_checked) -> int:
    database_url = os.environ.get(args.database_url_env)
    if not database_url:
        raise MigrationError(f"{args.database_url_env} is not set")
    old, new = count_rows(
        database_url=database_url, table_name=args.table, colo=args.colo,
        psql_bin=args.psql_bin, runner=runner,
    )
    print(f"{old} rows under {OLD_DATA_PREFIX}/, {new} under {colo_layout.data_prefix(args.colo)}/")
    sql = build_rewrite_index_script(
        table_name=args.table, colo=args.colo, old_market_data_root=args.old_market_data_root
    )
    if not args.apply:
        print(sql, end="")
        print("dry run: pass --apply to rewrite them")
        return 0
    _run_sql(args, sql, runner)
    print(f"moved {old} rows to colo {args.colo}")
    return 0


def run_move_local(args: argparse.Namespace) -> int:
    root = Path(args.root)
    events = pending_spool_events([Path(path) for path in args.spool])
    if events:
        raise MigrationError(
            f"{len(events)} spool events are pending, such as {events[0]}: they name the old "
            "paths, so ingest them before moving"
        )
    moves = plan_local_move(root, args.colo)
    for source, target in moves:
        print(f"{'' if args.apply else 'would move '}{source} -> {target}")
    if not args.apply:
        print("dry run: pass --apply to move")
        return 0
    apply_local_move(root, args.colo, moves)
    print(f"moved {len(moves)} entries into {colo_layout.colo_root(root, args.colo)}")
    return 0


def run_delete_old_objects(
    args: argparse.Namespace,
    runner: Runner = run_psql_checked,
    command_runner: CommandRunner | None = None,
) -> int:
    command_runner = command_runner or _run_command
    database_url = os.environ.get(args.database_url_env)
    if not database_url:
        raise MigrationError(f"{args.database_url_env} is not set")
    old, _ = count_rows(
        database_url=database_url, table_name=args.table, colo=args.colo,
        psql_bin=args.psql_bin, runner=runner,
    )
    if old:
        raise MigrationError(f"{old} index rows still name {OLD_DATA_PREFIX}/: run rewrite-index")
    for command in check_commands(args.remote, args.colo, rclone_bin=args.rclone_bin):
        command_runner(command)
    purges = [[args.rclone_bin, "purge", source] for source, _ in object_moves(args.remote, args.colo)]
    if not args.apply:
        for command in purges:
            print(" ".join(command))
        print("dry run: pass --apply to delete")
        return 0
    for command in purges:
        command_runner(command)
        print(f"deleted {command[-1]}")
    return 0


def _run_command(argv: list[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(argv, check=True, text=True)


def arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="colo-migration", description="Move a host's market data into its colo's trees."
    )
    commands = parser.add_subparsers(dest="command", required=True)

    def database(command: argparse.ArgumentParser) -> None:
        command.add_argument("--database-url-env", default=DEFAULT_DATABASE_URL_ENV)
        command.add_argument("--table", default=DEFAULT_TABLE_NAME)
        command.add_argument("--psql-bin", default="psql")

    def storage(command: argparse.ArgumentParser) -> None:
        command.add_argument("--remote", required=True, help="rclone remote, e.g. hetzner:bucket")
        command.add_argument("--rclone-bin", default="rclone")

    def colo(command: argparse.ArgumentParser) -> None:
        command.add_argument("--colo", required=True, type=colo_layout.require_colo)

    def apply(command: argparse.ArgumentParser) -> None:
        command.add_argument("--apply", action="store_true", help="act; without it, a dry run")

    add_column = commands.add_parser("add-column", help="add the index's colo column")
    database(add_column)
    apply(add_column)

    copy = commands.add_parser("copy-objects", help="copy old objects to the colo's prefixes")
    storage(copy)
    colo(copy)
    apply(copy)

    rewrite = commands.add_parser("rewrite-index", help="move old index rows to the colo")
    database(rewrite)
    colo(rewrite)
    rewrite.add_argument(
        "--old-market-data-root",
        default=colo_layout.DEFAULT_MARKET_DATA_BASE,
        help="the market data root the old rows' local paths are under",
    )
    apply(rewrite)

    move = commands.add_parser("move-local", help="move a local root into its colo tree")
    colo(move)
    move.add_argument("--root", required=True, help="a market data or catalog root")
    move.add_argument(
        "--spool", action="append", default=[], help="a segment spool that must be empty first"
    )
    apply(move)

    drop_default = commands.add_parser("drop-default", help="drop the colo column's default")
    database(drop_default)
    apply(drop_default)

    delete = commands.add_parser("delete-old-objects", help="delete the old prefixes")
    database(delete)
    storage(delete)
    colo(delete)
    apply(delete)
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = arg_parser()
    args = parser.parse_args(argv)
    handlers = {
        "add-column": run_add_column,
        "copy-objects": run_copy_objects,
        "rewrite-index": run_rewrite_index,
        "move-local": run_move_local,
        "drop-default": run_drop_default,
        "delete-old-objects": run_delete_old_objects,
    }
    try:
        return handlers[args.command](args)
    except MigrationError as error:
        parser.exit(1, f"colo-migration: {error}\n")


if __name__ == "__main__":
    raise SystemExit(main())
