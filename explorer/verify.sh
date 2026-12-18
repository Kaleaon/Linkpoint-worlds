#!/usr/bin/env bash
# Fixed verification entry point for explorer.
# Invocation never changes:  bash explorer/verify.sh
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
exec bash "$SCRIPT_DIR/../scripts/verify-kotlin.sh" \
  explorer \
  app.linkpoint.worlds.explorer.ExplorerTestKt \
  world-format \
  world-host \
  world-directory
