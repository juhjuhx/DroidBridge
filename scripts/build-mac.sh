#!/bin/sh
# Builds the self-contained macOS arm64 app with embedded binary and the
# public-API system share helper. No repository-relative runtime paths.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
ARCH=$(uname -m)
case "$ARCH" in
  arm64|aarch64) PLATFORM=macos-arm64 ;;
  x86_64|x86-64) PLATFORM=macos-x64 ;;
  *) echo "unsupported architecture: $ARCH" >&2; exit 1 ;;
esac
. "$ROOT/scripts/build-env.sh"
dropbridge_build_env "$ROOT" "$PLATFORM" "artifacts/releases/0.1.0-preview/$PLATFORM"
PROFILE=${DROPBRIDGE_BUILD_PROFILE:-release}
case "$PROFILE" in
  release) dropbridge_run cargo build -p bridge-daemon --release --locked ;;
  debug) dropbridge_run cargo build -p bridge-daemon --locked ;;
  *) echo "unsupported Cargo profile: $PROFILE" >&2; exit 1 ;;
esac
OUT=$DROPBRIDGE_OUTPUT_DIR
D="$OUT/DropBridge.app/Contents"
mkdir -p "$D/MacOS" "$D/Resources"
cp "$CARGO_TARGET_DIR/$PROFILE/bridge-daemon" "$D/MacOS/bridge-daemon"
cp platform/macos/DropBridge.app/Contents/Info.plist "$D/Info.plist"
cp platform/macos/ShareHelper.swift "$D/Resources/"
cp platform/macos/DropBridge.icns "$D/Resources/DropBridge.icns"
dropbridge_run swiftc -O "$D/Resources/ShareHelper.swift" -o "$D/Resources/DropBridgeShareHelper"
rm -f "$D/Resources/ShareHelper.swift"
# Single canonical launcher source; no post-build editing required.
cp "$ROOT/platform/macos/DropBridge.app/Contents/MacOS/launch" "$D/MacOS/launch"
chmod +x "$D/MacOS/launch"
(cd "$OUT" && shasum -a 256 DropBridge.app/Contents/MacOS/bridge-daemon > BINARY_SHA256.txt)
echo "macOS app built: $D"
