#!/usr/bin/env bash
# Every program in a bundled Beebeeb .app has to run on both kinds of Mac, and to find its libraries on each.
#   scripts/macos/check-universal.sh <App.app>
# Names each program that misses one, and ends with an error then. It looks at every file in a Contents/MacOS folder,
# so a program added later is checked too.
set -euo pipefail
APP="${1:-}"
[[ -d "$APP" ]] || { printf 'usage: check-universal.sh <App.app>\n' >&2; exit 2; }
SEEN=0 MISSING=0
while IFS= read -r -d '' program; do
  SEEN=$((SEEN + 1))
  archs=" $(lipo -archs "$program" 2>/dev/null || true) "
  for arch in arm64 x86_64; do
    [[ "$archs" == *" $arch "* ]] || { printf 'no %s in %s (has:%s)\n' "$arch" "${program#"$APP"/}" "$archs" >&2; MISSING=1; continue; }
    # Nothing is packed beside our programs, so an @rpath library is found only through macOS's own Swift folder.
    lost="$(otool -arch "$arch" -L "$program" | awk '$1 ~ /^@/ {print $1}')"
    if [[ -n "$lost" ]] && ! otool -arch "$arch" -l "$program" | grep -A2 LC_RPATH | grep -q 'path /usr/lib/swift '; then
      printf '%s in %s cannot find %s\n' "$arch" "${program#"$APP"/}" "$lost" >&2; MISSING=1
    fi
  done
done < <(find "$APP" -type f -path '*/Contents/MacOS/*' -print0)
# The app, the Finder helper, the Finder extension, the Office helper and the install service.
((SEEN >= 5)) || { printf 'only %s programs in %s, expected 5\n' "$SEEN" "$APP" >&2; exit 1; }
((MISSING == 0)) || exit 1
printf '%s programs, each for Apple silicon and Intel\n' "$SEEN"
