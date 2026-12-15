#!/bin/sh
# Native Linux or a configured Rust cross target. The archive includes the launcher.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
target=${1:-$(rustc -vV | sed -n 's/^host: //p')}
case "$target" in
    x86_64-unknown-linux-gnu) arch=x64 ;;
    aarch64-unknown-linux-gnu) arch=arm64 ;;
    *) echo "請指定 x86_64-unknown-linux-gnu 或 aarch64-unknown-linux-gnu" >&2; exit 2 ;;
esac
. "$root/scripts/build-env.sh"
dropbridge_build_env "$root" "linux-$arch" "artifacts/recovery/linux-$arch"
if [ -n "${DROPBRIDGE_TOOLS:-}" ]; then
    ccvar=CC_$(echo "$target" | tr '-' '_')
    ldvar=CARGO_TARGET_$(echo "$target" | tr 'a-z-' 'A-Z_')_LINKER
    export "$ccvar=$DROPBRIDGE_TOOLS/zig-cc-linux-$arch"
    export "$ldvar=$DROPBRIDGE_TOOLS/zig-ld-linux-$arch"
fi
profile=${DROPBRIDGE_BUILD_PROFILE:-release}
source_sha=$(python3 "$root/scripts/source_sha.py" --print-only)
dropbridge_run cargo build --locked --features obex-bluez,owly-probe --profile "$profile" --target "$target" -p bridge-daemon
test "$(python3 "$root/scripts/source_sha.py" --print-only)" = "$source_sha"
case "$profile" in dev) dir=debug ;; *) dir=$profile ;; esac
out=$DROPBRIDGE_OUTPUT_DIR
tmp=$(mktemp -d "$TMPDIR/dropbridge-linux.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
package="DropBridge-linux-$arch"
mkdir -p "$tmp/$package/docs" "$tmp/$package/third_party/localsend" "$out"
cp "$CARGO_TARGET_DIR/$target/$dir/bridge-daemon" "$tmp/$package/"
cp platform/linux/start-dropbridge.sh platform/linux/dropbridge.desktop platform/linux/README.md "$tmp/$package/"
cp THIRD_PARTY_NOTICES.md Cargo.lock "$tmp/$package/"
cp docs/upstream-lock.json "$tmp/$package/docs/"
cp -R docs/licenses "$tmp/$package/docs/"
cp third_party/localsend/LICENSE "$tmp/$package/third_party/localsend/"
printf '%s\n' "$source_sha" > "$tmp/$package/SOURCE_TREE_SHA256.txt"
chmod 755 "$tmp/$package/bridge-daemon" "$tmp/$package/start-dropbridge.sh"
COPYFILE_DISABLE=1 dropbridge_run tar -czf "$out/$package.tar.gz" -C "$tmp" "$package"
