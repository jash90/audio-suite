#!/usr/bin/env bash
# Rust <-> Swift wire compatibility, both directions.
#   1. Regenerates tests/fixtures/swift_golden.json from the Swift BridgeCore
#      in apple/mac-audio-bridge (read-only; built from tools/swift-golden).
#   2. Runs the Rust tests that replay it (Swift -> Rust).
#   3. Dumps datagrams encoded by Rust and has Swift decode them (Rust -> Swift).
#   4. The same for bridge-proto: keepalives, mic datagrams and control
#      messages (the fixture's `proto` section, both directions).
#   5. The sender: Swift StreamFrameEncoder + RedundancyPacker datagrams for
#      a scripted input, replayed byte for byte by the Rust sender framer
#      (crates/bridge-engine/tests/fixtures/swift_sender_golden.json).
#   6. The playout reader: Swift PCMFrameReader output on recorded PCM / Opus,
#      LAN / WAN scenarios, replayed by the Rust reader (the fixture's
#      `playout` section; Swift -> Rust only).
# Skip step 1 with --no-regen to test against the committed fixture.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$(pwd)
# The Swift sources the fixtures come from (in this repository). libopus is
# part of them: the Swift package builds third_party/opus (the Swift tree's
# ThirdParty/opus/Sources/COpus is a symlink to it).
swift_paths=(apple/mac-audio-bridge/Packages/BridgeCore apple/mac-audio-bridge/ThirdParty
  third_party/opus)
fixture="$root/crates/bridge-core/tests/fixtures/swift_golden.json"
sender_fixture="$root/crates/bridge-engine/tests/fixtures/swift_sender_golden.json"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if [[ "${1:-}" != "--no-regen" ]]; then
  # Stamp: the last commit that touched the Swift sources, not HEAD, so the
  # fixtures change only when BridgeCore does.
  commit=$(git log -1 --format=%h -- "${swift_paths[@]}")
  dirty=$(git status --porcelain -- "${swift_paths[@]}" | head -1)
  [[ -n "$dirty" ]] && commit="$commit+dirty"
  (cd tools/swift-golden && BRIDGECORE_COMMIT="$commit" swift run -q -c debug SwiftGolden generate "$fixture")
  (cd tools/swift-golden && BRIDGECORE_COMMIT="$commit" swift run -q -c debug SwiftGolden generate-sender "$sender_fixture")
fi

cargo test -q -p bridge-core --test swift_compat
cargo test -q -p bridge-core --test swift_playout
cargo test -q -p bridge-opus --test opus
cargo test -q -p bridge-engine --test sender_golden
cargo run -q -p bridge-core --example dump_rust_datagrams -- "$work/rust.json"
(cd tools/swift-golden && swift run -q -c debug SwiftGolden verify "$work/rust.json" | tail -1)
cargo test -q -p bridge-proto --test swift_proto_compat
cargo run -q -p bridge-proto --example dump_rust_proto -- "$work/rust-proto.json"
(cd tools/swift-golden && swift run -q -c debug SwiftGolden verify-proto "$work/rust-proto.json" | tail -1)
echo "compat-check: OK"
