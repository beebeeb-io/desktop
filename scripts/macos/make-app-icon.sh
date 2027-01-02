#!/usr/bin/env bash
# Rebuild the Mac app icon, packaging/macos/icon.icns, from the brand mark in core (brand/logo-mark.svg).
# The mark sits on the macOS icon grid: an 824 px tile centred on a 1024 px transparent canvas. No shadow.
# Every size is drawn from the vector. Windows and Linux icons are not made here.
#
# Usage: scripts/macos/make-app-icon.sh <path to core>/brand/logo-mark.svg
# Needs: rsvg-convert (brew install librsvg), iconutil (macOS).
set -euo pipefail

[[ $# == 1 && -f "$1" ]] || { echo "usage: $0 <path to core>/brand/logo-mark.svg" >&2; exit 2; }
command -v rsvg-convert >/dev/null || { echo "rsvg-convert not found (brew install librsvg)" >&2; exit 1; }
OUT="$(cd "$(dirname "$0")/../.." && pwd)/packaging/macos/icon.icns"
grep -q '<svg [^>]*viewBox="0 0 512 512"' "$1" || { echo "the mark is no longer a 512 square: check the grid here" >&2; exit 1; }

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
mkdir "$WORK/icon.iconset"
# The mark becomes a nested 824 px drawing inside the 1024 px canvas.
{
  echo '<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">'
  sed 's/<svg [^>]*>/<svg x="100" y="100" width="824" height="824" viewBox="0 0 512 512" fill="none">/' "$1"
  echo '</svg>'
} > "$WORK/mac.svg"

for points in 16 32 128 256 512; do
  rsvg-convert -w "$points" -h "$points" "$WORK/mac.svg" -o "$WORK/icon.iconset/icon_${points}x${points}.png"
  rsvg-convert -w "$((points * 2))" -h "$((points * 2))" "$WORK/mac.svg" -o "$WORK/icon.iconset/icon_${points}x${points}@2x.png"
done
iconutil -c icns "$WORK/icon.iconset" -o "$OUT"
echo "wrote $OUT"
