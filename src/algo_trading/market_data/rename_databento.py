"""Rename the archived Databento markets to their namespaced IDs.

Databento markets were first recorded as `DATABENTO.<symbol>` under
`databento/events/<raw symbol>/`. They are now `DB.<namespace>.<symbol>` under
`db/<namespace>/events/<raw symbol>/` (see `crates/venues/src/databento.rs`),
so one symbol can be recorded from more than one dataset. Every recorded
market came from `EQUS.MINI`, namespace `EQUSM`.

The rename runs in three steps, each a subcommand, each a dry run unless
given `--apply`:

1. `rewrite`: write every closed segment under `databento/events/` to its new
   path with a new header: `exchange` `db`, `market_symbol` `EQUSM.<symbol>`,
   and a `market_definition` naming `DB.EQUSM.<symbol>`, which segments
   recorded before definitions existed gain here, so their sidecars are no
   longer needed. Only the header changes: the data blocks and sync marker
   are copied byte for byte, and each written file is checked to hold exactly
   the original's blocks. The output is a pure function of the input, so any
   host with a copy of the archive produces the same bytes. Leaves the old
   tree in place.
2. `register`: in the segment index, add a row for every rewritten segment
   (`upload_pending`, so the upload timer copies it to object storage) and
   delete the rows of the old paths, in one transaction. Refuses if the index
   holds an old segment the rewrite did not produce.
3. `cleanup`: once every new row is `uploaded` or `verified`, delete the old
   objects and catalog manifests from object storage, export and upload the
   manifests of every date the archive covers, and delete the old local tree.
   Without `--database-url` and `--remote` (a research host's copy) it only
   checks the rewrite and deletes the old local tree.

Stop the Databento recorder first: a segment it still has open is refused.
"""

from __future__ import annotations

import argparse
import csv
import json
import os
import re
import shutil
import subprocess
import tempfile
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from pathlib import Path

from algo_trading.market_data.catalog import segment_from_path
from algo_trading.market_data.legacy_market import LEGACY_MARKET_FILE, read_sidecar
from algo_trading.market_data.metadata_db import (
    DEFAULT_TABLE_NAME,
    REMOTE_READY_STATUSES,
    SEGMENT_COLUMNS,
    build_upsert_script,
    export_manifests_from_database,
    segment_row,
)
from algo_trading.market_data.psql import (
    psql_copy_path,
    psql_env,
    quote_table_name,
    run_psql_checked,
    run_psql_file,
)
from algo_trading.market_data.sync import (
    DEFAULT_CATALOG_PREFIX,
    DEFAULT_DATA_PREFIX,
    ObjectStore,
    build_manifest_upload_plan,
    execute_manifest_upload_plan,
)

Runner = Callable[[list[str]], subprocess.CompletedProcess[str]]

OLD_DIR = "databento"
OLD_VENUE = "DATABENTO"
NEW_DIR = "db"
NEW_VENUE = "DB"
STREAM = "events"
#: Each dataset's namespace, as `DATASETS` in crates/venues/src/databento.rs
#: names it. Only datasets recorded under the old names are listed.
NAMESPACES = {"EQUS.MINI": "EQUSM"}
#: Every market recorded before definitions existed came from EQUS.MINI.
LEGACY_DATASET = "EQUS.MINI"

AVRO_MAGIC = b"Obj\x01"
SYNC_SIZE = 16
CLOSED_SEGMENT = re.compile(r"^\d+_\d+\.avro$")
OPEN_SEGMENT = re.compile(r"^\d+\.avro$")


class RenameError(RuntimeError):
    """The archive is not in a state the rename can proceed from."""


# --- Naming -----------------------------------------------------------------


def symbol_part(raw_symbol: str) -> str:
    """The instrument symbol for a raw symbol: uppercase ASCII letters and
    digits only, as `symbol_part` in crates/venues names it."""
    part = "".join(ch.upper() for ch in raw_symbol if ch.isascii() and ch.isalnum())
    if not part:
        raise RenameError(f"Databento raw symbol {raw_symbol!r} has no letters or digits")
    return part


