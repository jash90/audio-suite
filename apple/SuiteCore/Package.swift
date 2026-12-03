// swift-tools-version:6.0
// SuiteCore: the Rust receiver engine (crates/suite-ffi) for the iOS app.
//
// The package vends the UniFFI-generated Swift bindings plus the
// `SuiteFFI.xcframework` static library as one module, so the app writes
// `import SuiteCore`. `SuiteCore` also re-exports `SuiteFFIRender`, the C
// realtime entry point `suite_ffi_render` for the audio callback.
//
// Neither the XCFramework nor the generated Swift is committed: both come
// from the Rust build and must match each other (UniFFI checks the API
// checksums at the first call). Build them before opening the package:
//
//     scripts/build-suitecore.sh            # the app variant
//     scripts/build-suitecore.sh testing    # adds the test helpers
//
// Two variants, never mixed:
// - `app` (the default): what an app links. It has no test helpers.
// - `testing`: built with the `test-support` feature (`FakeMac`,
//   `startTestTone`) and the only variant with the `SuiteCoreTests` target.
//   Selected only with `SUITECORE_VARIANT=testing` in the environment of
//   `xcodebuild` / `swift`, as scripts/test-ios.sh does. It vends the
//   product `SuiteCoreTesting` and NOT `SuiteCore`, so an app that depends
//   on `SuiteCore` fails to resolve (product not found) if the variable
//   leaks into its build, instead of silently linking the test helpers.
//
// iOS only: the XCFramework has device and Apple-silicon simulator slices,
// no macOS slice, so `swift build` on the Mac itself does not link.
//
// A third value, `SUITECORE_VARIANT=none`, is for builds that do not need
// SuiteCore at all. The iOS receiver app depends on this package, and the
// Xcode project (apple/mac-audio-bridge) also holds the macOS Sender and
// Driver, whose build scripts set it: the package then vends a stand-in
// `SuiteCore` whose only source is an `#error`, so the project resolves
// without the XCFramework and only a target that imports SuiteCore fails.
// An environment variable, not a check for the built files: SwiftPM caches
// the evaluated manifest, keyed on the environment but not on other files.

import Foundation
import PackageDescription

let requested = Context.environment["SUITECORE_VARIANT"]
let variant = requested == "testing" ? "testing" : "app"
let standIn = requested == "none"

var targets: [Target] = !standIn
    ? [
        .binaryTarget(name: "SuiteFFI", path: "Artifacts/\(variant)/SuiteFFI.xcframework"),
        .target(
            name: "SuiteCore",
            dependencies: ["SuiteFFI"],
            path: "Sources/SuiteCore",
            sources: ["SuiteCore.swift", "Generated/\(variant)"]
        ),
    ]
    : [.target(name: "SuiteCore", path: "Sources/NotBuilt")]
if variant == "testing", !standIn {
    targets.append(
        .testTarget(
            name: "SuiteCoreTests",
            dependencies: ["SuiteCore"],
            path: "Tests/SuiteCoreTests"
        )
    )
}

// The product name is what an app depends on, so it differs per variant.
let productName = variant == "testing" ? "SuiteCoreTesting" : "SuiteCore"

let package = Package(
    name: "SuiteCore",
    platforms: [.iOS(.v18)],
    products: [
        .library(name: productName, targets: ["SuiteCore"]),
    ],
    targets: targets
)
