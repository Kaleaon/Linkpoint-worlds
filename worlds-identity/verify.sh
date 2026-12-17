#!/usr/bin/env bash
# Fixed verification entry point for worlds-identity: compile and run all
# unit tests (including RFC cryptographic test vectors) and acceptance tests
# with zero external dependencies and no network access.
# Invocation: bash worlds-identity/verify.sh
set -euo pipefail
cd "$(dirname "$0")"
RUSTFLAGS="-D warnings" cargo test --offline --all-targets
