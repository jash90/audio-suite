// swift-tools-version: 6.0
// Generates the Swift-side reference data for the Rust compatibility tests
// (crates/bridge-core/tests/fixtures/swift_golden.json) and verifies that the
// Swift BridgeCore decodes datagrams encoded by Rust. Reads the in-repo
// Swift package at apple/mac-audio-bridge/Packages/BridgeCore; never writes
// into it.
import PackageDescription

let package = Package(
    name: "SwiftGolden",
    platforms: [.macOS("15.0")],
    dependencies: [
        .package(path: "../../apple/mac-audio-bridge/Packages/BridgeCore"),
    ],
    targets: [
        .executableTarget(
            name: "SwiftGolden",
            dependencies: [.product(name: "BridgeCore", package: "BridgeCore")]
        ),
    ]
)