def new_definition(raw_symbol: str, dataset: str) -> dict[str, object]:
    """The definition the recorder now writes for `raw_symbol` in `dataset`,
    with its fields in the recorder's order."""
    namespace = NAMESPACES.get(dataset)
    if namespace is None:
        raise RenameError(f"no namespace for Databento dataset {dataset}")
    return {
        "schema_version": 1,
        "instrument": f"{NEW_VENUE}.{namespace}.{symbol_part(raw_symbol)}",
        "raw_symbol": raw_symbol,
        "dataset": dataset,
        "kind": "equity",
        "base": raw_symbol,
        "quote": "USD",
    }


def encode_definition(definition: dict[str, object]) -> bytes:
    """`definition` as serde_json writes it: compact, fields in order."""
    return json.dumps(definition, separators=(",", ":")).encode("utf-8")


# --- Avro headers -----------------------------------------------------------


@dataclass(frozen=True)
class AvroHeader:
    metadata: list[tuple[str, bytes]]
    sync: bytes
    #: Where the data blocks start.
    data_offset: int


def parse_header(data: bytes, path: Path) -> AvroHeader:
    if not data.startswith(AVRO_MAGIC):
        raise RenameError(f"not an Avro object container file: {path}")
    position = len(AVRO_MAGIC)

    def read_long() -> int:
        nonlocal position
        value = shift = 0
        while True:
            if position >= len(data):
                raise RenameError(f"truncated Avro header: {path}")
            byte = data[position]
            position += 1
            value |= (byte & 0x7F) << shift
            if not byte & 0x80:
                return (value >> 1) ^ -(value & 1)
            shift += 7

    def read_bytes() -> bytes:
        nonlocal position
        length = read_long()
        end = position + length
        if length < 0 or end > len(data):
            raise RenameError(f"truncated Avro header: {path}")
        value = data[position:end]
        position = end
        return value

    metadata: list[tuple[str, bytes]] = []
    while True:
        count = read_long()
        if count == 0:
            break
        if count < 0:
            count = -count
            read_long()  # the block's byte size
        for _ in range(count):
            key = read_bytes().decode("utf-8")
            metadata.append((key, read_bytes()))
    sync = data[position : position + SYNC_SIZE]
    if len(sync) != SYNC_SIZE:
        raise RenameError(f"truncated Avro header: {path}")
    return AvroHeader(metadata=metadata, sync=sync, data_offset=position + SYNC_SIZE)


def _zigzag(value: int) -> bytes:
    encoded = (value << 1) ^ (value >> 63)
    out = bytearray()
    while True:
        byte = encoded & 0x7F
        encoded >>= 7
        if encoded:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            return bytes(out)


def encode_header(metadata: Sequence[tuple[str, bytes]], sync: bytes) -> bytes:
    out = bytearray(AVRO_MAGIC)
    if metadata:
        out += _zigzag(len(metadata))
        for key, value in metadata:
            key_bytes = key.encode("utf-8")
            out += _zigzag(len(key_bytes)) + key_bytes
            out += _zigzag(len(value)) + value
    out += _zigzag(0)
    out += sync
    return bytes(out)


def renamed_metadata(
    metadata: Sequence[tuple[str, bytes]],
    *,
    sidecar_raw_symbol: str | None,
    path: Path,
) -> tuple[list[tuple[str, bytes]], dict[str, object]]:
    """`metadata` under the new names, and the definition it now carries.
    Every other key keeps its value and place."""
    values = dict(metadata)
    if "market_definition" in values:
        old = json.loads(values["market_definition"])
        raw_symbol, dataset = old["raw_symbol"], old["dataset"]
        expected = f"{OLD_VENUE}.{symbol_part(raw_symbol)}"
        if old.get("instrument") != expected:
            raise RenameError(
                f"{path} names {old.get('instrument')}, not {expected}: not an old Databento segment"
            )
    elif sidecar_raw_symbol is not None:
        raw_symbol, dataset = sidecar_raw_symbol, LEGACY_DATASET
    else:
        raise RenameError(f"{path} has no market_definition and its market directory no sidecar")
    definition = new_definition(raw_symbol, dataset)
    replaced = {
        "exchange": NEW_DIR.encode(),
        "market_symbol": str(definition["instrument"]).split(".", 1)[1].encode(),
        "market_definition": encode_definition(definition),
    }
    out = [(key, replaced.pop(key, value)) for key, value in metadata]
    out += list(replaced.items())
    return out, definition


