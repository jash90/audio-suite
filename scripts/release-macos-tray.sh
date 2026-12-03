#!/usr/bin/env bash
# Builds the macOS tray app as a signed, notarized, stapled "Audio Suite.app"
# inside a DMG (or a zip with --zip). The app carries, from
# apple/mac-audio-bridge (built with xcodegen + xcodebuild, Release):
#   Contents/Resources/MacAudioBridge.driver   the HAL driver; the app installs
#       or updates it with the administrator prompt (apps/desktop-core driver.rs)
#   Contents/Frameworks/MediaRemoteAdapter.framework and
#   Contents/Resources/mediaremote-adapter.pl  Now Playing (now_playing_macos.rs)
#
# Usage: scripts/release-macos-tray.sh [--zip]
#
# Environment (nothing here is committed, so no names or IDs live in the repo):
#   SIGN_IDENTITY   codesign identity: the SHA-1 (names can be ambiguous) or name of a "Developer ID
#                   Application" certificate. Default: the first one in the
#                   login keychain. The Team ID is read from it, never stored.
#   NOTARY_PROFILE  notarytool keychain profile (xcrun notarytool
#                   store-credentials). Unset or unusable: notarization is
#                   skipped with a message, and the result is signed only.
#   OUT_DIR         where the artifact goes (default: target/release-tray).
#   CARGO_TARGET_DIR  as usual; default <repo>/target.
#
# The binary is built with --remap-path-prefix for the repo, CARGO_HOME and
# rustup, and the binary is stripped, so no home path ends up in it.
# Signing: hardened runtime, secure timestamp, apps/desktop/Entitlements.plist.
# Never uses sudo.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT="$PWD"

FORMAT=dmg
case "${1:-}" in
    --zip) FORMAT=zip ;;
    "") ;;
    *) echo "usage: $0 [--zip]" >&2; exit 2 ;;
esac

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
OUT_DIR="${OUT_DIR:-$ROOT/target/release-tray}"
# A fresh checkout has no target dir yet, and the build log goes there.
mkdir -p "$CARGO_TARGET_DIR"
ENTITLEMENTS="$ROOT/apps/desktop/Entitlements.plist"
APP_NAME="Audio Suite"
log() { printf '\n==> %s\n' "$*"; }

if [ -z "${SIGN_IDENTITY:-}" ]; then
    SIGN_IDENTITY=$(security find-identity -v -p codesigning \
        | awk '/"Developer ID Application:/ { print $2; exit }')
fi
[ -n "$SIGN_IDENTITY" ] || { echo "No Developer ID Application identity; set SIGN_IDENTITY." >&2; exit 1; }

# The Tauri CLI: an installed one, else a copy under the target dir.
if cargo tauri --version >/dev/null 2>&1; then
    TAURI=(cargo tauri)
else
    log "Installing the Tauri CLI under $CARGO_TARGET_DIR/tauri-cli ..."
    cargo install tauri-cli --locked --version '^2' --root "$CARGO_TARGET_DIR/tauri-cli"
    TAURI=("$CARGO_TARGET_DIR/tauri-cli/bin/cargo-tauri" tauri)
fi

log "Building the app (release, paths remapped)..."
US=$'\x1f'
CARGO_HOME_DIR="${CARGO_HOME:-$HOME/.cargo}"
RUSTUP_DIR="${RUSTUP_HOME:-$HOME/.rustup}"
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$ROOT=/src${US}--remap-path-prefix=$CARGO_HOME_DIR=/cargo${US}--remap-path-prefix=$RUSTUP_DIR=/rustup"
# Tauri must not sign on its own: the signature below is the only one.
unset APPLE_SIGNING_IDENTITY APPLE_CERTIFICATE
# `cargo tauri build` itself is not used for the compile: it makes cargo strip
# every artifact, which corrupts the proc-macro dylibs on current macOS
# ("mis-aligned LINKEDIT"). So: cargo build, then `cargo tauri bundle`.
{
    cargo build --release -p suite-desktop --bins --features tauri/custom-protocol \
        && (cd apps/desktop && "${TAURI[@]}" bundle --bundles app --features tauri/custom-protocol)
} >"$CARGO_TARGET_DIR/tray-build.log" 2>&1 \
    || { tail -30 "$CARGO_TARGET_DIR/tray-build.log" >&2; exit 1; }

