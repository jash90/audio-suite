#!/usr/bin/env bash
# Builds the macOS tray app as a signed, notarized, stapled "Audio Suite.app"
# inside a DMG (or a zip with --zip). The app carries, from
# apple/mac-audio-bridge (built with xcodegen + xcodebuild, Release):
#   Contents/Resources/MacAudioBridge.driver   the HAL driver; the app installs
#       or updates it with the administrator prompt (apps/desktop-core driver.rs)
#   Contents/Frameworks/MediaRemoteAdapter.framework and
#   Contents/Resources/mediaremote-adapter.pl  Now Playing (now_playing_macos.rs)
#
# Usage: scripts/release-macos-tray.sh [--gpui] [--zip | --app-only] [--no-notarize]
#   --gpui         the native GPUI window (apps/desktop-gpui) instead of the
#                  Tauri shell (apps/desktop). Same name, bundle id, Info.plist
#                  keys, entitlements, icon and nested driver/adapter, so the
#                  macOS permissions granted to the Tauri app carry over. The
#                  bundle also carries the login agent
#                  (apps/desktop-gpui/bundle/dev.audiosuite.desktop.login.plist).
#                  The signed .app is left in OUT_DIR next to the DMG or zip.
#   --zip          a zip instead of a DMG
#                  (--gpui always adds the zip and its .sha256 for the
#                  in-app updater)
#   --app-only     no DMG or zip: only the signed (and notarized) .app in OUT_DIR
#   --no-notarize  skip notarization even when NOTARY_PROFILE is set
#
# Environment (nothing here is committed, so no names or IDs live in the repo):
#   SIGN_IDENTITY   codesign identity: the SHA-1 (names can be ambiguous) or name of a "Developer ID
#                   Application" certificate. Default: the first one in the
#                   login keychain. The Team ID is read from it, never stored.
#   NOTARY_PROFILE  notarytool keychain profile (xcrun notarytool
#                   store-credentials). Unset or unusable: notarization is
#                   skipped with a message, and the result is signed only.
#   OUT_DIR         where the artifact goes (default: target/release-tray, or
#                   target/release-gpui with --gpui).
#   CARGO_TARGET_DIR  as usual; default <repo>/target.
#
# The binary is built with --remap-path-prefix for the repo, CARGO_HOME and
# rustup, and the binary is stripped, so no home path ends up in it.
# Signing: hardened runtime, secure timestamp, apps/desktop/Entitlements.plist.
# Never uses sudo.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT="$PWD"

usage() { echo "usage: $0 [--gpui] [--zip | --app-only] [--no-notarize]" >&2; exit 2; }
SHELL_KIND=tauri
FORMAT=dmg
NOTARIZE=auto
for arg in "$@"; do
    case "$arg" in
        --gpui) SHELL_KIND=gpui ;;
        --zip) FORMAT=zip ;;
        --app-only) FORMAT=app ;;
        --no-notarize) NOTARIZE=no ;;
        *) usage ;;
    esac
done

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
# Distinct names per shell, so one never overwrites the other's output.
if [ "$SHELL_KIND" = gpui ]; then
    EXE=suite-desktop-gpui
    TAG=gpui
    ARTIFACT_STEM=AudioSuite-gpui
else
    EXE=audio-suite
    TAG=tray
    ARTIFACT_STEM=AudioSuite
fi
OUT_DIR="${OUT_DIR:-$ROOT/target/release-$TAG}"
# A fresh checkout has no target dir yet, and the build log goes there.
mkdir -p "$CARGO_TARGET_DIR"
ENTITLEMENTS="$ROOT/apps/desktop/Entitlements.plist"
APP_NAME="Audio Suite"
BUNDLE_ID=dev.audiosuite.desktop
LOGIN_AGENT="$ROOT/apps/desktop-gpui/bundle/$BUNDLE_ID.login.plist"
log() { printf '\n==> %s\n' "$*"; }

if [ -z "${SIGN_IDENTITY:-}" ]; then
    SIGN_IDENTITY=$(security find-identity -v -p codesigning \
        | awk '/"Developer ID Application:/ { print $2; exit }')
fi
[ -n "$SIGN_IDENTITY" ] || { echo "No Developer ID Application identity; set SIGN_IDENTITY." >&2; exit 1; }

US=$'\x1f'
CARGO_HOME_DIR="${CARGO_HOME:-$HOME/.cargo}"
RUSTUP_DIR="${RUSTUP_HOME:-$HOME/.rustup}"
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$ROOT=/src${US}--remap-path-prefix=$CARGO_HOME_DIR=/cargo${US}--remap-path-prefix=$RUSTUP_DIR=/rustup"

WORK="$CARGO_TARGET_DIR/$TAG-release-work"
STAGE="$WORK/stage"
APP="$STAGE/$APP_NAME.app"
ARCH=$(uname -m)

