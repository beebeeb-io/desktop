#!/usr/bin/env bash
# generate.sh: writes packaging/licences/THIRD-PARTY-LICENSES.md, the notice the installer ships beside the exes.
#
#   packaging/licences/generate.sh            regenerate the committed file
#   packaging/licences/generate.sh --check    regenerate to a temp file and fail when the committed one differs
#
# What goes in (all four binaries: the app, beebeeb-office-render, beebeeb-media-helper, beebeeb-update-install): `cargo about` lists every
# crate of each Cargo.lock graph with its licence text; render.py merges the four lists (one text once, with every
# crate under it) and adds our own AGPL-3.0 text and source locations, the fonts, the bundled data (THIRD-PARTY-NOTICES.md),
# the Ubuntu Font Licence and the MPL-2.0 notice. Needs network (crate sources) and python3. VERSION defaults to BEEBEEB_RELEASE_VERSION, else the nearest desktop-v* tag (override: VERSION=x.y.z).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
# Version: VERSION if set and non-empty, else BEEBEEB_RELEASE_VERSION, else the nearest desktop-v* tag. Never a fixed number.
if [ -z "${VERSION:-}" ]; then
  VERSION="${BEEBEEB_RELEASE_VERSION:-}"
fi
if [ -z "$VERSION" ]; then
  VERSION="$(git -C "$ROOT" describe --tags --abbrev=0 --match 'desktop-v*' 2>/dev/null || true)"
  VERSION="${VERSION#desktop-v}"
fi
VERSION="${VERSION#v}"
if [ -z "$VERSION" ]; then
  echo "[licences] no version: set VERSION (or BEEBEEB_RELEASE_VERSION), or build from a checkout with a desktop-v* tag" >&2
  exit 2
fi
MODE=write; [ "${1:-}" = "--check" ] && MODE=check
OUT="$HERE/THIRD-PARTY-LICENSES.md"

if ! cargo about --version >/dev/null 2>&1; then
  echo "[licences] installing cargo-about"
  cargo install --locked cargo-about --features cli
fi
TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
n=0
for m in native/beebeeb-drive-rune native/beebeeb-office-render native/beebeeb-media-helper native/beebeeb-update-install; do
  n=$((n+1))
  echo "[licences] cargo about: $m"
  ( cd "$ROOT/$m" && cargo about generate --locked --fail -c "$HERE/about.toml" --format json -o "$TMP/$n.json" )
done
python3 -I "$HERE/render.py" --root "$ROOT" --version "$VERSION" --out "$TMP/out.txt" "$TMP/1.json" "$TMP/2.json" "$TMP/3.json" "$TMP/4.json"
if [ "$MODE" = check ]; then
  diff -u "$OUT" "$TMP/out.txt" >/dev/null || { echo "[licences] STALE: $OUT differs from a fresh generate; run packaging/licences/generate.sh" >&2; exit 1; }
  echo "[licences] up to date"
else
  cp "$TMP/out.txt" "$OUT"; echo "[licences] wrote $OUT ($(wc -c <"$OUT") bytes)"
fi
