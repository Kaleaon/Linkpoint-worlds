#!/usr/bin/env bash
# Fixed verification entry point for world-directory.
# Invocation never changes:  bash world-directory/verify.sh
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
exec bash "$SCRIPT_DIR/../scripts/verify-kotlin.sh" \
  world-directory \
  app.linkpoint.worlds.directory.DirectoryTestKt \
  world-format \
  world-host
