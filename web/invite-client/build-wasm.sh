#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT_DIR="${ROOT_DIR}/web/invite-client/wasm"

cd "${ROOT_DIR}"
cargo build -p worlds-identity-wasm --target wasm32-unknown-unknown --release
mkdir -p "${OUT_DIR}"
wasm-bindgen \
  --target web \
  --no-typescript \
  --out-dir "${OUT_DIR}" \
  "${ROOT_DIR}/target/wasm32-unknown-unknown/release/worlds_identity_wasm.wasm"

ls -lh "${OUT_DIR}"
