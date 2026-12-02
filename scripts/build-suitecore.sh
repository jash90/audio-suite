#!/usr/bin/env bash
# Builds one variant of the SuiteCore Swift package's binary inputs and
# installs them into apple/SuiteCore (gitignored):
#   Artifacts/<variant>/SuiteFFI.xcframework        static libraries + headers
#   Sources/SuiteCore/Generated/<variant>/suite_ffi.swift   UniFFI bindings
# Both come from one Rust build, so their UniFFI checksums match.
#
#   usage: build-suitecore.sh [app|testing]   (default: app)
#   app      what the iOS app links; no test helpers (checked below)
#   testing  with the `test-support` feature (FakeMac, startTestTone), for
#            scripts/test-ios.sh; Package.swift picks it only when
#            SUITECORE_VARIANT=testing
#
# Needs full Xcode and the Rust targets aarch64-apple-ios and
# aarch64-apple-ios-sim. IPHONEOS_DEPLOYMENT_TARGET defaults to 18.0 (see
# crates/suite-ffi/scripts/build-xcframework.sh).
set -euo pipefail
cd "$(dirname "$0")/.."
variant="${1:-app}"
target="${CARGO_TARGET_DIR:-$PWD/target}"
package=apple/SuiteCore
case "$variant" in
  app) flag=() ;;
  testing) flag=(--test-support) ;;
  *) echo "usage: $0 [app|testing]" >&2; exit 2 ;;
esac

build="$target/suitecore-$variant"
crates/suite-ffi/scripts/build-xcframework.sh ${flag[@]+"${flag[@]}"} "$build"

artifacts="$package/Artifacts/$variant"
generated="$package/Sources/SuiteCore/Generated/$variant"
rm -rf "$artifacts" "$generated"
mkdir -p "$artifacts" "$generated"
cp -R "$build/SuiteFFI.xcframework" "$artifacts/"
cp "$build/swift/suite_ffi.swift" "$generated/"

# The app variant must not carry the test helpers (M4.1: test-support stays
# out of the app artifacts), in the Swift or in either static library.
if [[ "$variant" == app ]]; then
  leaks=0
  if grep -Eq 'FakeMac|startTestTone|start_test_tone' "$generated/suite_ffi.swift"; then
    echo "app variant: test helpers in the generated Swift" >&2
    leaks=1
  fi
  for lib in "$artifacts"/SuiteFFI.xcframework/*/libsuite_ffi.a; do
    # Captured first: `nm | grep -q` under pipefail can report no match when
    # grep exits early and nm dies of SIGPIPE. nm exits non-zero here anyway
    # (it cannot read the LLVM bitcode Rust ships in its std objects), so the
    # render entry point serves as the positive control that it read ours.
    symbols=$(nm -gU "$lib" 2>/dev/null || true)
    if ! grep -q '_suite_ffi_render$' <<<"$symbols"; then
      echo "nm did not list suite_ffi_render in ${lib#"$artifacts"/}" >&2
      exit 1
    fi
    if grep -Eq 'fakemac|start_test_tone' <<<"$symbols"; then
      echo "app variant: test helper symbols in ${lib#"$artifacts"/}" >&2
      leaks=1
    fi
  done
  [[ $leaks == 0 ]] || exit 1
  echo "app variant: no test helpers in the Swift or the static libraries"
fi
echo "SuiteCore $variant variant installed in $package"
