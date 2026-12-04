# Mac Audio Bridge (Swift and C++ side)

The iOS receiver app, the macOS HAL driver and the `BridgeCore` Swift package.
The Mac sender is the Rust sender in the tray app (`apps/desktop` at the
repository root); the Swift macOS Sender app that used to live here was
retired in M5 ([parity report](../../docs/reports/m5-sender-parity.md)).

- `Apps/Receiver-iOS`: the iPhone app. It plays a Mac's stream to the
  headphones paired with the phone, and moves Bluetooth headphones between
  the Mac and the phone (Settings › Devices › Bluetooth Devices; the
  phone handoff of [docs/phone-handoff.md](../../docs/phone-handoff.md),
  its Rust client behind `Handoff/RustHandoffClient.swift`).
- `Driver`: the HAL driver (C++ on libASPL). It publishes "iPhone (Mac Audio
  Bridge)" as a null output sink (the sender captures what plays there), and
  the "iPhone Mic (Mac Audio Bridge)" input with its hidden feeder device.
  See [docs/virtual-device.md](docs/virtual-device.md).
- `ThirdParty/mediaremote-adapter`: ungive/mediaremote-adapter (BSD-3-Clause),
  built by the `MediaRemoteAdapter` target. The tray app runs it for Now
  Playing.
- `ThirdParty/opus`: the Swift package for libopus 1.5.2 that `BridgeCore`
  links. Its `Sources/COpus` is a symlink to `third_party/opus` at the
  repository root, the one copy, which `crates/bridge-opus` builds for the
  Rust side too (`vendor.sh` here re-creates that tree).
- `Packages/BridgeCore`: the Swift wire format, used by the Receiver. The Rust
  crates are golden-tested against it (`scripts/compat-check.sh` at the
  repository root).

## Generate and build

```bash
xcodegen generate
xcodebuild -project MacAudioBridge.xcodeproj -scheme Receiver -destination 'generic/platform=iOS' build
SUITECORE_VARIANT=none xcodebuild -project MacAudioBridge.xcodeproj -scheme Driver -destination 'generic/platform=macOS' build
SUITECORE_VARIANT=none xcodebuild -project MacAudioBridge.xcodeproj -scheme MediaRemoteAdapter -destination 'generic/platform=macOS' build
cd Packages/BridgeCore && swift test
```

The receiver plays through the Rust engine (`apple/SuiteCore`). Build its
XCFramework first, from the repository root: `scripts/build-suitecore.sh`. The
driver and the adapter do not need it: `SUITECORE_VARIANT=none` resolves a
stand-in package. See [docs/rust-engine.md](docs/rust-engine.md).

`scripts/release-macos-tray.sh` (repository root) builds the driver and the
adapter in Release and puts them into "Audio Suite.app".

## Installing the driver

Users install, update or remove it from the tray app: its Send tab shows the
driver state and asks for an administrator password (the standard macOS
prompt). The bundled driver is installed when none is installed or the
installed one is older (`MARKETING_VERSION` / `CURRENT_PROJECT_VERSION` of the
`Driver` target in `project.yml`: bump them whenever the driver changes); a
newer installed driver is never downgraded.

From a checkout (developers; sudo, builds the Driver scheme if needed):

```bash
./scripts/install-driver.sh
./scripts/uninstall-driver.sh
./scripts/test-driver.sh      # host unit tests of the realtime helpers
./scripts/check-driver.sh     # loads a built bundle in-process, no install
```
