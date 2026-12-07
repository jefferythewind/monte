#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
NOTEBOOK_HOST="${NOTEBOOK_HOST:-127.0.0.1}"
NOTEBOOK_PORT="${NOTEBOOK_PORT:-8888}"
NOTEBOOK_DIR="${NOTEBOOK_DIR:-$ROOT}"
NOTEBOOK_LOG_DIR="${NOTEBOOK_LOG_DIR:-$ROOT/target/notebook_server}"
NOTEBOOK_LOG_FILE="${NOTEBOOK_LOG_FILE:-$NOTEBOOK_LOG_DIR/jupyter-${NOTEBOOK_PORT}.log}"
NOTEBOOK_PID_FILE="${NOTEBOOK_PID_FILE:-$NOTEBOOK_LOG_DIR/jupyter-${NOTEBOOK_PORT}.pid}"

usage() {
  cat <<'USAGE'
Usage: scripts/notebooks/start_notebook_server.sh [--daemon|--foreground] [jupyter args...]

Starts JupyterLab with numpy, pandas, matplotlib, and scipy available.

Options:
  --daemon       Run in the background and write logs under target/notebook_server.
  --foreground   Run in the foreground.
  -h, --help     Show this help.

Environment:
  NOTEBOOK_HOST      Bind host. Default: 127.0.0.1
  NOTEBOOK_PORT      Bind port. Default: 8888
  NOTEBOOK_DIR       Notebook root. Default: repo root
  NOTEBOOK_LOG_DIR   Daemon log directory. Default: target/notebook_server
USAGE
}

if [[ -t 1 ]]; then
  NOTEBOOK_MODE="${NOTEBOOK_MODE:-foreground}"
else
  NOTEBOOK_MODE="${NOTEBOOK_MODE:-daemon}"
fi

JUPYTER_ARGS=()
while (($#)); do
  case "$1" in
    --daemon | --detach | --background)
      NOTEBOOK_MODE="daemon"
      shift
      ;;
    --foreground)
      NOTEBOOK_MODE="foreground"
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    --)
      shift
      JUPYTER_ARGS+=("$@")
      break
      ;;
    *)
      JUPYTER_ARGS+=("$1")
      shift
      ;;
  esac
done

if [[ "$NOTEBOOK_MODE" != "daemon" && "$NOTEBOOK_MODE" != "foreground" ]]; then
  echo "NOTEBOOK_MODE must be daemon or foreground, got: $NOTEBOOK_MODE" >&2
  exit 2
fi

start_detached() {
  local log_file="$1"
  local pid_file="$2"
  shift 2
  python3 - "$log_file" "$pid_file" "$@" <<'PY'
import os
import sys

log_path, pid_path, *command = sys.argv[1:]
if not command:
    raise SystemExit("missing command")

pid = os.fork()
if pid:
    with open(pid_path, "w", encoding="utf-8") as handle:
        handle.write(f"{pid}\n")
    print(pid)
    raise SystemExit(0)

os.setsid()
os.umask(0o022)
stdin_fd = os.open(os.devnull, os.O_RDONLY)
log_fd = os.open(log_path, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
os.dup2(stdin_fd, 0)
os.dup2(log_fd, 1)
os.dup2(log_fd, 2)
if stdin_fd > 2:
    os.close(stdin_fd)
if log_fd > 2:
    os.close(log_fd)
os.execvp(command[0], command)
PY
}

if [[ "$NOTEBOOK_MODE" == "daemon" ]]; then
  mkdir -p "$NOTEBOOK_LOG_DIR"
  : >"$NOTEBOOK_LOG_FILE"
  if ((${#JUPYTER_ARGS[@]})); then
    notebook_pid="$(
      start_detached "$NOTEBOOK_LOG_FILE" "$NOTEBOOK_PID_FILE" \
        "$0" --foreground "${JUPYTER_ARGS[@]}"
    )"
  else
    notebook_pid="$(
      start_detached "$NOTEBOOK_LOG_FILE" "$NOTEBOOK_PID_FILE" \
        "$0" --foreground
    )"
  fi
  echo "started JupyterLab pid=$notebook_pid"
  echo "log: $NOTEBOOK_LOG_FILE"
  echo "pid: $NOTEBOOK_PID_FILE"

  for _ in {1..60}; do
    if ! kill -0 "$notebook_pid" 2>/dev/null; then
      echo "JupyterLab exited before it started. Last log lines:" >&2
      tail -40 "$NOTEBOOK_LOG_FILE" >&2
      exit 1
    fi
    if url="$(
      grep -Eo 'http://(127\.0\.0\.1|localhost):[0-9]+/lab\?token=[^[:space:]]+' "$NOTEBOOK_LOG_FILE" \
        | tail -1
    )" && [[ -n "$url" ]]; then
      echo "$url"
      exit 0
    fi
    sleep 0.5
  done

  echo "JupyterLab is still starting; watch the log for the URL." >&2
  exit 0
fi

IPYTHON_DIR="$(mktemp -d "${TMPDIR:-/tmp}/monte-ipython.XXXXXX")"
cleanup() {
  rm -rf "$IPYTHON_DIR"
}
trap cleanup EXIT

mkdir -p "$IPYTHON_DIR/profile_default/startup"
cat >"$IPYTHON_DIR/profile_default/startup/00-data-science-imports.py" <<'PY'
import numpy as np
import pandas as pd
import matplotlib.pyplot as plt
PY

export IPYTHONDIR="$IPYTHON_DIR"
export MPLCONFIGDIR="${MPLCONFIGDIR:-$ROOT/.matplotlib}"
mkdir -p "$MPLCONFIGDIR"

run_jupyter() {
  uv run \
    --with jupyterlab \
    --with ipykernel \
    --with numpy \
    --with pandas \
    --with matplotlib \
    --with scipy \
    jupyter lab \
    --no-browser \
    --ip="$NOTEBOOK_HOST" \
    --port="$NOTEBOOK_PORT" \
    --notebook-dir="$NOTEBOOK_DIR" \
    "$@"
}

if ((${#JUPYTER_ARGS[@]})); then
  run_jupyter "${JUPYTER_ARGS[@]}"
else
  run_jupyter
fi
