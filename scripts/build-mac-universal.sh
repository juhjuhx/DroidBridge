#!/bin/sh
# Assemble the ad-hoc signed macOS Universal app from arch-specific daemons.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
. "$ROOT/scripts/build-env.sh"
dropbridge_build_env "$ROOT" macos-universal artifacts/user-delivery
TARGET=$CARGO_TARGET_DIR
PROFILE=${DROPBRIDGE_BUILD_PROFILE:-release}
ARM_DAEMON=${DROPBRIDGE_ARM_DAEMON:-"$TARGET/aarch64-apple-darwin/$PROFILE/bridge-daemon"}
OUT=$DROPBRIDGE_OUTPUT_DIR
mkdir -p "$OUT"
T=$(mktemp -d "$TMPDIR/dropbridge-mac-universal.XXXXXX")
trap 'rm -rf "$T"' EXIT
APP="$T/DropBridge.app"
C="$APP/Contents"

mkdir -p "$C/MacOS" "$C/Resources"

lipo -create \
  "$ARM_DAEMON" \
  "$TARGET/x86_64-apple-darwin/$PROFILE/bridge-daemon" \
  -output "$C/MacOS/bridge-daemon"
chmod +x "$C/MacOS/bridge-daemon"

dropbridge_run /usr/bin/swiftc -O -target arm64-apple-macos11 \
  "$ROOT/platform/macos/ShareHelper.swift" -o "$T/helper-arm64"
dropbridge_run /usr/bin/swiftc -O -target x86_64-apple-macos11 \
  "$ROOT/platform/macos/ShareHelper.swift" -o "$T/helper-x64"
lipo -create "$T/helper-arm64" "$T/helper-x64" -output "$C/Resources/DropBridgeShareHelper"
chmod +x "$C/Resources/DropBridgeShareHelper"

cp "$ROOT/platform/macos/DropBridge.app/Contents/Info.plist" "$C/Info.plist"
cp "$ROOT/platform/macos/DropBridge.icns" "$C/Resources/DropBridge.icns"
cp "$ROOT/platform/macos/DropBridge.app/Contents/MacOS/launch" "$C/MacOS/launch"
chmod +x "$C/MacOS/launch"

/usr/bin/codesign --force --deep --sign - "$APP"
/usr/bin/codesign --verify --deep --strict "$APP"

dropbridge_run /usr/bin/ditto -c -k --keepParent "$APP" "$T/DropBridge-macOS-Universal.zip"
mv "$T/DropBridge-macOS-Universal.zip" "$OUT/"
( cd "$OUT" && shasum -a 256 DropBridge-macOS-Universal.zip > DropBridge-macOS-Universal.zip.sha256 )
file "$C/MacOS/bridge-daemon"
echo "macOS Universal ZIP: $OUT/DropBridge-macOS-Universal.zip"
