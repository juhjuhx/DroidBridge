#!/bin/sh
# Stage the Rust slice, XCFramework, and unsigned application independently.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
. "$ROOT/scripts/build-env.sh"
dropbridge_build_env "$ROOT" ios artifacts/recovery/ios
MODE=${1:-auto}
STAGE=${2:-app}
case "$MODE" in auto|device|simulator|both) ;; *) echo "usage: $0 [auto|device|simulator|both] [lib|framework|app]" >&2; exit 2;; esac
case "$STAGE" in lib|framework|app) ;; *) echo "invalid stage: $STAGE" >&2; exit 2;; esac
# Keep rustc, cc-rs assembly and the generated Xcode project on one minimum.
IPHONEOS_DEPLOYMENT_TARGET=$(awk -F '"' '/^    iOS: / {print $2}' platform/ios/project.yml)
[ "$IPHONEOS_DEPLOYMENT_TARGET" = 16.0 ] || { echo 'Expected iOS 16.0' >&2; exit 1; }
export IPHONEOS_DEPLOYMENT_TARGET
SDKS=''
for sdk in iphoneos iphonesimulator; do
  case "$MODE/$sdk" in device/iphonesimulator|simulator/iphoneos) continue;; esac
  if xcrun --sdk "$sdk" --show-sdk-path >/dev/null 2>&1; then
    SDKS="$SDKS $sdk"
  elif [ "$MODE" != auto ]; then
    echo "缺少 $sdk SDK；請選用完整 Xcode。" >&2; exit 1
  fi
done
[ -n "$SDKS" ] || { echo '找不到 iPhoneOS 或 iPhoneSimulator SDK。' >&2; exit 1; }
BUILD=$DROPBRIDGE_IOS_BUILD
OUT=$DROPBRIDGE_OUTPUT_DIR
SIMULATOR_ARCH=$(uname -m)
mkdir -p "$BUILD" "$OUT"
digest=$(python3 scripts/source_sha.py --print-only)
set --
for sdk in $SDKS; do
  case "$sdk" in
    iphoneos) target=aarch64-apple-ios;;
    iphonesimulator) case "$SIMULATOR_ARCH" in arm64) target=aarch64-apple-ios-sim;; x86_64) target=x86_64-apple-ios;; *) exit 2;; esac;;
  esac
  dropbridge_target "$target"
  sdk_path=$(xcrun --sdk "$sdk" --show-sdk-path)
  minimum=$(rustc --target "$target" --print deployment-target)
  echo "$target $minimum SDKROOT=$sdk_path"
  [ "$minimum" = "IPHONEOS_DEPLOYMENT_TARGET=$IPHONEOS_DEPLOYMENT_TARGET" ] || exit 1
  SDKROOT="$sdk_path" dropbridge_run cargo build -p dropbridge-mobile --lib --release --locked --target "$target"
  slice="$OUT/$target"
  mkdir -p "$slice"
  cp "$CARGO_TARGET_DIR/$target/release/libdropbridge_mobile.a" "$slice/"
  (cd "$slice" && shasum -a 256 libdropbridge_mobile.a > SHA256SUMS.txt)
  echo "$digest" > "$slice/SOURCE_TREE_SHA256.txt"
  set -- "$@" -library "$slice/libdropbridge_mobile.a" -headers "$ROOT/platform/ios/DropBridge/include"
done
[ "$STAGE" != lib ] || exit 0
scratch=$(mktemp -d "$BUILD/build.XXXXXX"); trap 'rm -rf "$scratch"' EXIT
dropbridge_run xcodebuild -create-xcframework "$@" -output "$scratch/DropBridge.xcframework"
rm -rf "$BUILD/DropBridge.xcframework"
mv "$scratch/DropBridge.xcframework" "$BUILD/"
dropbridge_run ditto -c -k --keepParent "$BUILD/DropBridge.xcframework" "$OUT/DropBridge.xcframework.zip"
[ "$STAGE" != framework ] || exit 0
command -v xcodegen >/dev/null || { echo 'XCFramework 已完成；組建 App 需要 xcodegen。' >&2; exit 1; }
project="$scratch/project"
mkdir -p "$project"
ditto "$ROOT/platform/ios/DropBridge" "$project/DropBridge"
cp "$ROOT/platform/ios/project.yml" "$ROOT/platform/ios/Info.plist" "$project/"
ln -s "$BUILD/DropBridge.xcframework" "$project/DropBridge.xcframework"
cd "$project"
xcodegen generate
for sdk in $SDKS; do
  case "$sdk" in
    iphoneos) dest=iOS; arch=arm64; config=Release;;
    iphonesimulator) dest='iOS Simulator'; arch=$SIMULATOR_ARCH; config=Debug;;
  esac
  dropbridge_run xcodebuild -project DropBridge.xcodeproj -scheme DropBridge -derivedDataPath "$DROPBRIDGE_IOS_DERIVED_DATA" \
    -destination "generic/platform=$dest" -sdk "$sdk" -configuration "$config" "ARCHS=$arch" CODE_SIGNING_ALLOWED=NO build
  app="$DROPBRIDGE_IOS_DERIVED_DATA/Build/Products/$config-$sdk/DropBridge.app"
  test -x "$app/DropBridge"
  file "$app/DropBridge"
  dropbridge_run ditto -c -k --keepParent "$app" "$OUT/DropBridge-$sdk-unsigned.app.zip"
  if [ "$sdk" = iphoneos ]; then
    mkdir -p "$scratch/ipa/Payload"
    ditto "$app" "$scratch/ipa/Payload/DropBridge.app"
    dropbridge_run ditto -c -k "$scratch/ipa" "$OUT/DropBridge-iphoneos-unsigned.ipa"
  fi
done
