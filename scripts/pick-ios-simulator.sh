#!/usr/bin/env bash
# Prints the UDID of an iOS Simulator to test on (used by test-ios.sh and
# the CI's Receiver tests), or nothing.
#
# An available iPhone on the newest iOS runtime between the deployment
# target and the active Xcode's simulator SDK (an image can carry runtimes
# that only a newer Xcode accepts). GitHub's images and local machines carry
# different runtimes and device types, so nothing is hard-coded; with none
# available, one is created from a runtime in that range and a device type
# that runtime supports.
#
#   IPHONEOS_DEPLOYMENT_TARGET   default 18.0
set -euo pipefail
IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-18.0}"
sdk_version=$(xcrun --sdk iphonesimulator --show-sdk-version)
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
