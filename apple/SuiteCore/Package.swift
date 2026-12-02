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

import Foundation
import PackageDescription

let variant = Context.environment["SUITECORE_VARIANT"] == "testing" ? "testing" : "app"

var targets: [Target] = [
    .binaryTarget(
        name: "SuiteFFI",
        path: "Artifacts/\(variant)/SuiteFFI.xcframework"
    ),
    .target(
        name: "SuiteCore",
        dependencies: ["SuiteFFI"],
        path: "Sources/SuiteCore",
        sources: ["SuiteCore.swift", "Generated/\(variant)"]
    ),
]
if variant == "testing" {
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