BUILT="$CARGO_TARGET_DIR/release/bundle/macos/$APP_NAME.app"
[ -d "$BUILT" ] || { echo "no bundle at $BUILT" >&2; exit 1; }
VERSION=$(/usr/libexec/PlistBuddy -c "Print :CFBundleShortVersionString" "$BUILT/Contents/Info.plist")
ARCH=$(uname -m)

WORK="$CARGO_TARGET_DIR/tray-release-work"
STAGE="$WORK/stage"
rm -rf "$WORK"; mkdir -p "$STAGE" "$OUT_DIR"
APP="$STAGE/$APP_NAME.app"
ditto "$BUILT" "$APP"
# Strip only the finished binary (see the build step).
strip -x "$APP/Contents/MacOS/audio-suite"

APPLE="$ROOT/apple/mac-audio-bridge"
XC_DERIVED="$CARGO_TARGET_DIR/tray-xcode"
log "Building the audio driver and mediaremote-adapter (Release, unsigned; signed below)..."
command -v xcodegen >/dev/null || { echo "xcodegen is needed (brew install xcodegen)" >&2; exit 1; }
(cd "$APPLE" && xcodegen generate --quiet)
rm -rf "$XC_DERIVED/Build/Products"
for scheme in Driver MediaRemoteAdapter; do
    # The source paths are mapped like the Rust build's, so no home path
    # ends up in the binaries (checked below). Neither target links
    # SuiteCore, so the project resolves its stand-in and needs no
    # XCFramework (apple/SuiteCore/Package.swift).
    SUITECORE_VARIANT=none xcodebuild -project "$APPLE/MacAudioBridge.xcodeproj" -scheme "$scheme" -configuration Release \
        -derivedDataPath "$XC_DERIVED" CODE_SIGNING_ALLOWED=NO \
        OTHER_CFLAGS="\$(inherited) -ffile-prefix-map=$ROOT=/src" \
        build >"$CARGO_TARGET_DIR/tray-xcode-$scheme.log" 2>&1 \
        || { grep -E "error:" "$CARGO_TARGET_DIR/tray-xcode-$scheme.log" | head -20 >&2; tail -5 "$CARGO_TARGET_DIR/tray-xcode-$scheme.log" >&2; exit 1; }
done
PRODUCTS="$XC_DERIVED/Build/Products/Release"
ditto "$PRODUCTS/MacAudioBridge.driver" "$APP/Contents/Resources/MacAudioBridge.driver"
mkdir -p "$APP/Contents/Frameworks"
ditto "$PRODUCTS/MediaRemoteAdapter.framework" "$APP/Contents/Frameworks/MediaRemoteAdapter.framework"
cp "$APPLE/ThirdParty/mediaremote-adapter/bin/mediaremote-adapter.pl" "$APP/Contents/Resources/mediaremote-adapter.pl"
DRIVER_VERSION=$(/usr/libexec/PlistBuddy -c "Print :CFBundleShortVersionString" "$APP/Contents/Resources/MacAudioBridge.driver/Contents/Info.plist")
DRIVER_BUILD=$(/usr/libexec/PlistBuddy -c "Print :CFBundleVersion" "$APP/Contents/Resources/MacAudioBridge.driver/Contents/Info.plist")
echo "    driver $DRIVER_VERSION ($DRIVER_BUILD)"

log "Signing (hardened runtime, timestamp)..."
# Nested code first: the app's seal covers the driver and the framework.
codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" \
    "$APP/Contents/Resources/MacAudioBridge.driver"
codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" \
    "$APP/Contents/Frameworks/MediaRemoteAdapter.framework"
codesign --force --options runtime --timestamp --entitlements "$ENTITLEMENTS" \
    --sign "$SIGN_IDENTITY" "$APP"
codesign --verify --deep --strict "$APP"
if codesign -d --entitlements - --xml "$APP" 2>/dev/null | grep -q get-task-allow; then
    echo "get-task-allow is set" >&2; exit 1
