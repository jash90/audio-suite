#!/usr/bin/env bash
# Regenerates the iOS Receiver's AppIcon asset catalog from scripts/icons/render-icon.swift.
# (The macOS variant of the icon belonged to the retired Swift Sender app.)
set -euo pipefail
cd "$(dirname "$0")/../.."
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

swift scripts/icons/render-icon.swift "$tmp/ios.png"

catalog="Apps/Receiver-iOS/Assets.xcassets"
ios_set="$catalog/AppIcon.appiconset"
mkdir -p "$ios_set"
printf '{\n  "info" : { "author" : "xcode", "version" : 1 }\n}\n' > "$catalog/Contents.json"

cp "$tmp/ios.png" "$ios_set/icon-1024.png"
cat > "$ios_set/Contents.json" <<'JSON'
{
  "images" : [
    { "filename" : "icon-1024.png", "idiom" : "universal", "platform" : "ios", "size" : "1024x1024" }
  ],
  "info" : { "author" : "xcode", "version" : 1 }
}
JSON

echo "App icon generated."
