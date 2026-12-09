#!/usr/bin/env bash
# Install mold + sccache (with S3 support), start the sccache daemon against
# the shared Hetzner Object Storage cache, and configure ~/.cargo/config.toml
# so every subsequent cargo invocation in this VM uses mold + sccache
# automatically without needing per-shell env vars.
#
# Usage:
#   ./scripts/setup-sccache.sh
#
# Requires AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY in the environment for
# remote S3 caching. If missing or unauthorized, falls back safely to mold only.
set -euo pipefail

SCCACHE_VERSION="${SCCACHE_VERSION:-v0.21.0}"
SCCACHE_BIN="${HOME}/.local/bin/sccache"
CARGO_CONFIG="${HOME}/.cargo/config.toml"

SCCACHE_BUCKET="${SCCACHE_BUCKET:-monte-artifacts}"
SCCACHE_ENDPOINT="${SCCACHE_ENDPOINT:-https://nbg1.your-objectstorage.com}"
SCCACHE_REGION="${SCCACHE_REGION:-nbg1}"
SCCACHE_S3_KEY_PREFIX="${SCCACHE_S3_KEY_PREFIX:-monte-x86_64-linux}"

if [[ "$(uname -s)" != "Linux" || "$(uname -m)" != "x86_64" ]]; then
    echo "scripts/setup-sccache.sh: only Linux x86_64 is supported" >&2
    exit 1
fi

if ! command -v mold >/dev/null 2>&1; then
    echo "==> Installing mold"
    sudo apt-get update -qq
    sudo apt-get install -y -qq mold
fi

if [[ ! -x "$SCCACHE_BIN" ]]; then
    echo "==> Installing sccache ${SCCACHE_VERSION} to ${SCCACHE_BIN}"
    mkdir -p "${HOME}/.local/bin"
    tmp_dir="$(mktemp -d)"
    curl -fsSL \
        "https://github.com/mozilla/sccache/releases/download/${SCCACHE_VERSION}/sccache-${SCCACHE_VERSION}-x86_64-unknown-linux-musl.tar.gz" \
        | tar -xz --strip-components=1 -C "$tmp_dir" \
            "sccache-${SCCACHE_VERSION}-x86_64-unknown-linux-musl/sccache"
    mv "${tmp_dir}/sccache" "$SCCACHE_BIN"
    chmod +x "$SCCACHE_BIN"
    rm -rf "$tmp_dir"
fi

write_cargo_config() {
    local use_sccache="$1"
    mkdir -p "${HOME}/.cargo"
    if [[ "$use_sccache" == "1" ]]; then
        cat > "$CARGO_CONFIG" <<EOF
# Managed by monte scripts/setup-sccache.sh
[build]
rustc-wrapper = "${SCCACHE_BIN}"
incremental = false

[target.x86_64-unknown-linux-gnu]
rustflags = ["-C", "link-arg=-fuse-ld=mold"]
EOF
    else
        cat > "$CARGO_CONFIG" <<EOF
# Managed by monte scripts/setup-sccache.sh
[target.x86_64-unknown-linux-gnu]
rustflags = ["-C", "link-arg=-fuse-ld=mold"]
EOF
    fi
}

if [[ -z "${AWS_ACCESS_KEY_ID:-}" || -z "${AWS_SECRET_ACCESS_KEY:-}" ]]; then
    echo "scripts/setup-sccache.sh: AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY not set; enabling mold only" >&2
    write_cargo_config 0
    exit 0
fi

"$SCCACHE_BIN" --stop-server >/dev/null 2>&1 || true
if SCCACHE_IDLE_TIMEOUT=0 \
    SCCACHE_BUCKET="$SCCACHE_BUCKET" \
    SCCACHE_ENDPOINT="$SCCACHE_ENDPOINT" \
    SCCACHE_REGION="$SCCACHE_REGION" \
    SCCACHE_S3_KEY_PREFIX="$SCCACHE_S3_KEY_PREFIX" \
    "$SCCACHE_BIN" --start-server; then
    write_cargo_config 1
    echo "==> Configured ${CARGO_CONFIG} with mold + sccache (s3://${SCCACHE_BUCKET}/${SCCACHE_S3_KEY_PREFIX}/)"
    "$SCCACHE_BIN" --show-stats | grep -E "Cache location|Version \(client\)"
else
    echo "scripts/setup-sccache.sh: sccache failed to connect to s3://${SCCACHE_BUCKET}; falling back to mold only" >&2
    write_cargo_config 0
fi
