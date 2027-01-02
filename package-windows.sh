#!/usr/bin/env bash
# Puts the Windows program and the WinUI runtime it needs into one folder.
# Usage: package-windows.sh FOLDER   (after `cargo build --release` in desktop/)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
SRC="$ROOT/desktop/target/release"
OUT="$1"

rm -rf "$OUT"
mkdir -p "$OUT"
cp "$SRC/clipsync-desktop.exe" "$SRC"/*.dll "$SRC"/*.pri "$OUT/"
# Of the runtime's translations keep English, which is the fallback, and Russian.
find "$SRC" -mindepth 1 -maxdepth 1 -type d \( -iname 'en-us' -o -iname 'ru-ru' -o -iname 'microsoft.ui.xaml' \) \
  -exec cp -R {} "$OUT/" \;
test -f "$OUT/Microsoft.ui.xaml.dll"
du -sh "$OUT"
