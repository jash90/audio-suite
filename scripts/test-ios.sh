#!/usr/bin/env bash
# Builds both SuiteCore variants (scripts/build-suitecore.sh: the app variant
# is checked for test helpers) and runs the SuiteCore XCTests with
# `xcodebuild test` on an iOS Simulator. The tests render into memory
# buffers; nothing plays through an audio device.
#
#   usage: test-ios.sh
#   SUITECORE_SIMULATOR   simulator UDID to test on (default: an available
#                         iPhone on the newest iOS runtime >= the deployment
#                         target; one is created when none exists)
#   IPHONEOS_DEPLOYMENT_TARGET   default 18.0
#   SUITECORE_XCODE_JOBS  passed to xcodebuild as -jobs (default: xcodebuild's
#                         own, one per core); cargo reads CARGO_BUILD_JOBS
#
# Fails (never skips) without Xcode, the Rust iOS targets or a simulator
# runtime. Build products, logs and the result bundle go to
# $CARGO_TARGET_DIR/suitecore-xcode.
set -euo pipefail
cd "$(dirname "$0")/.."
target="${CARGO_TARGET_DIR:-$PWD/target}"
export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-18.0}"
work="$target/suitecore-xcode"
jobs=()
[[ -n "${SUITECORE_XCODE_JOBS:-}" ]] && jobs=(-jobs "$SUITECORE_XCODE_JOBS")

installed=$(rustup target list --installed)
for rust_target in aarch64-apple-ios aarch64-apple-ios-sim; do
  if ! grep -qx "$rust_target" <<<"$installed"; then
    echo "Rust target $rust_target missing: rustup target add $rust_target" >&2
    exit 1
  fi
done

echo "== SuiteCore app variant"
scripts/build-suitecore.sh app
echo "== SuiteCore testing variant"
scripts/build-suitecore.sh testing

# An available iPhone on the newest iOS runtime between the deployment
# target and the active Xcode's simulator SDK (an image can carry runtimes
# that only a newer Xcode accepts). GitHub's images and local machines carry
# different runtimes and device types, so nothing is hard-coded; with none
# available, one is created from a runtime in that range and a device type
# that runtime supports. Prints the UDID, or nothing.
sdk_version=$(xcrun --sdk iphonesimulator --show-sdk-version)
pick_simulator() {
  python3 -c '
import json, subprocess, sys

def version(text):
    parts = []
    for part in text.replace("-", ".").split("."):
        if not part.isdigit():
            break
        parts.append(int(part))
    return tuple(parts)

low, high = version(sys.argv[1]), version(sys.argv[2])
def usable(v):
    return low <= v and v[:2] <= high[:2]

def simctl(*args):
    return json.loads(subprocess.check_output(["xcrun", "simctl", "list", *args, "--json"]))

runtimes = [r for r in simctl("runtimes", "available")["runtimes"]
            if r.get("platform") == "iOS" and r.get("isAvailable") and usable(version(r["version"]))]
runtimes.sort(key=lambda r: version(r["version"]), reverse=True)
devices = simctl("devices", "available")["devices"]
for runtime in runtimes:
    # By device type, not name: the simulator created below is named
    # "SuiteCore Tests" and must be found again on the next run.
    phones = sorted((d for d in devices.get(runtime["identifier"], [])
                     if d.get("isAvailable") and ".iPhone" in d.get("deviceTypeIdentifier", "")),
                    key=lambda d: d["name"])
    if phones:
        print(phones[-1]["udid"])
        sys.exit(0)
for runtime in runtimes:
    types = [t["identifier"] for t in runtime.get("supportedDeviceTypes", []) if t["name"].startswith("iPhone")]
    if types:
        udid = subprocess.check_output(["xcrun", "simctl", "create", "SuiteCore Tests", types[-1], runtime["identifier"]])
        print(udid.decode().strip())
        sys.exit(0)
' "$IPHONEOS_DEPLOYMENT_TARGET" "$sdk_version"
}

simulator="${SUITECORE_SIMULATOR:-$(pick_simulator)}"
if [[ -z "$simulator" ]]; then
  echo "no iOS Simulator runtime between $IPHONEOS_DEPLOYMENT_TARGET and the SDK $sdk_version (xcodebuild -downloadPlatform iOS)" >&2
  exit 1
fi
echo "== simulator $simulator (iOS SDK $sdk_version)"

echo "== xcodebuild build, app variant (generic iOS device)"
mkdir -p "$work"
if ! (cd apple/SuiteCore && env -u SUITECORE_VARIANT xcodebuild build -scheme SuiteCore ${jobs[@]+"${jobs[@]}"} \
    -destination "generic/platform=iOS" -derivedDataPath "$work/DerivedData-app" >"$work/build-app.log" 2>&1); then
  echo "app variant build failed; full log: $work/build-app.log" >&2
  tail -30 "$work/build-app.log" >&2
  exit 1
fi
# It must have linked the app XCFramework, never the testing one.
if ! grep -q "Artifacts/app/SuiteFFI.xcframework" "$work/build-app.log" \
    || grep -q "Artifacts/testing" "$work/build-app.log"; then
  echo "app variant build did not use Artifacts/app only; full log: $work/build-app.log" >&2
  exit 1
fi
echo "   ok"

echo "== xcodebuild test (iOS Simulator)"
rm -rf "$work/result.xcresult"
mkdir -p "$work"
log="$work/test.log"
status=0
(
  cd apple/SuiteCore
  # The scheme is the package scheme "SuiteCore" (xcodebuild -list), not a
  # per-product one: the testing variant vends the product SuiteCoreTesting
  # but no scheme of that name exists.
  SUITECORE_VARIANT=testing xcodebuild test \
    -scheme SuiteCore ${jobs[@]+"${jobs[@]}"} \
    -destination "platform=iOS Simulator,id=$simulator" \
    -derivedDataPath "$work/DerivedData" \
    -resultBundlePath "$work/result.xcresult" \
    -parallel-testing-enabled NO \
    -skipPackagePluginValidation
) >"$log" 2>&1 || status=$?

grep -E "^Test Case .* (passed|failed)|error:|XCTAssert|render path:|Executed [0-9]+ test" "$log" | sed "s|$PWD/||" || true
if [[ $status != 0 ]]; then
  echo "xcodebuild test failed ($status); full log: $log" >&2
  tail -30 "$log" >&2
  exit "$status"
fi
if ! grep -qE "Executed [1-9][0-9]* tests?, with 0 failures" "$log"; then
  echo "no tests ran; full log: $log" >&2
  exit 1
fi
echo "SuiteCore iOS tests OK"