fi

NOTARIZED=no
notary_ok() {
    [ -n "${NOTARY_PROFILE:-}" ] \
        && xcrun notarytool history --keychain-profile "$NOTARY_PROFILE" >/dev/null 2>&1
}
notarize() {
    local out id status
    out=$(xcrun notarytool submit "$1" --keychain-profile "$NOTARY_PROFILE" --wait --output-format json)
    id=$(plutil -extract id raw - <<<"$out"); status=$(plutil -extract status raw - <<<"$out")
    echo "    $(basename "$1"): submission $id, status $status"
    if [ "$status" != "Accepted" ]; then
        xcrun notarytool log "$id" --keychain-profile "$NOTARY_PROFILE" >&2 || true
        exit 1
    fi
}
if notary_ok; then
    log "Notarizing the app..."
    ditto -c -k --keepParent "$APP" "$WORK/app.zip"
    notarize "$WORK/app.zip"
    xcrun stapler staple -q "$APP"
    NOTARIZED=yes
else
    echo
    echo "NOTE: NOTARY_PROFILE is unset or unusable; skipping notarization and stapling."
    echo "      The result is signed only: Gatekeeper will warn on other Macs."
fi

ARTIFACT="$OUT_DIR/AudioSuite-$VERSION-macos-$ARCH.$FORMAT"
rm -f "$ARTIFACT"
if [ "$FORMAT" = dmg ]; then
    log "Creating the DMG..."
    ln -s /Applications "$STAGE/Applications"
    hdiutil create -quiet -volname "$APP_NAME $VERSION" -srcfolder "$STAGE" -ov -format UDZO -fs HFS+ "$ARTIFACT"
    codesign --force --timestamp --sign "$SIGN_IDENTITY" "$ARTIFACT"
    if [ "$NOTARIZED" = yes ]; then
        notarize "$ARTIFACT"
        xcrun stapler staple -q "$ARTIFACT"
    fi
else
    ditto -c -k --keepParent "$APP" "$ARTIFACT"
fi

log "Verifying..."
fail=0
codesign --verify --deep --strict -vv "$APP" 2>&1 | tail -2
if [ "$NOTARIZED" = yes ]; then
    spctl -a -vv "$APP" 2>&1 | head -3
    if xcrun stapler validate -q "$APP"; then
        echo "    app ticket stapled"
    else
        echo "    app has no stapled ticket" >&2
        fail=1
    fi
else
    spctl -a -vv "$APP" 2>&1 | head -3 || true
fi
PLIST="$APP/Contents/Info.plist"
for key in LSUIElement NSLocalNetworkUsageDescription NSAudioCaptureUsageDescription NSMicrophoneUsageDescription NSBonjourServices; do
    if /usr/libexec/PlistBuddy -c "Print :$key" "$PLIST" >/dev/null 2>&1; then
        echo "    Info.plist has $key"
    else
        echo "    Info.plist is MISSING $key" >&2; fail=1
    fi
done
for BIN in "$APP/Contents/MacOS/audio-suite" \
    "$APP/Contents/Resources/MacAudioBridge.driver/Contents/MacOS/MacAudioBridge" \
    "$APP/Contents/Frameworks/MediaRemoteAdapter.framework/MediaRemoteAdapter"; do
    users=$(strings -a "$BIN" | grep -c '/Users/' || true)
    name=$(strings -a "$BIN" | grep -c -F "$(id -un)" || true)
    echo "    $(basename "$BIN") strings: /Users/ hits $users, username hits $name"
    [ "$users" = 0 ] && [ "$name" = 0 ] || { echo "home path leaks into $BIN" >&2; fail=1; }
done
for nested in Resources/MacAudioBridge.driver Frameworks/MediaRemoteAdapter.framework Resources/mediaremote-adapter.pl; do
    [ -e "$APP/Contents/$nested" ] || { echo "the app is MISSING Contents/$nested" >&2; fail=1; }
done
[ "$fail" = 0 ] || exit 1

echo
echo "Artifact: $ARTIFACT (notarized: $NOTARIZED)"
