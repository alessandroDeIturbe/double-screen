#!/bin/sh
# Builds dist/Double Screen.app and dist/double-screen-macos.zip. Run from the repo root on a Mac.
set -e
cargo build --release
VER=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
APP="dist/Double Screen.app"
rm -rf dist
mkdir -p "$APP/Contents/MacOS"
cp target/release/double-screen "$APP/Contents/MacOS/double-screen"
mkdir -p "$APP/Contents/Resources"
cp assets/icon.icns "$APP/Contents/Resources/icon.icns"
cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Double Screen</string>
  <key>CFBundleDisplayName</key><string>Double Screen</string>
  <key>CFBundleIdentifier</key><string>app.double-screen</string>
  <key>CFBundleExecutable</key><string>double-screen</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>$VER</string>
  <key>CFBundleShortVersionString</key><string>$VER</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
EOF
# ad-hoc signature: enough to run on this Mac; other Macs need right click > Open the first time
codesign --force --deep --sign - "$APP"
ditto -c -k --keepParent "$APP" dist/double-screen-macos.zip
echo "$APP"
