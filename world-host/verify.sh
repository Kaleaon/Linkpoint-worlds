#!/usr/bin/env bash
# Fixed verification entry point for world-host: compile world-format +
# world-host (commonMain + jvmMain + jvmTest) with kotlinc (zero external
# dependencies) and run the harness, which boots the host on the fixed
# Track A port 18805 (HTTP + UDP). Invocation never changes:
#   bash world-host/verify.sh
set -euo pipefail
export JAVA_TOOL_OPTIONS="-Djava.net.preferIPv4Stack=true"
export NO_PROXY="localhost,127.0.0.1,::1"
cd "$(dirname "$0")"
JAVA_HOME="${JAVA_HOME:-$HOME/workspace/tools/jdk21/jdk-21.0.13.1+2}"
KOTLINC="${KOTLINC:-$HOME/workspace/tools/kotlin/v2.4.21/kotlinc/bin/kotlinc}"
export JAVA_HOME
export PATH="$JAVA_HOME/bin:$PATH"
OUT="build/verify"
mkdir -p "$OUT"
# shellcheck disable=SC2046
"$KOTLINC" \
  $(find ../world-format/src/commonMain ../world-format/src/jvmMain -name '*.kt' | sort) \
  $(find src/commonMain src/jvmMain src/jvmTest -name '*.kt' | sort) \
  -include-runtime -d "$OUT/world-host-test.jar"
# Two mains in the jar (CLI + harness): name the harness explicitly.
"$JAVA_HOME/bin/java" -cp "$OUT/world-host-test.jar" app.linkpoint.worlds.host.WorldHostTestKt
