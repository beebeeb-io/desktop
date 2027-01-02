#!/usr/bin/env bash
# Builds a TEST-identity bundle ad hoc in a temp dir (a stub Mach-O stands in for beebeeb-drive; the bundle is never
# launched; two more stand in for the Office helper and the install service, bundled as the app's XPC services) and checks Info.plist, the appex and helpers, codesign, preflight --local, and that no secret is in the repo.
set -uo pipefail
[[ "$(uname)" == Darwin ]] || { echo "skip: macOS only"; exit 0; }
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT
PASS=0 FAILN=0
check() { local m="$1"; shift; if "$@" >/dev/null 2>&1; then PASS=$((PASS+1)); echo "ok   $m"; else FAILN=$((FAILN+1)); echo "FAIL $m"; fi; }
eq() { [[ "$1" == "$2" ]]; }

# A program for both kinds of Mac: every program of the app has to be one.
printf 'int main(void) { return 0; }\n' >"$T/stub.c"
xcrun clang -arch arm64 -arch x86_64 -mmacosx-version-min=14.0 -o "$T/beebeeb-drive" "$T/stub.c" || { echo "cannot build the stand-in program"; exit 1; }
cp "$T/beebeeb-drive" "$T/beebeeb-office-render"
cp "$T/beebeeb-drive" "$T/beebeeb-update-install"
unset APPLE_SIGNING_IDENTITY MACOS_APP_PROVISION_PROFILE MACOS_FILE_PROVIDER_PROVISION_PROFILE \
  MACOS_APP_PROVISION_PROFILE_BASE64 MACOS_FILE_PROVIDER_PROVISION_PROFILE_BASE64
