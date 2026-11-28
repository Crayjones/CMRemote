#!/bin/sh
# Wraps the built binary in "build/gpui/CMRemote GPUI.app" so it can be started
# in the background with `open -g` (tools/parity/capture.py) and shows the
# CMRemote icon. Usage: gpui/bundle.sh [debug|release]
# CMR_BUNDLE_BIN and CMR_BUNDLE_APP override the binary and the bundle path
# (tools/parity/bench.py bundles its release builds separately).
set -e
ROOT=$(cd "$(dirname "$0")/.." && pwd)
PROFILE=${1:-debug}
APP=${CMR_BUNDLE_APP:-"$ROOT/build/gpui/CMRemote GPUI.app"}
BIN=${CMR_BUNDLE_BIN:-"$ROOT/build/gpui/target/$PROFILE/cmremote-gpui"}
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/cmremote-gpui"
ICON=$(ls "$ROOT"/app/assets/branding/*.icns 2>/dev/null | head -1)
[ -n "$ICON" ] && cp "$ICON" "$APP/Contents/Resources/cmremote.icns"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleExecutable</key><string>cmremote-gpui</string>
  <key>CFBundleIdentifier</key><string>io.github.crayjones.cmremote.gpui</string>
  <key>CFBundleName</key><string>CMRemote</string>
  <key>CFBundleDisplayName</key><string>CMRemote</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.2.3</string>
  <key>CFBundleIconFile</key><string>cmremote</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSMinimumSystemVersion</key><string>14.4</string>
</dict></plist>
PLIST
codesign -f -s - "$APP" >/dev/null 2>&1 || true
echo "$APP"
