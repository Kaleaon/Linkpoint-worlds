#!/usr/bin/env bash
# Fixed verification entry point for worlds-core.
# Invocation: bash worlds-core/verify.sh
set -euo pipefail
cd "$(dirname "$0")"
cargo test --all-targets
cargo test --doc