if [ "$SHELL_KIND" = tauri ]; then
    # The Tauri CLI: an installed one, else a copy under the target dir.
    if cargo tauri --version >/dev/null 2>&1; then
        TAURI=(cargo tauri)
    else
        log "Installing the Tauri CLI under $CARGO_TARGET_DIR/tauri-cli ..."
        cargo install tauri-cli --locked --version '^2' --root "$CARGO_TARGET_DIR/tauri-cli"
        TAURI=("$CARGO_TARGET_DIR/tauri-cli/bin/cargo-tauri" tauri)
    fi

    log "Building the app (release, paths remapped)..."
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

    rm -rf "$WORK"; mkdir -p "$STAGE" "$OUT_DIR"
    ditto "$BUILT" "$APP"
else
    # GPUI needs a newer toolchain than the workspace MSRV (apps/desktop-gpui/Cargo.toml).
    if ! rustc --version | awk '{split($2, v, "."); exit !(v[1] > 1 || v[2] >= 100)}'; then
        echo "suite-desktop-gpui needs Rust 1.100 or newer; rustc is $(rustc --version | awk '{print $2}')." >&2
        exit 1
    fi
    log "Building the GPUI app (release, paths remapped)..."
    cargo build --release -p suite-desktop-gpui --bin "$EXE" >"$CARGO_TARGET_DIR/gpui-build.log" 2>&1 \
        || { tail -30 "$CARGO_TARGET_DIR/gpui-build.log" >&2; exit 1; }
    # `…#suite-desktop-gpui@0.1.0` or `…#0.1.0`, depending on the path.
    VERSION=$(cargo pkgid -p suite-desktop-gpui | sed -E 's/.*[#@]//')

    log "Assembling $APP_NAME.app $VERSION..."
    rm -rf "$WORK"; mkdir -p "$STAGE" "$OUT_DIR"
    mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$APP/Contents/Library/LaunchAgents"
    cp "$CARGO_TARGET_DIR/release/$EXE" "$APP/Contents/MacOS/$EXE"
    cp "$LOGIN_AGENT" "$APP/Contents/Library/LaunchAgents/"
    # The icon: an .icns from the Tauri app's 256 px PNG.
    ICONSET="$WORK/AppIcon.iconset"
    mkdir -p "$ICONSET"
    for size in 16 32 128 256; do
        sips -z "$size" "$size" apps/desktop/icons/icon.png --out "$ICONSET/icon_${size}x${size}.png" >/dev/null
        double=$((size * 2))
        [ "$double" -le 256 ] \
            && sips -z "$double" "$double" apps/desktop/icons/icon.png --out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
    done
    iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"
    # Info.plist: the bundle keys here, then the Tauri app's Info.plist
    # (LSUIElement, usage strings, Bonjour services) merged in, so both
    # shells ask for the same permissions with the same words.
    PLIST="$APP/Contents/Info.plist"
    pb() { /usr/libexec/PlistBuddy -c "$1" "$PLIST" >/dev/null; }
    pb "Add :CFBundleDevelopmentRegion string en"
    pb "Add :CFBundleDisplayName string $APP_NAME"
    pb "Add :CFBundleExecutable string $EXE"
    pb "Add :CFBundleIconFile string AppIcon"
    pb "Add :CFBundleIdentifier string $BUNDLE_ID"
    pb "Add :CFBundleInfoDictionaryVersion string 6.0"
    pb "Add :CFBundleName string $APP_NAME"
    pb "Add :CFBundlePackageType string APPL"
    pb "Add :CFBundleShortVersionString string $VERSION"
    pb "Add :CFBundleVersion string $VERSION"
    pb "Add :LSApplicationCategoryType string public.app-category.utilities"
    pb "Add :LSMinimumSystemVersion string 14.6"
    pb "Add :NSHighResolutionCapable bool true"
    # Relative: PlistBuddy splits its command on spaces (the cwd is $ROOT).
    pb "Merge apps/desktop/Info.plist"
    plutil -lint -s "$PLIST"
fi
# Strip only the finished binary (see the build step).
strip -x "$APP/Contents/MacOS/$EXE"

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
# The linker's debug map (N_OSO entries) names each object file under the
# derived data, a home path that -ffile-prefix-map does not reach: strip it
# (they are signed again below).
strip -S "$APP/Contents/Resources/MacAudioBridge.driver/Contents/MacOS/MacAudioBridge" \
    "$APP/Contents/Frameworks/MediaRemoteAdapter.framework/Versions/A/MediaRemoteAdapter" \
    2> >(grep -v 'invalidate the code signature' >&2) \
    || { echo "strip failed on the driver or the adapter" >&2; exit 1; }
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
    [ "$NOTARIZE" != no ] && [ -n "${NOTARY_PROFILE:-}" ] \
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
    echo "NOTE: notarization is off (--no-notarize) or NOTARY_PROFILE is unset or unusable;"
    echo "      skipping notarization and stapling. The result is signed only: Gatekeeper"
    echo "      will warn on other Macs."
