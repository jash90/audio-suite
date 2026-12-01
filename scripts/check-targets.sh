#!/usr/bin/env bash
# Cross-target checks. bridge-core and bridge-proto are pure Rust; bridge-opus also compiles C
# (libopus), so it needs a C toolchain for the target.
#   iOS:      needs full Xcode (iphoneos SDK); Command Line Tools are not enough.
#   Android:  uses the NDK under $ANDROID_NDK_HOME or ~/Library/Android/sdk/ndk/<newest>.
set -uo pipefail
cd "$(dirname "$0")/.."
status=0
run() { echo "== $*"; "$@" >/dev/null 2>"${TMPDIR:-/tmp}/check-targets.err" && echo "   ok" || { echo "   FAILED"; tail -3 "${TMPDIR:-/tmp}/check-targets.err"; status=1; }; }

for target in aarch64-apple-ios aarch64-linux-android x86_64-unknown-linux-gnu x86_64-pc-windows-msvc; do
  run cargo check -p bridge-core -p bridge-proto --target "$target"
done

ndk="${ANDROID_NDK_HOME:-$(ls -d "$HOME"/Library/Android/sdk/ndk/* 2>/dev/null | sort -V | tail -1)}"
bin="$ndk/toolchains/llvm/prebuilt/darwin-x86_64/bin"
if [[ -x "$bin/aarch64-linux-android26-clang" ]]; then
  export CC_aarch64_linux_android="$bin/aarch64-linux-android26-clang"
  export AR_aarch64_linux_android="$bin/llvm-ar"
  export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$bin/aarch64-linux-android26-clang"
  run cargo test --workspace --target aarch64-linux-android --no-run
else
  echo "== Android NDK not found; skipping bridge-opus for Android"
fi

if xcrun --sdk iphoneos --show-sdk-path >/dev/null 2>&1; then
  run cargo build -p bridge-opus --target aarch64-apple-ios
else
  echo "== iphoneos SDK missing (install Xcode); skipping bridge-opus for iOS"
fi
exit $status
