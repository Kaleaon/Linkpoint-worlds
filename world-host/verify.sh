#!/usr/bin/env bash
# Fixed verification entry point for world-host.
# Invocation never changes:  bash world-host/verify.sh
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
exec bash "$SCRIPT_DIR/../scripts/verify-kotlin.sh" \
  world-host \
  app.linkpoint.worlds.host.WorldHostTestKt \
  world-format
