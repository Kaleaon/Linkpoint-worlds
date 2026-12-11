#!/usr/bin/env bash
# Fixed verification entry point for worlds-core: zero external dependencies,
# offline-safe cargo test suite. Invocation: bash worlds-core/verify.sh
set -euo pipefail
cd "$(dirname "$0")"
cargo test --all-targets
cargo test --doc
