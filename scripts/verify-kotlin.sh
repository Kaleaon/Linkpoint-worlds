#!/usr/bin/env bash
# Shared zero-dependency Kotlin verification helper.
# Usage: scripts/verify-kotlin.sh <module> <main-class> [upstream-module ...]
set -euo pipefail

if [ "$#" -lt 2 ]; then
  echo "Usage: $0 <module> <main-class> [upstream-module ...]" >&2
  exit 1
fi

MODULE="$1"
MAIN_CLASS="$2"
shift 2
UPSTREAM_MODULES=("$@")

export JAVA_TOOL_OPTIONS="-Djava.net.preferIPv4Stack=true"
export NO_PROXY="localhost,127.0.0.1,::1"

DEFAULT_JAVA_HOME="$HOME/workspace/tools/jdk21/jdk-21.0.13.1+2"
DEFAULT_KOTLINC="$HOME/workspace/tools/kotlin/v2.4.21/kotlinc/bin/kotlinc"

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
  if [ -z "$JAVA_BIN" ] && [ -x "$DEFAULT_JAVA_HOME/bin/java" ]; then
    JAVA_HOME="$DEFAULT_JAVA_HOME"
    JAVA_BIN="$JAVA_HOME/bin/java"
    export JAVA_HOME
    export PATH="$JAVA_HOME/bin:$PATH"
  fi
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
  if [ -z "$KOTLINC_BIN" ] && [ -x "$DEFAULT_KOTLINC" ]; then
    KOTLINC_BIN="$DEFAULT_KOTLINC"
  fi
  if [ -z "$KOTLINC_BIN" ]; then
    echo "Error: kotlinc not found on PATH. Install Kotlin or set KOTLINC=/path/to/kotlinc." >&2
    exit 1
  fi
fi

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MODULE_DIR="$REPO_ROOT/$MODULE"
if [ ! -d "$MODULE_DIR" ]; then
  echo "Error: module directory '$MODULE_DIR' does not exist." >&2
  exit 1
fi

cd "$MODULE_DIR"

SRC_DIRS=()
for dep in "${UPSTREAM_MODULES[@]}"; do
  for subdir in src/commonMain src/jvmMain; do
    if [ -d "$REPO_ROOT/$dep/$subdir" ]; then
      SRC_DIRS+=("$REPO_ROOT/$dep/$subdir")
    fi
  done
done

for subdir in src/commonMain src/jvmMain src/jvmTest; do
  if [ -d "$subdir" ]; then
    SRC_DIRS+=("$subdir")
  fi
done

if [ "${#SRC_DIRS[@]}" -eq 0 ]; then
  echo "Error: no Kotlin source directories found for module '$MODULE'." >&2
  exit 1
fi

mapfile -t SOURCES < <(find "${SRC_DIRS[@]}" -name '*.kt' | LC_ALL=C sort)
if [ "${#SOURCES[@]}" -eq 0 ]; then
  echo "Error: no Kotlin source files found for module '$MODULE'." >&2
  exit 1
fi

OUT="build/verify"
mkdir -p "$OUT"
JAR_PATH="$OUT/${MODULE}-test.jar"

"$KOTLINC_BIN" "${SOURCES[@]}" -include-runtime -d "$JAR_PATH"
"$JAVA_BIN" -cp "$JAR_PATH" "$MAIN_CLASS"
