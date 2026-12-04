#!/usr/bin/env bash
# Cross-target checks. bridge-core and bridge-proto are pure Rust; bridge-opus also compiles C
# (libopus), so it needs a C toolchain for the target.
#   iOS:      needs full Xcode (iphoneos SDK); Command Line Tools are not enough.
#   Android:  uses the NDK under $ANDROID_NDK_HOME or ~/Library/Android/sdk/ndk/<newest>.
#
# Usage: check-targets.sh [all|ios|android]   (default: all)
#   ios      Apple targets (darwin, iOS) and the macOS adapters; needs a macOS host.
#   android  Android targets and the Linux/Windows cross checks; runs on Linux or macOS.
# Checks of the host itself (host cpal, suite-ffi) run in every scope.
set -uo pipefail
cd "$(dirname "$0")/.."
scope="${1:-all}"
case "$scope" in all|ios|android) ;; *) echo "usage: $0 [all|ios|android]" >&2; exit 2 ;; esac
want() { [[ "$scope" == all || "$scope" == "$1" ]]; }
status=0
run() { echo "== $*"; "$@" >/dev/null 2>"${TMPDIR:-/tmp}/check-targets.err" && echo "   ok" || { echo "   FAILED"; tail -3 "${TMPDIR:-/tmp}/check-targets.err"; status=1; }; }

# Pure crates, bt-idle (objc2 on macOS, zbus on Linux), the device/discovery traits, the peer-link core
# with its std-only TCP shell (feature net; no backend features) and app-audio (its Core Audio backend
# compiles on macOS only) on all five targets.
targets=()
want ios && targets+=(aarch64-apple-darwin aarch64-apple-ios)
want android && targets+=(aarch64-linux-android)
want android && targets+=(x86_64-unknown-linux-gnu x86_64-pc-windows-msvc)
for target in "${targets[@]}"; do
  run cargo check -p bridge-core -p bridge-proto -p audio-io -p discovery -p bt-idle -p peer-link -p app-audio --features peer-link/net --target "$target"
done

# peer-link's macOS adapters (keychain, IOBluetooth).
if want ios; then
  run cargo check -p peer-link --features macos,net --target aarch64-apple-darwin
  # The phone handoff's client half on the iPhone itself: the keychain store
  # it keeps its pairing in (Security.framework only), the client, and the
  # tests of both, which the simulator does not run but which must compile.
  run cargo check -p peer-link --features net,os-rng,keychain --target aarch64-apple-ios
  run cargo check -p peer-link --tests --features net,os-rng --target aarch64-apple-ios
  if rustup target list --installed 2>/dev/null | grep -qx aarch64-apple-ios-sim; then
    run cargo check -p peer-link --tests --features net,os-rng,keychain --target aarch64-apple-ios-sim
  else
    echo "== Rust target aarch64-apple-ios-sim not installed; skipping peer-link for the simulator"
  fi
fi

# Desktop backends. Linux cpal needs ALSA headers (alsa-sys via pkg-config), so it is
# checked only on a Linux host; Windows (WASAPI) needs no C toolchain.
want android && run cargo check -p audio-io -p discovery --features audio-io/cpal,discovery/mdns --target x86_64-pc-windows-msvc
run cargo check -p audio-io -p discovery --features audio-io/cpal,discovery/mdns
if [[ "$(uname -s)" == Linux ]]; then
  run cargo check -p audio-io -p discovery --features audio-io/cpal,discovery/mdns --target x86_64-unknown-linux-gnu
else
  echo "== not a Linux host; skipping cpal (ALSA) for Linux"
fi

# suite-ffi (UniFFI facade) carries bridge-opus, so it needs a C toolchain for
# the target: the host here, Android below (in the workspace line), iOS with
# Xcode below. Windows and Linux are not checked (no cross C toolchain).
run cargo check -p suite-ffi --all-targets
# The phone handoff's Mac side and its simulator (an ignored live test,
# crates/peer-link/tests/phone_simulator.rs) are behind features; make sure
# they compile.
run cargo check -p peer-link --tests --features net,os-rng

ndk="${ANDROID_NDK_HOME:-$(ls -d "$HOME"/Library/Android/sdk/ndk/* 2>/dev/null | sort -V | tail -1)}"
case "$(uname -s)" in Linux) ndk_host=linux-x86_64 ;; *) ndk_host=darwin-x86_64 ;; esac
bin="$ndk/toolchains/llvm/prebuilt/$ndk_host/bin"
if ! want android; then
  :
elif [[ -x "$bin/aarch64-linux-android26-clang" ]]; then
  export CC_aarch64_linux_android="$bin/aarch64-linux-android26-clang"
  export AR_aarch64_linux_android="$bin/llvm-ar"
  export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$bin/aarch64-linux-android26-clang"
  # The desktop apps (suite-cli, the Tauri tray app, the GPUI window and their
  # core) are not Android code: the tray apps need a desktop window and tray,
  # the core the desktop cpal and mDNS backends. They build on the host only.
  run cargo test --workspace --exclude suite-cli --exclude suite-desktop --exclude suite-desktop-gpui \
    --exclude suite-desktop-core \
    --target aarch64-linux-android --no-run
else
  echo "== Android NDK not found; skipping bridge-opus for Android"
fi

if ! want ios; then
  :
elif xcrun --sdk iphoneos --show-sdk-path >/dev/null 2>&1; then
  # cc builds libopus for this minimum too; without it cc uses the SDK version
  # while rustc links for iOS 10 and the suite-ffi dylib fails to link.
  export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-18.0}"
  run cargo build -p bridge-opus --target aarch64-apple-ios
  run cargo build -p suite-ffi --lib --target aarch64-apple-ios
  if rustup target list --installed 2>/dev/null | grep -qx aarch64-apple-ios-sim; then
    run cargo build -p suite-ffi --lib --target aarch64-apple-ios-sim
  else
    echo "== Rust target aarch64-apple-ios-sim not installed; skipping suite-ffi for the simulator"
  fi
else
  echo "== iphoneos SDK missing (install Xcode); skipping bridge-opus and suite-ffi for iOS"
fi
exit $status
