#!/usr/bin/env bash
set -euo pipefail

# Build and serve the VitePress docs site locally.
# Uses `vitepress build` + `vitepress preview` rather than `vitepress dev`,
# because `vitepress-plugin-mermaid`'s CommonJS `fastdom` dependency breaks
# Vite dev mode with a blank screen.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DOCS_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
PORT="${1:-5173}"

cd "${DOCS_DIR}"
if [[ ! -d node_modules ]]; then
  npm ci
fi

npm run build
exec npx vitepress preview --port "${PORT}"
