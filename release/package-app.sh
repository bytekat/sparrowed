#!/bin/sh
# Assemble Sparrowed.app (menu-bar app) from a built binary.
#   release/package-app.sh <sparrowed-app binary> <version> <out dir>
set -eu
bin=${1:?app binary}
version=${2:?version}
out=${3:?out dir}
app="$out/Sparrowed.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
install -m 0755 "$bin" "$app/Contents/MacOS/Sparrowed"
here=$(cd "$(dirname "$0")/.." && pwd)
cp "$here/app/src-tauri/icons/icon.png" "$app/Contents/Resources/icon.png"
cp "$here/app/src-tauri/icons/AppIcon.icns" "$app/Contents/Resources/AppIcon.icns"
# One source for the bundle id: the Tauri runtime reads the same value.
bundle_id=$(/usr/bin/plutil -extract identifier raw -o - "$here/app/src-tauri/tauri.conf.json")
[ -n "$bundle_id" ] || { echo "no identifier in tauri.conf.json" >&2; exit 1; }
cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleName</key><string>Sparrowed</string>
	<key>CFBundleDisplayName</key><string>Sparrowed</string>
	<key>CFBundleIdentifier</key><string>$bundle_id</string>
	<key>CFBundleVersion</key><string>$version</string>
	<key>CFBundleShortVersionString</key><string>$version</string>
	<key>CFBundleExecutable</key><string>Sparrowed</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleIconFile</key><string>AppIcon</string>
	<key>LSMinimumSystemVersion</key><string>14.0</string>
	<key>LSUIElement</key><true/>
	<key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
codesign -s - --force "$app" >/dev/null 2>&1
echo "$app"
