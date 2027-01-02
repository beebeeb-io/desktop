#!/usr/bin/env bash
# Assemble the native macOS app: <out>/<Product>.app from a built beebeeb-drive binary.
# Spec: native/beebeeb-drive-rune/docs/macos/packaging-signing-update.md §1, §2, §6.
#   scripts/macos/bundle-app.sh --identity real|test --binary <path> --out <dir> [--office-helper <path>] [--install-service <path>] [--one-arch] [--sign]
# Every program in it runs on Apple silicon and on Intel (build-universal.sh), and the bundling stops when one does not.
# --one-arch is for a quick test build on your own Mac: only this Mac's kind, and never with the real identity.
# The Office helper is built here, from its own workspace, unless --office-helper names one already built (the bundle
# test hands a stub). It ships as the app's XPC service, Contents/XPCServices/<bundle id>.office-render.xpc, never
# beside the app's executable: the system starts a service in a sandbox of its own (crates/beebeeb-office-sandbox).
# The install service (native/beebeeb-update-install) is built and bundled the same way, as
# Contents/XPCServices/<bundle id>.update-install.xpc: it replaces the app with an update, so it has no sandbox.
# Nothing here launches the app. Signing is scripts/macos/sign-app.sh (run with --sign, or by hand).
# Provisioning: MACOS_APP_PROVISION_PROFILE / MACOS_FILE_PROVIDER_PROVISION_PROFILE (a path) or the
# *_BASE64 twin; with neither, an empty placeholder is embedded and preflight.sh rejects it.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT_DIR"

IDENTITY="" BINARY="" OUT="" OFFICE_HELPER="" INSTALL_SERVICE="" SIGN=0 ONE_ARCH=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --identity) IDENTITY="${2:-}"; shift 2 ;;
    --binary) BINARY="${2:-}"; shift 2 ;;
    --out) OUT="${2:-}"; shift 2 ;;
    --office-helper) OFFICE_HELPER="${2:-}"; shift 2 ;;
    --install-service) INSTALL_SERVICE="${2:-}"; shift 2 ;;
    --sign) SIGN=1; shift ;;
    --one-arch) ONE_ARCH=1; shift ;;
    *) printf 'unknown argument: %s\n' "$1" >&2; exit 2 ;;
  esac
done

# Names mirror AppIdentity in native/beebeeb-drive-rune/src/shell/identity.rs.
case "$IDENTITY" in
  real) BUNDLE_ID="io.beebeeb.app"; PRODUCT="Beebeeb"; SCHEME="beebeeb" ;;
  test) BUNDLE_ID="io.beebeeb.app.test"; PRODUCT="Beebeeb Test"; SCHEME="beebeeb-test" ;;
  *) printf 'usage: bundle-app.sh --identity real|test --binary <path> --out <dir> [--office-helper <path>] [--install-service <path>] [--one-arch] [--sign]\n' >&2; exit 2 ;;
esac
[[ -f "$BINARY" ]] || { printf 'binary not found: %s\n' "${BINARY:-<unset>}" >&2; exit 1; }
[[ -n "$OUT" ]] || { printf '--out is required\n' >&2; exit 2; }
[[ "$ONE_ARCH" == 0 || "$IDENTITY" == test ]] || { printf -- '--one-arch is for the test app only: the real app runs on both kinds of Mac\n' >&2; exit 2; }

# <crate dir> <executable>: builds it and prints the path.
build_program() {
  if [[ "$ONE_ARCH" == 1 ]]; then
    (cd "$1" && cargo build --release --locked) >&2
    printf '%s\n' "$(cd "$1" && cd "${CARGO_TARGET_DIR:-target}" && pwd)/release/$2"
  else
    scripts/macos/build-universal.sh "$1" "$2" | tail -1
  fi
}

if [[ -n "${BEEBEEB_RELEASE_VERSION:-}" ]]; then
  VERSION="$BEEBEEB_RELEASE_VERSION"
else
  VERSION="$(sed -n '/^\[package\]/,/^\[/{s/^version *= *"\([^"]*\)".*/\1/p;}' native/beebeeb-drive-rune/Cargo.toml | head -1)"
fi
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$ ]] || { printf 'bad version: %s\n' "$VERSION" >&2; exit 1; }

EXE="beebeeb-drive"
APP="$OUT/$PRODUCT.app"
CONTENTS="$APP/Contents"
rm -rf "$APP"
mkdir -p "$CONTENTS/MacOS" "$CONTENTS/Resources" "$CONTENTS/PlugIns"

cp "$BINARY" "$CONTENTS/MacOS/$EXE"
chmod 755 "$CONTENTS/MacOS/$EXE"

# The Office helper, as the app's XPC service: where the host looks for it (office_host.rs helper_exe). The bundle's
# folder name is its identifier, which is the name the app connects to.
OFFICE_EXE="beebeeb-office-render"
OFFICE_ID="$BUNDLE_ID.office-render"
if [[ -z "$OFFICE_HELPER" ]]; then
  OFFICE_HELPER="$(build_program native/beebeeb-office-render "$OFFICE_EXE")"
fi
[[ -f "$OFFICE_HELPER" ]] || { printf 'office helper not found: %s\n' "$OFFICE_HELPER" >&2; exit 1; }
OFFICE_XPC="$CONTENTS/XPCServices/$OFFICE_ID.xpc"
mkdir -p "$OFFICE_XPC/Contents/MacOS"
cp "$OFFICE_HELPER" "$OFFICE_XPC/Contents/MacOS/$OFFICE_EXE"
chmod 755 "$OFFICE_XPC/Contents/MacOS/$OFFICE_EXE"
sed -e "s|@EXECUTABLE@|$OFFICE_EXE|g" -e "s|@BUNDLE_ID@|$OFFICE_ID|g" -e "s|@VERSION@|$VERSION|g" \
    packaging/macos/office-render-Info.plist > "$OFFICE_XPC/Contents/Info.plist"