fi

ARTIFACT="$OUT_DIR/$ARTIFACT_STEM-$VERSION-macos-$ARCH.$FORMAT"
if [ "$FORMAT" = app ]; then
    ARTIFACT="$OUT_DIR/$APP_NAME.app"
fi
rm -rf "$ARTIFACT"
if [ "$FORMAT" = dmg ]; then
    log "Creating the DMG..."
    ln -s /Applications "$STAGE/Applications"
    hdiutil create -quiet -volname "$APP_NAME $VERSION" -srcfolder "$STAGE" -ov -format UDZO -fs HFS+ "$ARTIFACT"
    codesign --force --timestamp --sign "$SIGN_IDENTITY" "$ARTIFACT"
    if [ "$NOTARIZED" = yes ]; then
        notarize "$ARTIFACT"
        xcrun stapler staple -q "$ARTIFACT"
    fi
elif [ "$FORMAT" = zip ]; then
    ditto -c -k --keepParent "$APP" "$ARTIFACT"
fi
# The in-app updater (GPUI) downloads the app as a zip and checks it
# against its .sha256: both ship beside the DMG.
UPDATE_ZIP=""
if [ "$SHELL_KIND" = gpui ] && [ "$FORMAT" != app ]; then
    UPDATE_ZIP="$OUT_DIR/$ARTIFACT_STEM-$VERSION-macos-$ARCH.zip"
    if [ "$FORMAT" != zip ]; then
        rm -f "$UPDATE_ZIP"
        ditto -c -k --keepParent "$APP" "$UPDATE_ZIP"
    fi
    (cd "$OUT_DIR" && shasum -a 256 "$(basename "$UPDATE_ZIP")" > "$(basename "$UPDATE_ZIP").sha256")
fi
# The .app itself, for a live test without mounting the DMG (GPUI; --app-only).
if [ "$FORMAT" = app ] || [ "$SHELL_KIND" = gpui ]; then
    rm -rf "${OUT_DIR:?}/$APP_NAME.app"
    ditto "$APP" "$OUT_DIR/$APP_NAME.app"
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
for key in LSUIElement NSLocalNetworkUsageDescription NSAudioCaptureUsageDescription NSMicrophoneUsageDescription \
    NSBluetoothAlwaysUsageDescription NSBonjourServices; do
    if /usr/libexec/PlistBuddy -c "Print :$key" "$PLIST" >/dev/null 2>&1; then
        echo "    Info.plist has $key"
    else
        echo "    Info.plist is MISSING $key" >&2; fail=1
    fi
done
if [ "$SHELL_KIND" = gpui ]; then
    AGENT="$APP/Contents/Library/LaunchAgents/$BUNDLE_ID.login.plist"
    program=$(/usr/libexec/PlistBuddy -c "Print :BundleProgram" "$AGENT" 2>/dev/null || true)
    if plutil -lint -s "$AGENT" && [ "$program" = "Contents/MacOS/$EXE" ]; then
        echo "    login agent starts $program --background"
    else
        echo "    the login agent is invalid or does not start Contents/MacOS/$EXE" >&2; fail=1
    fi
fi
for BIN in "$APP/Contents/MacOS/$EXE" \
    "$APP/Contents/Resources/MacAudioBridge.driver/Contents/MacOS/MacAudioBridge" \
    "$APP/Contents/Frameworks/MediaRemoteAdapter.framework/MediaRemoteAdapter"; do
    # grep over the raw bytes: `strings` skips parts of a universal binary.
    users=$(LC_ALL=C grep -a -c '/Users/' "$BIN" || true)
    # As a path segment: a short name alone can match machine code.
    name=$(LC_ALL=C grep -a -c -F "/$(id -un)/" "$BIN" || true)
    echo "    $(basename "$BIN") bytes: /Users/ hits $users, username hits $name"
    [ "$users" = 0 ] && [ "$name" = 0 ] || { echo "home path leaks into $BIN" >&2; fail=1; }
done
for nested in Resources/MacAudioBridge.driver Frameworks/MediaRemoteAdapter.framework Resources/mediaremote-adapter.pl; do
    [ -e "$APP/Contents/$nested" ] || { echo "the app is MISSING Contents/$nested" >&2; fail=1; }
done
[ "$fail" = 0 ] || exit 1

echo
echo "Artifact: $ARTIFACT (notarized: $NOTARIZED)"
if [ -n "$UPDATE_ZIP" ]; then
    echo "Update:   $UPDATE_ZIP (+ .sha256)"
fi
