#!/usr/bin/env bash
# Fixed verification entry point for explorer: compile world-format +
# world-host + world-directory + explorer with kotlinc (zero external
# dependencies) and run the harness, which hosts a synthetic world on the
# fixed Track A port 18805 and joins it from a second explorer home by
# invite link. Invocation never changes:
#   bash explorer/verify.sh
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
  $(find ../world-host/src/commonMain ../world-host/src/jvmMain -name '*.kt' | sort) \
  $(find ../world-directory/src/commonMain ../world-directory/src/jvmMain -name '*.kt' | sort) \
  $(find src/jvmMain src/jvmTest -name '*.kt' | sort) \
  -include-runtime -d "$OUT/explorer-test.jar"
# Two mains in the jar (CLI + harness): name the harness explicitly.
"$JAVA_HOME/bin/java" -cp "$OUT/explorer-test.jar" app.linkpoint.worlds.explorer.ExplorerTestKt
