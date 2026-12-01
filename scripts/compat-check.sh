#!/usr/bin/env bash
# Rust <-> Swift wire compatibility, both directions.
#   1. Regenerates tests/fixtures/swift_golden.json from the Swift BridgeCore
#      in ../mac-audio-bridge (read-only; built from tools/swift-golden).
#   2. Runs the Rust tests that replay it (Swift -> Rust).
#   3. Dumps datagrams encoded by Rust and has Swift decode them (Rust -> Swift).
# Skip step 1 with --no-regen to test against the committed fixture.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$(pwd)
bridge="$root/../mac-audio-bridge"
fixture="$root/crates/bridge-core/tests/fixtures/swift_golden.json"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if [[ "${1:-}" != "--no-regen" ]]; then
  commit=$(git -C "$bridge" rev-parse --short HEAD)
  dirty=$(git -C "$bridge" status --porcelain -- Packages/BridgeCore ThirdParty | head -1)
  [[ -n "$dirty" ]] && commit="$commit+dirty"
  (cd tools/swift-golden && BRIDGECORE_COMMIT="$commit" swift run -q -c debug SwiftGolden generate "$fixture")
fi

cargo test -q -p bridge-core --test swift_compat
cargo test -q -p bridge-opus --test opus
cargo run -q -p bridge-core --example dump_rust_datagrams -- "$work/rust.json"
(cd tools/swift-golden && swift run -q -c debug SwiftGolden verify "$work/rust.json" | tail -1)
echo "compat-check: OK"
