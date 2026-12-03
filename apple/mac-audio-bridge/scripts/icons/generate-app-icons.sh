#!/usr/bin/env bash
# Regenerates the iOS Receiver's AppIcon asset catalog from scripts/icons/render-icon.swift.
# (The macOS variant of the icon belonged to the retired Swift Sender app.)
set -euo pipefail
cd "$(dirname "$0")/../.."
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

swift scripts/icons/render-icon.swift ios "$tmp/ios.png"

ios_set="Apps/Receiver-iOS/Assets.xcassets/AppIcon.appiconset"
mkdir -p "$ios_set"
for catalog in Apps/Receiver-iOS/Assets.xcassets; do
  printf '{\n  "info" : { "author" : "xcode", "version" : 1 }\n}\n' > "$catalog/Contents.json"
done

cp "$tmp/ios.png" "$ios_set/icon-1024.png"
cat > "$ios_set/Contents.json" <<'JSON'
{
  "images" : [
    { "filename" : "icon-1024.png", "idiom" : "universal", "platform" : "ios", "size" : "1024x1024" }
  ],
  "info" : { "author" : "xcode", "version" : 1 }
}
JSON

echo "App icons generated."
