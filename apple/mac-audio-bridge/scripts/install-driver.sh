#!/bin/bash
# Installs the MacAudioBridge HAL driver — the virtual output device
# "iPhone (Mac Audio Bridge)" that the sender streams from, plus the virtual
# microphone "iPhone Mic (Mac Audio Bridge)" and its hidden feeder device.
#
# Usage: ./scripts/install-driver.sh
#
# For developers working from a checkout. Users install and update the
# driver from the Audio Suite tray app, which carries a Release build.
#
# Builds the Driver scheme (Debug) if the bundle is not built yet, replaces any
# previously installed driver, and reloads coreaudiod. The sudo prompts are for
# the copy into /Library/Audio/Plug-Ins/HAL/ and the coreaudiod reload.
# (`sudo launchctl kickstart -k system/com.apple.audio.coreaudiod` is blocked by
# SIP on this machine, so the reload uses `sudo killall coreaudiod`.)
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"

if [ -d "$SCRIPT_DIR/MacAudioBridge.driver" ]; then
    # A driver bundle copied next to this script.
    DRIVER="$SCRIPT_DIR/MacAudioBridge.driver"
else
    cd "$SCRIPT_DIR/.."
    DRIVER="build/dd/Build/Products/Debug/MacAudioBridge.driver"
fi

if [ ! -d "$DRIVER" ]; then
    echo "==> Driver bundle not found, building (Driver scheme, Debug)..."
    SUITECORE_VARIANT=none xcodebuild -project MacAudioBridge.xcodeproj -scheme Driver -configuration Debug -derivedDataPath build/dd -allowProvisioningUpdates build
fi

echo "==> Replacing /Library/Audio/Plug-Ins/HAL/MacAudioBridge.driver (sudo)..."
sudo rm -rf /Library/Audio/Plug-Ins/HAL/MacAudioBridge.driver
sudo cp -R "$DRIVER" /Library/Audio/Plug-Ins/HAL/

echo "==> Reloading coreaudiod (sudo killall; it restarts on its own)..."
sudo killall coreaudiod

echo ""
echo "Installed. Check that it loaded:"
echo "  system_profiler SPAudioDataType | grep -A3 \"Mac Audio Bridge\""
echo "Then pick \"iPhone (Mac Audio Bridge)\" as the output device in"
echo "System Settings -> Sound (or the menu-bar volume menu) — it can take a"
echo "few seconds to appear after the reload. Audio Suite streams it once you"
echo "pick it under \"Send from\" and start sending (or pick this Mac on the iPhone)."
echo ""
echo "The microphone \"iPhone Mic (Mac Audio Bridge)\" is listed as an input."
echo "Self-test (from the repo): swift scripts/mic-loopback-check.swift"
