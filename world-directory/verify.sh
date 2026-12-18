#!/usr/bin/env bash
# Fixed verification entry point for world-directory: compile world-format +
# world-host + world-directory (commonMain + jvmMain + jvmTest) with kotlinc
# (zero external dependencies) and run the harness, which boots a real
# world-host on the fixed Track A port 18805 for the HTTP announce/join
# checks. Invocation never changes:
#   bash world-directory/verify.sh
set -euo pipefail
export JAVA_TOOL_OPTIONS="-Djava.net.preferIPv4Stack=true"
export NO_PROXY="localhost,127.0.0.1,::1"
cd "$(dirname "$0")"
if [ -n "${JAVA_HOME:-}" ]; then
  JAVA_BIN="$JAVA_HOME/bin/java"
  if [ ! -x "$JAVA_BIN" ]; then
    echo "Error: JAVA_HOME is set to '$JAVA_HOME', but '$JAVA_BIN' is not executable." >&2
    exit 1
  fi
  export JAVA_HOME
  export PATH="$JAVA_HOME/bin:$PATH"
else
  JAVA_BIN="$(command -v java 2>/dev/null || true)"
  if [ -z "$JAVA_BIN" ]; then
    echo "Error: java not found on PATH. Install JDK 21+ or set JAVA_HOME." >&2
    exit 1
  fi
fi

if [ -n "${KOTLINC:-}" ]; then
  KOTLINC_BIN="$(command -v "$KOTLINC" 2>/dev/null || true)"
  if [ -z "$KOTLINC_BIN" ] || [ ! -x "$KOTLINC_BIN" ]; then
    echo "Error: KOTLINC is set to '$KOTLINC', but it is not an executable command." >&2
    exit 1
  fi
else
  KOTLINC_BIN="$(command -v kotlinc 2>/dev/null || true)"
  if [ -z "$KOTLINC_BIN" ]; then
    echo "Error: kotlinc not found on PATH. Install Kotlin or set KOTLINC=/path/to/kotlinc." >&2
    exit 1
  fi
fi

OUT="build/verify"
mkdir -p "$OUT"
mapfile -t SOURCES < <(
  find \
    ../world-format/src/commonMain ../world-format/src/jvmMain \
    ../world-host/src/commonMain ../world-host/src/jvmMain \
    src/commonMain src/jvmMain src/jvmTest \
    -name '*.kt' | sort
)
if [ "${#SOURCES[@]}" -eq 0 ]; then
  echo "Error: no Kotlin source files found." >&2
  exit 1
fi
"$KOTLINC_BIN" "${SOURCES[@]}" \
  -include-runtime -d "$OUT/world-directory-test.jar"
"$JAVA_BIN" -cp "$OUT/world-directory-test.jar" app.linkpoint.worlds.directory.DirectoryTestKt
