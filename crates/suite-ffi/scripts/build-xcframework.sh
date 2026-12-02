#!/usr/bin/env bash
# Builds SuiteFFI.xcframework (static libraries for iOS devices and the
# Apple-silicon simulator, the generated C header, the render header and a
# module map) plus the generated Swift bindings, then compiles and links
# bindings-tests/ios against each slice with the iOS SDK. Needs full Xcode;
# runs nothing on a simulator.
#
#   usage: build-xcframework.sh [--test-support] [out-dir]
#   default out-dir: $CARGO_TARGET_DIR/suite-ffi-ios (suite-ffi-ios-testing with
#   --test-support)
#   --test-support  builds the slices and the bindings with the `test-support`
#   feature (FakeMac, startTestTone) for the simulator tests of
#   apple/SuiteCore. Never ship that variant in an app.
#   IPHONEOS_DEPLOYMENT_TARGET  default 18.0, the iOS app's minimum. It must be
#   set: otherwise cc builds libopus for the SDK version while rustc links for
#   iOS 10, and the link fails on ___chkstk_darwin.
set -euo pipefail
cd "$(dirname "$0")/../../.."
crate=crates/suite-ffi
target="${CARGO_TARGET_DIR:-$PWD/target}"
features=bindgen lib_features=() suffix=
if [[ "${1:-}" == --test-support ]]; then
  features=bindgen,test-support lib_features=(--features test-support) suffix=-testing
  shift
fi
out="${1:-$target/suite-ffi-ios$suffix}"
export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-18.0}"
if ! xcrun --sdk iphoneos --show-sdk-path >/dev/null 2>&1; then
  echo "iphoneos SDK missing: install Xcode" >&2
  exit 1
fi

echo "== host library and uniffi-bindgen"
cargo build -q -p suite-ffi --release --features "$features"
slices=(aarch64-apple-ios aarch64-apple-ios-sim)
for slice in "${slices[@]}"; do
  echo "== $slice"
  cargo build -q -p suite-ffi --lib --release --target "$slice" ${lib_features[@]+"${lib_features[@]}"}
done

rm -rf "$out" && mkdir -p "$out/include"
"$target/release/uniffi-bindgen" generate --library "$target/release/libsuite_ffi.dylib" --language swift \
  --out-dir "$out/swift" >/dev/null
cp "$out/swift/suite_ffiFFI.h" "$crate/include/suite_ffi_render.h" "$out/include/"
cat >"$out/include/module.modulemap" <<'MAP'
module suite_ffiFFI { header "suite_ffiFFI.h" export * }
module SuiteFFIRender { header "suite_ffi_render.h" export * }
MAP

echo "== SuiteFFI.xcframework"
xcodebuild -create-xcframework \
  -library "$target/aarch64-apple-ios/release/libsuite_ffi.a" -headers "$out/include" \
  -library "$target/aarch64-apple-ios-sim/release/libsuite_ffi.a" -headers "$out/include" \
  -output "$out/SuiteFFI.xcframework" >/dev/null

compile() { # sdk, swift target triple, directory of the static library (linked by path: -l would pick the dylib)
  xcrun --sdk "$1" swiftc -swift-version 6 -target "$2" -I "$out/include" \
    "$out/swift/suite_ffi.swift" "$crate/bindings-tests/ios/main.swift" "$3/libsuite_ffi.a" -o "$out/smoke-$1"
}
echo "== Swift bindings: compile and link for iphoneos"
compile iphoneos "arm64-apple-ios$IPHONEOS_DEPLOYMENT_TARGET" "$target/aarch64-apple-ios/release"
echo "== Swift bindings: compile and link for iphonesimulator"
compile iphonesimulator "arm64-apple-ios$IPHONEOS_DEPLOYMENT_TARGET-simulator" "$target/aarch64-apple-ios-sim/release"
file "$out/smoke-iphoneos" "$out/smoke-iphonesimulator" | sed "s|$out/||"
echo "$out/SuiteFFI.xcframework"
