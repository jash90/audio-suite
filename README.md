# audio-suite

A Rust core for one cross-platform tool that combines Mac Audio Bridge, BT
Audio Idle Disconnect, per-app audio control and Bluetooth peripheral
handoff (both clean-room), for macOS, Windows, Linux, iOS and Android.

- [docs/feature-matrix.md](docs/feature-matrix.md): every feature × 5 platforms
- [docs/architecture.md](docs/architecture.md): crates, boundary, UI choice, build, milestones
- [docs/protocol.md](docs/protocol.md): wire format and control protocol (compatible with Swift BridgeCore)

## Crates

- `crates/bridge-core`: wire format v6, redundancy packer, jitter buffer, SPSC ring (pure Rust)
- `crates/bridge-opus`: vendored libopus 1.5.2 (`third_party/opus`, BSD licence in its COPYING)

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

`compat-check.sh` needs `../mac-audio-bridge` (read-only) and Swift 6. iOS
builds of `bridge-opus` need full Xcode.

## License

Licensed under either of Apache License 2.0 or MIT license at your option.