plutil -lint "$OFFICE_XPC/Contents/Info.plist" >/dev/null

# The install service, as the app's second XPC service.
INSTALL_EXE="beebeeb-update-install"
INSTALL_ID="$BUNDLE_ID.update-install"
if [[ -z "$INSTALL_SERVICE" ]]; then
  INSTALL_SERVICE="$(build_program native/beebeeb-update-install "$INSTALL_EXE")"
fi
[[ -f "$INSTALL_SERVICE" ]] || { printf 'install service not found: %s\n' "$INSTALL_SERVICE" >&2; exit 1; }
INSTALL_XPC="$CONTENTS/XPCServices/$INSTALL_ID.xpc"
mkdir -p "$INSTALL_XPC/Contents/MacOS"
cp "$INSTALL_SERVICE" "$INSTALL_XPC/Contents/MacOS/$INSTALL_EXE"
chmod 755 "$INSTALL_XPC/Contents/MacOS/$INSTALL_EXE"
sed -e "s|@EXECUTABLE@|$INSTALL_EXE|g" -e "s|@BUNDLE_ID@|$INSTALL_ID|g" -e "s|@VERSION@|$VERSION|g" \
    packaging/macos/update-install-Info.plist > "$INSTALL_XPC/Contents/Info.plist"
plutil -lint "$INSTALL_XPC/Contents/Info.plist" >/dev/null

cp packaging/macos/icon.icns "$CONTENTS/Resources/icon.icns"
cp packaging/macos/tray-template.png packaging/macos/tray-template@2x.png "$CONTENTS/Resources/"
# The AGPL / third-party licence notice: Settings > About > Open-source licences opens it from here
# (frames/settings/about.rs `licences_beside`). Generated by packaging/licences/generate.sh, checked in.
[[ -s packaging/licences/THIRD-PARTY-LICENSES.md ]] || { printf 'licence notice missing: packaging/licences/THIRD-PARTY-LICENSES.md\n' >&2; exit 1; }
cp packaging/licences/THIRD-PARTY-LICENSES.md "$CONTENTS/Resources/THIRD-PARTY-LICENSES.md"

sed -e "s|@EXECUTABLE@|$EXE|g" -e "s|@BUNDLE_ID@|$BUNDLE_ID|g" -e "s|@PRODUCT_NAME@|$PRODUCT|g" \
    -e "s|@VERSION@|$VERSION|g" -e "s|@URL_SCHEME@|$SCHEME|g" \
    packaging/macos/Info.plist.in > "$CONTENTS/Info.plist"
plutil -lint "$CONTENTS/Info.plist" >/dev/null

# File Provider extension + Ctl helper (the script signs them; sign-app.sh signs them again inside out).
FP_DIR="$(mktemp -d)"
trap 'rm -rf "$FP_DIR"' EXIT
scripts/build-fileprovider-extension.sh --out "$FP_DIR/BeebeebFileProvider.appex" --helper-out "$FP_DIR/BeebeebFileProviderCtl"
cp -R "$FP_DIR/BeebeebFileProvider.appex" "$CONTENTS/PlugIns/BeebeebFileProvider.appex"
cp "$FP_DIR/BeebeebFileProviderCtl" "$CONTENTS/MacOS/BeebeebFileProviderCtl"
# The extension has the app's version: that is how macOS sees after an update that the extension is another one too.
for key in CFBundleShortVersionString CFBundleVersion; do
  plutil -replace "$key" -string "$VERSION" "$CONTENTS/PlugIns/BeebeebFileProvider.appex/Contents/Info.plist"
done
if [[ "$IDENTITY" == test ]]; then
  # The test app's extension must not collide with the real one.
  plutil -replace CFBundleIdentifier -string "$BUNDLE_ID.FileProvider" "$CONTENTS/PlugIns/BeebeebFileProvider.appex/Contents/Info.plist"
fi

# Provisioning profiles: path, else base64, else an empty placeholder.
embed_profile() { # <path-var> <b64-var> <dest>
  local p="${!1:-}" b="${!2:-}"
  if [[ -n "$p" ]]; then
    [[ -f "$p" ]] || { printf 'provisioning profile not found (%s)\n' "$1" >&2; exit 1; }
    cp "$p" "$3"
  elif [[ -n "$b" ]]; then
    printf '%s' "$b" | base64 -D > "$3"
  else
    : > "$3"
  fi
}
embed_profile MACOS_APP_PROVISION_PROFILE MACOS_APP_PROVISION_PROFILE_BASE64 "$CONTENTS/embedded.provisionprofile"
embed_profile MACOS_FILE_PROVIDER_PROVISION_PROFILE MACOS_FILE_PROVIDER_PROVISION_PROFILE_BASE64 \
  "$CONTENTS/PlugIns/BeebeebFileProvider.appex/Contents/embedded.provisionprofile"

if [[ "$ONE_ARCH" == 0 ]]; then scripts/macos/check-universal.sh "$APP"; fi
if [[ "$SIGN" == 1 ]]; then scripts/macos/sign-app.sh "$APP"; fi
printf 'Bundled %s (%s, %s)\n' "$APP" "$BUNDLE_ID" "$VERSION"
