#!/usr/bin/env bash
# Fixed verification entry point for marketplace-hub: runs all cryptographic,
# service, guardrail, and HTTP API tests using Node's built-in test runner
# (zero external dependencies, no network required).
# Invocation:  bash marketplace-hub/verify.sh
set -euo pipefail
cd "$(dirname "$0")"
node --test test/*.test.mjs