# --- Step 1: rewrite --------------------------------------------------------


@dataclass(frozen=True)
class SegmentMove:
    source: Path
    target: Path
    #: The raw symbol the market directory's sidecar names, if it has one.
    sidecar_raw_symbol: str | None

    def old_relative(self, root: Path) -> str:
        return self.source.relative_to(root).as_posix()

    def new_relative(self, root: Path) -> str:
        return self.target.relative_to(root).as_posix()


@dataclass(frozen=True)
class RewritePlan:
    moves: tuple[SegmentMove, ...]
    #: Empty files a run left open, which hold no rows: not rewritten.
    empty_open: tuple[Path, ...]


def _market_dataset(market_dir: Path, sidecar_raw_symbol: str | None) -> str:
    """The dataset a market directory was recorded from, by its newest
    segment's definition, else its sidecar's (always EQUS.MINI)."""
    for path in sorted(market_dir.rglob("*.avro"), reverse=True):
        if not CLOSED_SEGMENT.match(path.name):
            continue
        for key, value in parse_header(path.read_bytes(), path).metadata:
            if key == "market_definition":
                return str(json.loads(value)["dataset"])
    if sidecar_raw_symbol is None:
        raise RenameError(f"{market_dir} has no segment with a market_definition and no sidecar")
    return LEGACY_DATASET


def plan_rewrite(market_data_root: Path) -> RewritePlan:
    stream_root = market_data_root / OLD_DIR / STREAM
    if not stream_root.is_dir():
        raise RenameError(f"no old Databento archive at {stream_root}")
    moves: list[SegmentMove] = []
    empty_open: list[Path] = []
    for market_dir in sorted(path for path in stream_root.iterdir() if path.is_dir()):
        sidecar = read_sidecar(market_dir)
        sidecar_raw_symbol = None
        if sidecar is not None:
            if sidecar.get("instrument") != f"{OLD_VENUE}.{symbol_part(market_dir.name)}":
                raise RenameError(f"{market_dir / LEGACY_MARKET_FILE} does not name this market")
            sidecar_raw_symbol = str(sidecar["market"]["raw_symbol"])
        dataset = _market_dataset(market_dir, sidecar_raw_symbol)
        namespace_dir = NAMESPACES[dataset].lower()
        target_dir = market_data_root / NEW_DIR / namespace_dir / STREAM / market_dir.name
        for path in sorted(market_dir.rglob("*")):
            if path.is_dir() or path.name == LEGACY_MARKET_FILE:
                continue
            if OPEN_SEGMENT.match(path.name):
                if path.stat().st_size == 0:
                    empty_open.append(path)
                    continue
                raise RenameError(
                    f"{path} is still open: stop the Databento recorder, which finalizes "
                    "its segments, before renaming"
                )
            if not CLOSED_SEGMENT.match(path.name):
                raise RenameError(f"unexpected file in the Databento archive: {path}")
            moves.append(
                SegmentMove(
                    source=path,
                    target=target_dir / path.relative_to(market_dir),
                    sidecar_raw_symbol=sidecar_raw_symbol,
                )
            )
    return RewritePlan(moves=tuple(moves), empty_open=tuple(empty_open))


def rewritten_bytes(move: SegmentMove) -> bytes:
    data = move.source.read_bytes()
    header = parse_header(data, move.source)
    metadata, _ = renamed_metadata(
        header.metadata, sidecar_raw_symbol=move.sidecar_raw_symbol, path=move.source
    )
    return encode_header(metadata, header.sync) + data[header.data_offset :]