export BEEBEEB_RELEASE_VERSION=9.8.7
check "bundle-app.sh --identity test" scripts/macos/bundle-app.sh --identity test --binary "$T/beebeeb-drive" --office-helper "$T/beebeeb-office-render" --install-service "$T/beebeeb-update-install" --out "$T/out" --sign
APP="$T/out/Beebeeb Test.app"; P="$APP/Contents/Info.plist"
check "app dir named from identity" test -d "$APP"
check "every program runs on Apple silicon and Intel" scripts/macos/check-universal.sh "$APP"
check "a program for one kind of Mac is refused" bash -c 'cp -R "$0" "$1/one.app" && lipo "$2" -thin arm64 -output "$1/one.app/Contents/MacOS/beebeeb-drive" && ! scripts/macos/check-universal.sh "$1/one.app"' "$APP" "$T" "$T/beebeeb-drive"
check "--one-arch is refused for the real app" bash -c '! scripts/macos/bundle-app.sh --identity real --one-arch --binary "$0" --office-helper "$0" --install-service "$0" --out "$1/o3"' "$T/beebeeb-drive" "$T"
ex() { plutil -extract "$1" raw "$P" 2>/dev/null; }
check "CFBundleIdentifier" eq "$(ex CFBundleIdentifier)" io.beebeeb.app.test
check "CFBundleName" eq "$(ex CFBundleName)" "Beebeeb Test"
check "version from env" eq "$(ex CFBundleShortVersionString)" 9.8.7
check "LSMinimumSystemVersion" eq "$(ex LSMinimumSystemVersion)" 14.0
check "category" eq "$(ex LSApplicationCategoryType)" public.app-category.productivity
check "URL scheme" eq "$(ex CFBundleURLTypes.0.CFBundleURLSchemes.0)" beebeeb-test
check "icon" test -f "$APP/Contents/Resources/icon.icns"
check "licence notice in Resources (About > Open-source licences)" test -s "$APP/Contents/Resources/THIRD-PARTY-LICENSES.md"
check "no licence notice beside the executable (it would break the seal)" test ! -e "$APP/Contents/MacOS/THIRD-PARTY-LICENSES.md"
check "appex inside" test -x "$APP/Contents/PlugIns/BeebeebFileProvider.appex/Contents/MacOS/BeebeebFileProvider"
check "helper inside" test -x "$APP/Contents/MacOS/BeebeebFileProviderCtl"
# The Office helper ships as the app's XPC service, named by its identifier, and nowhere else.
OFFICE_ID="io.beebeeb.app.test.office-render"
OFFICE="$APP/Contents/XPCServices/$OFFICE_ID.xpc"
OP="$OFFICE/Contents/Info.plist"
ox() { plutil -extract "$1" raw "$OP" 2>/dev/null; }
check "office XPC service bundle inside" test -d "$OFFICE"
check "two XPC services, no other" eq "$(ls "$APP/Contents/XPCServices" | tr '\n' ' ')" "$OFFICE_ID.xpc io.beebeeb.app.test.update-install.xpc "
check "office XPC service executable" test -x "$OFFICE/Contents/MacOS/beebeeb-office-render"
check "no office helper beside the app executable" test ! -e "$APP/Contents/MacOS/beebeeb-office-render"
check "office XPC Info.plist is valid" plutil -lint "$OP"
check "office XPC CFBundleIdentifier is its folder name" eq "$(ox CFBundleIdentifier)" "$OFFICE_ID"
check "office XPC CFBundlePackageType" eq "$(ox CFBundlePackageType)" 'XPC!'
check "office XPC CFBundleExecutable" eq "$(ox CFBundleExecutable)" beebeeb-office-render
check "office XPC ServiceType" eq "$(ox XPCService.ServiceType)" Application
check "office XPC version from env" eq "$(ox CFBundleShortVersionString)" 9.8.7
check "office XPC service signed" codesign --verify --strict "$OFFICE"
check "office XPC signature is the bundle's (sealed Info.plist)" bash -c 'codesign -dv "$0" 2>&1 | grep -q "Identifier=$1"' "$OFFICE" "$OFFICE_ID"
# Exactly the one key, true: the App Sandbox the system starts the service in. No inherit, nothing more.
keys() { plutil -convert json -o - "$1" 2>/dev/null | tr -d ' \n{}' | tr ',' '\n' | sort | tr '\n' ' '; } # every key with its value, sorted
ONE='"com.apple.security.app-sandbox":true '
codesign -d --entitlements - --xml "$OFFICE" 2>/dev/null > "$T/office-ent.plist"
check "office XPC service entitlements: exactly one key" eq "$(keys "$T/office-ent.plist")" "$ONE"
check "office entitlements file: the same one key" eq "$(keys packaging/macos/office-render.entitlements)" "$ONE"
check "sign-app.sh signs the office service hardened and timestamped with the app" bash -c 'grep -q -- "--options runtime --timestamp" scripts/macos/sign-app.sh && grep -q "OFFICE_ENT\" \"\$OFFICE\"" scripts/macos/sign-app.sh'
check "sign-app.sh refuses a bundle without the office service" bash -c 'cp -R "$0" "$1/nohelper.app" && rm -rf "$1/nohelper.app/Contents/XPCServices" && ! scripts/macos/sign-app.sh "$1/nohelper.app"' "$APP" "$T"
check "sign-app.sh refuses a helper beside the app executable" bash -c 'cp -R "$0" "$1/beside.app" && cp /usr/bin/true "$1/beside.app/Contents/MacOS/beebeeb-office-render" && ! scripts/macos/sign-app.sh "$1/beside.app"' "$APP" "$T"
# The install service: the app's own by name, signed with the app, and without any entitlement (no sandbox).
INSTALL_ID="io.beebeeb.app.test.update-install"
INSTALL="$APP/Contents/XPCServices/$INSTALL_ID.xpc"
IP="$INSTALL/Contents/Info.plist"
ix() { plutil -extract "$1" raw "$IP" 2>/dev/null; }
check "install service executable" test -x "$INSTALL/Contents/MacOS/beebeeb-update-install"
check "install service nowhere else" test ! -e "$APP/Contents/MacOS/beebeeb-update-install"
check "install service Info.plist is valid" plutil -lint "$IP"
check "install service CFBundleIdentifier is its folder name" eq "$(ix CFBundleIdentifier)" "$INSTALL_ID"
check "install service CFBundlePackageType" eq "$(ix CFBundlePackageType)" 'XPC!'
check "install service CFBundleExecutable" eq "$(ix CFBundleExecutable)" beebeeb-update-install
check "install service ServiceType" eq "$(ix XPCService.ServiceType)" Application
check "install service version from env" eq "$(ix CFBundleShortVersionString)" 9.8.7
check "install service signed" codesign --verify --strict "$INSTALL"
check "install service signature is the bundle's (sealed Info.plist)" bash -c 'codesign -dv "$0" 2>&1 | grep -q "Identifier=$1"' "$INSTALL" "$INSTALL_ID"
check "install service has no entitlements" bash -c 'e="$(codesign -d --entitlements - --xml "$0" 2>/dev/null)" && [[ -z "$e" ]]' "$INSTALL"
check "sign-app.sh signs the install service with the app's options and no entitlements" grep -qxF 'codesign --force --sign "$IDENTITY" ${OPTS[@]+"${OPTS[@]}"} "$INSTALL"' scripts/macos/sign-app.sh
check "sign-app.sh refuses a bundle without the install service" bash -c 'cp -R "$0" "$1/noinstall.app" && rm -rf "$1/noinstall.app/Contents/XPCServices/$2.xpc" && ! scripts/macos/sign-app.sh "$1/noinstall.app"' "$APP" "$T" "$INSTALL_ID"
check "preflight.sh refuses an install service with an entitlement" bash -c 'cp -R "$0" "$1/ent.app" && codesign --force --sign - --entitlements packaging/macos/office-render.entitlements "$1/ent.app/Contents/XPCServices/$2.xpc" && codesign --force --sign - --entitlements packaging/macos/entitlements.plist "$1/ent.app" && scripts/macos/preflight.sh --local "$1/ent.app" 2>&1 | tee "$1/ent.log"; [[ "$(grep -c ^FAIL "$1/ent.log")" == 1 ]] && grep -q "^FAIL install service entitlements" "$1/ent.log"' "$APP" "$T" "$INSTALL_ID"
check "appex bundle id (test)" eq "$(plutil -extract CFBundleIdentifier raw "$APP/Contents/PlugIns/BeebeebFileProvider.appex/Contents/Info.plist")" io.beebeeb.app.test.FileProvider
check "placeholder profile is empty" test ! -s "$APP/Contents/embedded.provisionprofile"
check "codesign --verify --deep --strict" codesign --verify --deep --strict "$APP"
check "preflight.sh --local" scripts/macos/preflight.sh --local "$APP"
check "preflight.sh (full) rejects the placeholder" bash -c '! scripts/macos/preflight.sh "$0"' "$APP"
check "preflight.sh accepts the team app-group wildcard" grep -qF '"R8352WDJJR.*"' scripts/macos/preflight.sh
check "unversioned env: bad version refused" bash -c '! BEEBEEB_RELEASE_VERSION=x scripts/macos/bundle-app.sh --identity real --binary "$0" --office-helper "$0" --install-service "$0" --out "$1/o2"' "$T/beebeeb-drive" "$T"
check "no real profile or key tracked" bash -c '! git ls-files | grep -Eq "\.(provisionprofile|mobileprovision|p12|p8|cer)$"'
check "no profile base64 in scripts" bash -c '! git grep -nE "(PROVISION_PROFILE_BASE64|SIGNING_IDENTITY)=[\"'"'"']?[A-Za-z0-9+/]{20,}" -- scripts packaging'
echo "macos bundle: $PASS pass / $FAILN fail"
[[ $FAILN == 0 ]]
