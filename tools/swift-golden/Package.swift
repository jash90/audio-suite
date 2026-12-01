// swift-tools-version: 6.0
// Generates the Swift-side reference data for the Rust compatibility tests
// (crates/bridge-core/tests/fixtures/swift_golden.json) and verifies that the
// Swift BridgeCore decodes datagrams encoded by Rust. Reads the sibling
// mac-audio-bridge checkout (or the one named by MAC_AUDIO_BRIDGE, which
// scripts/compat-check.sh sets for git worktrees); never writes into it.
import PackageDescription

let bridgeCheckout = Context.environment["MAC_AUDIO_BRIDGE"] ?? "../../../mac-audio-bridge"

let package = Package(
    name: "SwiftGolden",
    platforms: [.macOS("15.0")],
    dependencies: [
        .package(path: bridgeCheckout + "/Packages/BridgeCore"),
    ],
    targets: [
        .executableTarget(
            name: "SwiftGolden",
            dependencies: [.product(name: "BridgeCore", package: "BridgeCore")]
        ),
    ]
)
