#!/bin/sh
# DropBridge Windows x64 delivery: Rust -> PE32+ via Zig Windows GNU linker.
# All build output is on the external SSD. No Microsoft SDK license is accepted.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
. "$ROOT/scripts/build-env.sh"
dropbridge_build_env "$ROOT" windows-x64 artifacts/releases/0.1.0-preview/windows-x64
TOOLS=${DROPBRIDGE_TOOLS:?configure the pinned Windows cross toolchain}
export CC_x86_64_pc_windows_gnu="$TOOLS/zig-cc-windows-x64"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="$TOOLS/zig-ld-windows-x64"
export AR_x86_64_pc_windows_gnu="$TOOLS/mingw-bin/x86_64-w64-mingw32-ar"
export PROTOC="$ROOT/tools/protoc/bin/protoc"
export PATH="$TOOLS/mingw-bin:$PATH"

cd "$ROOT"
source_sha=$(python3 scripts/source_sha.py --print-only)
dropbridge_target x86_64-pc-windows-gnu
dropbridge_run cargo build -p bridge-daemon --locked --target x86_64-pc-windows-gnu

OUT=$DROPBRIDGE_OUTPUT_DIR
mkdir -p "$OUT"
cp "$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/debug/bridge-daemon.exe" "$OUT/bridge-daemon.exe"
chmod +x "$OUT/bridge-daemon.exe"
( cd "$OUT" && shasum -a 256 bridge-daemon.exe > BINARY_SHA256.txt )
file "$OUT/bridge-daemon.exe"
cat "$OUT/BINARY_SHA256.txt"
if [ -d "$TOOLS/lld-shim" ]; then export PATH="$TOOLS/lld-shim:$PATH"; fi
sh "$ROOT/platform/windows/standalone/build.sh" "$OUT/bridge-daemon.exe" "$OUT/DropBridge.exe"
test "$(python3 scripts/source_sha.py --print-only)" = "$source_sha" || { echo "建置期間來源已改變" >&2; exit 1; }
( cd "$OUT" && shasum -a 256 DropBridge.exe > DropBridge.exe.sha256 )
printf '%s\n' "$source_sha" > "$OUT/SOURCE_TREE_SHA256.txt"
