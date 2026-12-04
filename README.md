# audio-suite

A Rust core for one cross-platform tool that combines Mac Audio Bridge, BT
Audio Idle Disconnect, per-app audio control and Bluetooth peripheral
handoff (both clean-room), for macOS, Windows, Linux, iOS and Android.

- [docs/feature-matrix.md](docs/feature-matrix.md): every feature × 5 platforms
- [docs/architecture.md](docs/architecture.md): crates, boundary, UI choice, build, milestones
- [docs/msrv.md](docs/msrv.md): Rust toolchain floors and how CI enforces them
- [docs/protocol.md](docs/protocol.md): wire format and control protocol (compatible with Swift BridgeCore)

## Crates

- `crates/bridge-core`: wire format v6, redundancy packer, jitter buffer, SPSC ring (pure Rust)
- `crates/bridge-opus`: vendored libopus 1.5.2 (`third_party/opus`, BSD licence in its COPYING; the Swift package under `apple/` builds the same tree through a symlink)

## Apple apps (`apple/`)

- [`apple/mac-audio-bridge`](apple/mac-audio-bridge/README.md): the Swift
  Mac Audio Bridge, imported with its full history. The iOS receiver
  (`Apps/Receiver-iOS`), the macOS virtual output driver (`Driver`, C++ on
  libASPL), the vendored mediaremote-adapter and the `BridgeCore` Swift
  package. The Swift Mac sender app was retired in M5: the Rust sender and
  the tray app (`apps/desktop`) replace it, and the tray app bundles the
  driver and the adapter (`scripts/release-macos-tray.sh`); see
  [docs/reports/m5-sender-parity.md](docs/reports/m5-sender-parity.md). The
  Rust crates are a wire-compatible port of `BridgeCore` (checked by
  `scripts/compat-check.sh`, against Swift golden data built from it), and
  the Rust sender speaks the same wire protocol to the iOS receiver (live
  test status in `docs/reports`). Its own code is licensed like the rest of
  this repository, MIT OR Apache-2.0 (see [License](#license)). Third-party
  code it vendors keeps its own licence files in
  `apple/mac-audio-bridge/ThirdParty` (libASPL: MIT, mediaremote-adapter:
  BSD-3-Clause; libopus: BSD, kept once in `third_party/opus` at the
  repository root and reached through the `ThirdParty/opus/Sources/COpus`
  symlink).
- [`apple/SuiteCore`](apple/SuiteCore): the Swift package around the
  `suite-ffi` XCFramework: the iOS receiver's playback engine.

## Checks

```bash
cargo test --workspace
```

```bash
scripts/compat-check.sh
```

```bash
scripts/check-targets.sh
```

`compat-check.sh` needs Swift 6; it builds the Swift side from
`apple/mac-audio-bridge` (read-only). iOS builds of `bridge-opus` need full
Xcode. The Swift apps: `swift test` in
`apple/mac-audio-bridge/Packages/BridgeCore`, and `xcodegen generate` plus
`xcodebuild` in `apple/mac-audio-bridge` (see its README).

## License

Licensed under either of Apache License 2.0 or MIT license at your option.