def verify_rewrite(move: SegmentMove) -> None:
    """Raise unless the target holds the source's data blocks and sync marker
    unchanged behind the expected new header."""
    source = move.source.read_bytes()
    target = move.target.read_bytes()
    old = parse_header(source, move.source)
    new = parse_header(target, move.target)
    expected, _ = renamed_metadata(
        old.metadata, sidecar_raw_symbol=move.sidecar_raw_symbol, path=move.source
    )
    if new.metadata != expected:
        raise RenameError(f"{move.target} does not carry the renamed header of {move.source}")
    if new.sync != old.sync or target[new.data_offset :] != source[old.data_offset :]:
        raise RenameError(f"{move.target} does not hold the data blocks of {move.source}")


def apply_rewrite(plan: RewritePlan) -> tuple[int, int]:
    """Write every target; `(written, already_there)`. A target already
    holding exactly the rewrite is left as is; any other is refused."""
    written = existing = 0
    for move in plan.moves:
        content = rewritten_bytes(move)
        if move.target.exists():
            if move.target.read_bytes() != content:
                raise RenameError(f"{move.target} exists and differs from the rewrite of {move.source}")
            existing += 1
        else:
            move.target.parent.mkdir(parents=True, exist_ok=True)
            fd, tmp = tempfile.mkstemp(dir=move.target.parent, prefix=".rename-", suffix=".tmp")
            try:
                with os.fdopen(fd, "wb") as handle:
                    handle.write(content)
                    handle.flush()
                    os.fsync(handle.fileno())
                os.replace(tmp, move.target)
            except BaseException:
                Path(tmp).unlink(missing_ok=True)
                raise
            written += 1
        verify_rewrite(move)
    return written, existing


# --- Step 2: register -------------------------------------------------------


def build_register_script(
    *,
    rows_csv: Path,
    old_keys_csv: Path,
    table_name: str,
    data_prefix: str,
) -> str:
    """Upsert the rewritten segments' rows and delete the old paths' rows in
    one transaction, refusing if the index holds an old segment that the
    rewrite did not produce."""
    table = quote_table_name(table_name)
    old_prefix = f"{data_prefix.strip('/')}/{OLD_DIR}/"
    upsert = build_upsert_script(csv_path=rows_csv, table_name=table_name)
    body = upsert.removeprefix("BEGIN;\n").rsplit("COMMIT;", 1)[0]
    return f"""BEGIN;

CREATE TEMP TABLE databento_rewritten (object_key TEXT PRIMARY KEY) ON COMMIT DROP;
\\copy databento_rewritten (object_key) FROM '{psql_copy_path(old_keys_csv)}' WITH (FORMAT csv, HEADER true)

DO $$
DECLARE missing BIGINT;
BEGIN
    SELECT count(*) INTO missing FROM {table}
    WHERE object_key LIKE '{old_prefix}%'
      AND object_key NOT IN (SELECT object_key FROM databento_rewritten);
    IF missing > 0 THEN
        RAISE EXCEPTION '% indexed Databento segments were not rewritten: rewrite every copy first', missing;
    END IF;
END $$;
{body}
DELETE FROM {table} WHERE object_key LIKE '{old_prefix}%';

COMMIT;
"""


def write_register_csvs(
    *,
    market_data_root: Path,
    plan: RewritePlan,
    data_prefix: str,
    rows_csv: Path,
    old_keys_csv: Path,
) -> int:
    prefix = data_prefix.strip("/")
    with rows_csv.open("w", newline="", encoding="utf-8") as rows_handle, old_keys_csv.open(
        "w", newline="", encoding="utf-8"
    ) as keys_handle:
        rows = csv.DictWriter(rows_handle, fieldnames=SEGMENT_COLUMNS)
        rows.writeheader()
        keys = csv.writer(keys_handle)
        keys.writerow(["object_key"])
        for move in plan.moves:
            verify_rewrite(move)
            segment = segment_from_path(market_data_root, move.target, closed_only=True)
            if segment is None:
                raise RenameError(f"{move.target} is not a closed segment the catalog recognises")
            rows.writerow(
                segment_row(
                    market_data_root=market_data_root,
                    segment=segment,
                    data_prefix=data_prefix,
                    status="upload_pending",
                    codec=None,
                    closed_at=_mtime_iso(move.source),
                )
            )
            keys.writerow([f"{prefix}/{move.old_relative(market_data_root)}"])
    return len(plan.moves)


