#!/usr/bin/env bash
# Build one program of the Mac app for both kinds of Mac (Apple silicon and Intel) and join the two into one file.
#   scripts/macos/build-universal.sh <crate dir> <executable>     prints the joined file's path as its last line
# The environment is the caller's: the release script sets the version, the channel and the build time, and both halves
# get the same ones. The joined file is <target dir>/universal-apple-darwin/release/<executable>.
set -euo pipefail
CRATE="${1:-}" EXE="${2:-}"
[[ -f "$CRATE/Cargo.toml" && -n "$EXE" ]] || { printf 'usage: build-universal.sh <crate dir> <executable>\n' >&2; exit 2; }
HALVES=()
TARGET_DIR="$(cd "$CRATE" && mkdir -p "${CARGO_TARGET_DIR:-target}" && cd "${CARGO_TARGET_DIR:-target}" && pwd)"
for triple in aarch64-apple-darwin x86_64-apple-darwin; do
  # Left alone, Rust builds for Intel as if for macOS 10.12, and such a program looks for Swift libraries beside itself
  # that macOS keeps in the system: it stops at its start. 14.0 is what the app asks for (Info.plist.in).
  if [[ "$triple" == x86_64-* ]]; then export MACOSX_DEPLOYMENT_TARGET=14.0; else unset MACOSX_DEPLOYMENT_TARGET; fi
  (cd "$CRATE" && cargo build --release --locked --target "$triple") >&2
  HALVES+=("$TARGET_DIR/$triple/release/$EXE")
done
OUT="$TARGET_DIR/universal-apple-darwin/release"
mkdir -p "$OUT"
lipo -create "${HALVES[@]}" -output "$OUT/$EXE"
printf '%s\n' "$OUT/$EXE"
