#!/usr/bin/env bash
set -euo pipefail

BIN_PATH="${1:-$(command -v worlds-lobby || echo "$PWD/target/release/worlds-lobby")}"
DESKTOP_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
mkdir -p "$DESKTOP_DIR"

sed "s|Exec=worlds-lobby --deep-link %u|Exec=\"$BIN_PATH\" --deep-link %u|" \
  "$(dirname "$0")/linkpoint-worlds.desktop" \
  > "$DESKTOP_DIR/linkpoint-worlds.desktop"

if command -v xdg-mime >/dev/null 2>&1; then
  xdg-mime default linkpoint-worlds.desktop x-scheme-handler/linkpoint
fi
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$DESKTOP_DIR" || true
fi

echo "Registered linkpoint:// custom URI handler -> $BIN_PATH"
