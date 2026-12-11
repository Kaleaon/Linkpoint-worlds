#!/usr/bin/env bash
# Fixed verification entry point for worlds-core: zero external dependencies,
# builds and runs unit tests, integration tests, latency benchmarks, and
# 1,000-buyer fan-in load tests offline.
set -euo pipefail
cd "$(dirname "$0")"
cargo test --release -- --nocapture