def _mtime_iso(path: Path) -> str:
    from datetime import UTC, datetime

    return datetime.fromtimestamp(path.stat().st_mtime, UTC).isoformat().replace("+00:00", "Z")


# --- Step 3: cleanup --------------------------------------------------------


def build_upload_check_script(*, csv_path: Path, table_name: str, data_prefix: str) -> str:
    table = quote_table_name(table_name)
    prefix = data_prefix.strip("/")
    ready = ", ".join(f"'{status}'" for status in REMOTE_READY_STATUSES)
    # psql reads a \copy to the end of its line, so the query is one line.
    query = (
        f"SELECT count(*) FILTER (WHERE object_key LIKE '{prefix}/{NEW_DIR}/%' "
        f"AND status NOT IN ({ready})) AS new_not_uploaded, "
        f"count(*) FILTER (WHERE object_key LIKE '{prefix}/{OLD_DIR}/%') AS old_rows "
        f"FROM {table}"
    )
    return f"\\copy ({query}) TO '{psql_copy_path(csv_path)}' WITH (FORMAT csv, HEADER true)\n"


def covered_dates(market_data_root: Path) -> list[str]:
    """Every UTC date the new Databento tree has a segment for."""
    dates = set()
    for path in (market_data_root / NEW_DIR).rglob("*.avro"):
        year, month, day = path.parts[-4:-1]
        dates.add(f"{year}-{month}-{day}")
    return sorted(dates)


def _check_uploads(
    *, database_url: str, table_name: str, data_prefix: str, runner: Runner, psql_bin: str
) -> None:
    with tempfile.TemporaryDirectory(prefix="algo-mm-databento-rename-") as tmp:
        csv_path = Path(tmp) / "check.csv"
        script = Path(tmp) / "check.sql"
        script.write_text(
            build_upload_check_script(csv_path=csv_path, table_name=table_name, data_prefix=data_prefix),
            encoding="utf-8",
        )
        run_psql_file(runner, psql_bin=psql_bin, script_path=script, env=psql_env(database_url))
        with csv_path.open(encoding="utf-8") as handle:
            counts = next(csv.DictReader(handle))
    if int(counts["old_rows"]):
        raise RenameError(f"the index still has {counts['old_rows']} old Databento rows: run register first")
    if int(counts["new_not_uploaded"]):
        raise RenameError(
            f"{counts['new_not_uploaded']} renamed Databento segments are not uploaded yet: "
            "wait for the upload timer"
        )


# --- CLI --------------------------------------------------------------------


def _report_plan(plan: RewritePlan, root: Path) -> None:
    markets = sorted({move.source.relative_to(root).parts[2] for move in plan.moves})
    print(f"{len(plan.moves)} segments in {len(markets)} markets: {', '.join(markets)}")
    for path in plan.empty_open:
        print(f"skipping empty open segment {path}")


def run_rewrite(args: argparse.Namespace) -> int:
    root = Path(args.market_data_root)
    plan = plan_rewrite(root)
    _report_plan(plan, root)
    if not args.apply:
        for move in plan.moves[:5]:
            print(f"  {move.old_relative(root)} -> {move.new_relative(root)}")
        print("dry run: pass --apply to write")
        return 0
    written, existing = apply_rewrite(plan)
    print(f"wrote and verified {written} segments; {existing} already rewritten and verified")
    return 0


def run_register(args: argparse.Namespace, runner: Runner = run_psql_checked) -> int:
    root = Path(args.market_data_root)
    plan = plan_rewrite(root)
    _report_plan(plan, root)
    with tempfile.TemporaryDirectory(prefix="algo-mm-databento-rename-") as tmp:
        rows_csv = Path(tmp) / "rows.csv"
        old_keys_csv = Path(tmp) / "old_keys.csv"
        count = write_register_csvs(
            market_data_root=root,
            plan=plan,
            data_prefix=args.data_prefix,
            rows_csv=rows_csv,
            old_keys_csv=old_keys_csv,
        )
        if not args.apply:
            print(f"dry run: would register {count} rows and delete the old Databento rows")
            return 0
        script = Path(tmp) / "register.sql"
        script.write_text(
            build_register_script(
                rows_csv=rows_csv,
                old_keys_csv=old_keys_csv,
                table_name=args.table,
                data_prefix=args.data_prefix,
            ),
            encoding="utf-8",
        )
        run_psql_file(runner, psql_bin=args.psql_bin, script_path=script, env=psql_env(args.database_url))
    print(f"registered {count} renamed segments as upload_pending and deleted the old rows")
    return 0


