#!/bin/sh
# Build one Android ABI with native Rust JNI and package the APK.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
. "$ROOT/scripts/build-env.sh"
dropbridge_build_env "$ROOT" android artifacts/releases/0.1.0-preview/android
: "${ANDROID_HOME:?set ANDROID_HOME to your Android SDK}"
: "${ANDROID_NDK_HOME:?set ANDROID_NDK_HOME to the NDK root}"
: "${JAVA_HOME:?set JAVA_HOME to JDK 17}"
export PATH="$JAVA_HOME/bin:$PATH"

ABI=${1:-arm64-v8a}
MODE=${2:-app}
case "$ABI/$MODE" in
  arm64-v8a/app|arm64-v8a/rc) target=aarch64-linux-android; arch=arm64; machine='ARM aarch64';;
  x86_64/app|x86_64/upgrade-pair) target=x86_64-linux-android; arch=x64; machine='x86-64';;
  *) echo 'usage: build-android.sh [arm64-v8a|x86_64] [app|upgrade-pair]' >&2; exit 2;;
esac
export DROPBRIDGE_ANDROID_ABI=$ABI
dropbridge_target "$target"
command -v cargo-ndk >/dev/null 2>&1 || { echo "需要已安裝的 cargo-ndk" >&2; exit 1; }

JNI=$DROPBRIDGE_ANDROID_JNI
mkdir -p "$JNI/$ABI"
cd "$ROOT"
dropbridge_run cargo ndk -t "$ABI" --platform 26 -o "$JNI" \
  build -p dropbridge-mobile --release --features android-jni --locked

file "$JNI/$ABI/libdropbridge_mobile.so" | grep -q "ELF 64-bit.*$machine" || {
  echo "missing $ABI native library" >&2
  exit 1
}

cd "$ROOT/platform/android"
APK="$DROPBRIDGE_ANDROID_BUILD/app/outputs/apk/debug/app-debug.apk"
gradle_task=assembleDebug
if [ "$MODE" = rc ]; then
  test -z "${DROPBRIDGE_QA_KEYSTORE:-}" || exit 2
  gradle_task=assembleRelease
  APK="$DROPBRIDGE_ANDROID_BUILD/app/outputs/apk/release/app-release-unsigned.apk"
fi
OUT=$DROPBRIDGE_OUTPUT_DIR
mkdir -p "$OUT"
build_apk() {
  name=$1; shift
  dropbridge_run ./gradlew "$gradle_task" --no-daemon --max-workers=2 \
    "-Djava.io.tmpdir=$TMPDIR" --project-cache-dir "$DROPBRIDGE_GRADLE_PROJECT_CACHE" \
    "-Pkotlin.project.persistent.dir=$DROPBRIDGE_GRADLE_PROJECT_CACHE/kotlin" "$@"
  test -f "$APK"
  if [ -n "${DROPBRIDGE_QA_KEYSTORE:-}" ]; then
    : "${DROPBRIDGE_QA_SIGNER_SHA256:?set the approved QA certificate SHA256}"
    actual=$("$ANDROID_HOME/build-tools/35.0.0/apksigner" verify --print-certs "$APK" \
      | sed -n 's/^Signer #1 certificate SHA-256 digest: //p')
    [ "$actual" = "$DROPBRIDGE_QA_SIGNER_SHA256" ] || { echo 'Android QA signer mismatch' >&2; exit 1; }
  fi
  cp "$APK" "$OUT/$name"
}
if [ "$MODE" = upgrade-pair ]; then
  build_apk DropBridge-x64-upgrade-baseline.apk -PdropbridgeUpgradeBaseline
fi
name="DropBridge-$arch-debug.apk"
if [ "$MODE" = rc ]; then name=DropBridge-arm64-release-unsigned.apk; fi
build_apk "$name"
( cd "$OUT" && shasum -a 256 "$name" > APK_SHA256.txt )
cat "$OUT/APK_SHA256.txt"
