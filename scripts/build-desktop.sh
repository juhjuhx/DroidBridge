#!/bin/sh
# Build and package a desktop binary for the actual host architecture.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
case "$(uname -s)" in
  Darwin) OS=macos ;;
  Linux) OS=linux ;;
  *) echo "unsupported host" >&2; exit 1 ;;
esac
case "$(uname -m)" in
  arm64|aarch64) ARCH=arm64 ;;
  x86_64|x86-64) ARCH=x64 ;;
  *) echo "unsupported architecture" >&2; exit 1 ;;
esac
. "$ROOT/scripts/build-env.sh"
dropbridge_build_env "$ROOT" "$OS-$ARCH" "artifacts/releases/0.1.0-preview/$OS-$ARCH"
dropbridge_run cargo build -p bridge-daemon --release --locked
D=$DROPBRIDGE_OUTPUT_DIR
mkdir -p "$D"
cp "$CARGO_TARGET_DIR/release/bridge-daemon" "$D/"
if [ "$OS" = linux ]; then
  cp platform/linux/start-dropbridge.sh platform/linux/dropbridge.desktop "$D/"
fi
shasum -a 256 "$D/bridge-daemon" > "$D/BINARY_SHA256.txt"
echo "packaged: $D/bridge-daemon"