def run_cleanup(
    args: argparse.Namespace,
    runner: Runner = run_psql_checked,
    command_runner: Runner | None = None,
) -> int:
    command_runner = command_runner or (lambda argv: subprocess.run(argv, check=True, text=True))
    root = Path(args.market_data_root)
    plan = plan_rewrite(root)
    _report_plan(plan, root)
    for move in plan.moves:
        verify_rewrite(move)
    remote = bool(args.database_url and args.remote)
    if bool(args.database_url) != bool(args.remote):
        raise RenameError("give both --database-url and --remote, or neither for a local copy")
    store = ObjectStore(remote=args.remote, data_prefix=args.data_prefix, catalog_prefix=args.catalog_prefix) if remote else None
    if remote:
        _check_uploads(
            database_url=args.database_url,
            table_name=args.table,
            data_prefix=args.data_prefix,
            runner=runner,
            psql_bin=args.psql_bin,
        )
    old_tree = root / OLD_DIR
    if not args.apply:
        if store is not None:
            print(f"would delete {store.remote_path(args.data_prefix, OLD_DIR)}")
            print(f"would delete {store.remote_path(args.catalog_prefix, OLD_VENUE)}")
            print(f"would export and upload manifests for {len(covered_dates(root))} dates")
        print(f"would delete {old_tree}")
        print("dry run: pass --apply to delete")
        return 0
    if store is not None:
        for path in (
            store.remote_path(args.data_prefix, OLD_DIR),
            store.remote_path(args.catalog_prefix, OLD_VENUE),
        ):
            command_runner([args.rclone_bin, "purge", path])
            print(f"deleted {path}")
        with tempfile.TemporaryDirectory(prefix="algo-mm-databento-manifests-") as catalog_root:
            for date in covered_dates(root):
                export_manifests_from_database(
                    catalog_root=catalog_root,
                    market_data_root=root,
                    database_url=args.database_url,
                    date=date,
                    table_name=args.table,
                    data_prefix=args.data_prefix,
                    psql_bin=args.psql_bin,
                    runner=runner,
                )
            upload = build_manifest_upload_plan(catalog_root=catalog_root, store=store)
            execute_manifest_upload_plan(upload, rclone_bin=args.rclone_bin, runner=command_runner)
            print(f"uploaded {len(upload.actions)} manifests")
    shutil.rmtree(old_tree)
    print(f"deleted {old_tree}")
    return 0


def arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    commands = parser.add_subparsers(dest="command", required=True)
    for name, help_text in (
        ("rewrite", "write every old segment to its new path and header"),
        ("register", "index the rewritten segments and drop the old rows"),
        ("cleanup", "delete the old objects, manifests, and local tree"),
    ):
        command = commands.add_parser(name, help=help_text)
        command.add_argument("--market-data-root", required=True)
        command.add_argument("--apply", action="store_true", help="act; without it, a dry run")
        if name in {"register", "cleanup"}:
            command.add_argument("--database-url", required=name == "register")
            command.add_argument("--table", default=DEFAULT_TABLE_NAME)
            command.add_argument("--data-prefix", default=DEFAULT_DATA_PREFIX)
            command.add_argument("--psql-bin", default="psql")
        if name == "cleanup":
            command.add_argument("--remote", help="rclone remote, e.g. hetzner:bucket")
            command.add_argument("--catalog-prefix", default=DEFAULT_CATALOG_PREFIX)
            command.add_argument("--rclone-bin", default="rclone")
    return parser


def main(argv: list[str] | None = None) -> int:
    args = arg_parser().parse_args(argv)
    try:
        if args.command == "rewrite":
            return run_rewrite(args)
        if args.command == "register":
            return run_register(args)
        return run_cleanup(args)
    except RenameError as error:
        print(f"error: {error}")
        return 1

