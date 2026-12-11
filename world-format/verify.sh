#!/usr/bin/env bash
# Fixed verification entry point for world-format: compile commonMain +
# jvmMain + jvmTest with kotlinc (zero external dependencies) and run the
# test harness. Invocation never changes:  bash world-format/verify.sh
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
"$KOTLINC" $(find src/commonMain src/jvmMain src/jvmTest -name '*.kt' | sort) \
  -include-runtime -d "$OUT/world-format-test.jar"
"$JAVA_HOME/bin/java" -jar "$OUT/world-format-test.jar"
