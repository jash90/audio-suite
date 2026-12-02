#!/usr/bin/env bash
# Generates MacAudioBridge.xcodeproj WITH the opt-in `ReceiverRust` target
# and `Receiver-Rust` scheme, which link the Rust engine (SuiteCore) from an
# audio-suite checkout. See docs/rust-engine.md.
#
#   usage: scripts/generate-rust-receiver.sh [path/to/audio-suite]
#   default: $AUDIO_SUITE_DIR, else ../audio-suite next to this repository
#
# SuiteCore's XCFramework and generated Swift are not committed anywhere;
# build them first in audio-suite (app variant):
#   scripts/build-suitecore.sh
#
# Plain `xcodegen generate` (without this script) produces the project
# without any SuiteCore reference again.
set -euo pipefail
cd "$(dirname "$0")/.."

suite="${1:-${AUDIO_SUITE_DIR:-../audio-suite}}"
if [[ ! -d "$suite" ]]; then
  echo "audio-suite checkout not found at '$suite'" >&2
  echo "pass its path as the first argument or set AUDIO_SUITE_DIR" >&2
  exit 1
fi
package="$(cd "$suite" && pwd)/apple/SuiteCore"
if [[ ! -f "$package/Package.swift" ]]; then
  echo "no SuiteCore package at $package (audio-suite too old?)" >&2
  exit 1
fi
missing=0
for artifact in "Artifacts/app/SuiteFFI.xcframework" "Sources/SuiteCore/Generated/app/suite_ffi.swift"; do
  if [[ ! -e "$package/$artifact" ]]; then
    echo "missing $package/$artifact" >&2
    missing=1
  fi
done
if [[ $missing == 1 ]]; then
  echo "build it first: (cd '$suite' && scripts/build-suitecore.sh)" >&2
  exit 1
fi

MAB_SUITECORE=YES SUITECORE_PACKAGE_PATH="$package" xcodegen generate
echo "Generated with ReceiverRust (scheme Receiver-Rust) linking $package"
