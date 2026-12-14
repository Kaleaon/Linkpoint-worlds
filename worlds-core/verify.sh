#!/usr/bin/env bash
# Fixed verification gate for worlds-core (Track B, port 18806 assignment).
# Invocation is byte-identical every run: bash worlds-core/verify.sh
set -euo pipefail
cd "$(dirname "$0")"
export RUSTUP_HOME="$HOME/workspace/tools/rust/rustup"
export CARGO_HOME="$HOME/workspace/tools/rust/cargo"
export PATH="$CARGO_HOME/bin:/opt/hatch/bin:/usr/local/bin:/usr/bin:/bin"
export http_proxy="http://hatch-egress-proxy:3128"
export https_proxy="http://hatch-egress-proxy:3128"
export SSL_CERT_FILE="/run/hatch/egress-tls/ca-bundle.pem"
export NO_PROXY="localhost,127.0.0.1,::1"
# Lean build for the shared cell.
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
df -h "$HOME" | tail -1
# D11 consolidation gate: the whole worlds-core suite, no exclusions.
# (The Stitch sync_integration suite was deleted with the modules it
# tested; see DECISIONS D11 for the root cause.)
cargo fmt -- --check
cargo test --locked
