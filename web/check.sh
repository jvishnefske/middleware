#!/usr/bin/env bash
# Middleware web check: the vitest suite (protocol bindings, upload flow,
# Editor and Blocks compile/simulate tests) and the production build
# (`tsc --noEmit` + `vite build`).
#
# src/pkg (protocol-wasm built by wasm-pack) is gitignored: it is built when
# missing, and rebuilt when REBUILD_WASM=1 (do that after changing the Rust
# protocol, simulator, wasm-host, mwctl or wire-core).
#
# Node: uses `node`/`npm` from PATH; NODE_BIN, if set, is prepended.
#
# COVERAGE=1 runs the suite with line coverage (coverage/lcov.info, read by
# SonarCloud in CI).
set -euo pipefail
cd "$(dirname "$0")"
if [[ -n "${NODE_BIN:-}" ]]; then
  export PATH="$NODE_BIN:$PATH"
fi
if [[ ! -d node_modules ]]; then
  npm ci --ignore-scripts
fi
if [[ "${REBUILD_WASM:-0}" == "1" || ! -f src/pkg/protocol_wasm.js ]]; then
  npm run build:wasm
fi
# mwctl itself, built for WASI (the Wire tab runs it; `rustup target add
# wasm32-wasip1`). Rebuilt under the same rule as protocol-wasm.
if [[ "${REBUILD_WASM:-0}" == "1" || ! -f src/pkg/mwctl.wasm ]]; then
  npm run build:mwctl
fi
if [[ "${COVERAGE:-0}" == "1" ]]; then
  npm run test:coverage
else
  npm test
fi
npm run build
