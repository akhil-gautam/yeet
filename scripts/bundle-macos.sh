#!/bin/bash
# Build yeet.app: release build + icon + Info.plist (.yeet files open in the app) + ad-hoc signature.
# Usage: scripts/bundle-macos.sh            → target/release/yeet.app
#        scripts/bundle-macos.sh --install  → also installs it in /Applications (~/Applications if not writable)
set -euo pipefail
cd "$(dirname "$0")/.."

cargo build --release -p yeet-gui

APP=target/release/yeet.app
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/yeet-gui "$APP/Contents/MacOS/yeet"

# Icon: gui/assets/icon.png (1024px, regenerate with `cargo run --release -p yeet-gui --example icon -- gui/assets/icon.png`)
ICONSET=$(mktemp -d)/yeet.iconset
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z $s $s gui/assets/icon.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) gui/assets/icon.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/yeet.icns"

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' gui/Cargo.toml | head -1)
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>yeet</string>
  <key>CFBundleDisplayName</key><string>yeet</string>
  <key>CFBundleIdentifier</key><string>local.yeet.app</string>
  <key>CFBundleExecutable</key><string>yeet</string>
  <key>CFBundleIconFile</key><string>yeet</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key><string>yeet archive</string>
      <key>CFBundleTypeRole</key><string>Viewer</string>
      <key>LSHandlerRank</key><string>Owner</string>
      <key>CFBundleTypeIconFile</key><string>yeet</string>
      <key>LSItemContentTypes</key><array><string>local.yeet.archive</string></array>
    </dict>
    <dict>
      <key>CFBundleTypeName</key><string>Zip archive</string>
      <key>CFBundleTypeRole</key><string>Viewer</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>LSItemContentTypes</key><array><string>public.zip-archive</string></array>
    </dict>
  </array>
  <key>UTExportedTypeDeclarations</key>
  <array>
    <dict>
      <key>UTTypeIdentifier</key><string>local.yeet.archive</string>
      <key>UTTypeDescription</key><string>yeet archive</string>
      <key>UTTypeIconFile</key><string>yeet</string>
      <key>UTTypeConformsTo</key><array><string>public.data</string><string>public.archive</string></array>
      <key>UTTypeTagSpecification</key>
      <dict><key>public.filename-extension</key><array><string>yeet</string></array></dict>
    </dict>
  </array>
</dict>
</plist>
PLIST

codesign --force --sign - "$APP" >/dev/null 2>&1 || echo "warning: ad-hoc signing failed (the app still runs locally)"
echo "built $APP ($(du -sh "$APP" | cut -f1))"

if [[ "${1:-}" == "--install" ]]; then
  DEST=/Applications
  [[ -w "$DEST" ]] || { DEST=~/Applications; mkdir -p "$DEST"; }
  rm -rf "$DEST/yeet.app"
  cp -R "$APP" "$DEST/"
  /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$DEST/yeet.app"
  echo "installed $DEST/yeet.app"
fi
