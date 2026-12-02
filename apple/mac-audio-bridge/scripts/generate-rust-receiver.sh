#!/usr/bin/env bash
# Generates MacAudioBridge.xcodeproj WITH the opt-in `ReceiverRust` target
# and `Receiver-Rust` scheme, which link the Rust engine (SuiteCore, the
# package at apple/SuiteCore in this repository). See docs/rust-engine.md.
#
#   usage: scripts/generate-rust-receiver.sh
#
# SuiteCore's XCFramework and generated Swift are not committed; build them
# first from the repository root (app variant):
#   scripts/build-suitecore.sh
#
# Plain `xcodegen generate` (without this script) produces the project
# without any SuiteCore reference again.
set -euo pipefail
cd "$(dirname "$0")/.."

# Relative to this directory; config/xcodegen-suitecore.yml uses the same path.
package="../SuiteCore"
if [[ ! -f "$package/Package.swift" ]]; then
  echo "no SuiteCore package at apple/SuiteCore" >&2
  exit 1
fi
missing=0
for artifact in "Artifacts/app/SuiteFFI.xcframework" "Sources/SuiteCore/Generated/app/suite_ffi.swift"; do
  if [[ ! -e "$package/$artifact" ]]; then
    echo "missing apple/SuiteCore/$artifact" >&2
    missing=1
  fi
done
if [[ $missing == 1 ]]; then
  echo "build it first, from the repository root: scripts/build-suitecore.sh" >&2
  exit 1
fi

MAB_SUITECORE=YES xcodegen generate
echo "Generated with ReceiverRust (scheme Receiver-Rust) linking apple/SuiteCore"
