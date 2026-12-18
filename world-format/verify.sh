#!/usr/bin/env bash
# Fixed verification entry point for world-format.
# Invocation never changes:  bash world-format/verify.sh
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
exec bash "$SCRIPT_DIR/../scripts/verify-kotlin.sh" \
  world-format \
  app.linkpoint.worlds.format.WorldFormatTestKt
