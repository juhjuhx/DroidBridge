#!/bin/sh
# DropBridge Android arm64 delivery: Rust cdylib -> JNI libs -> debug APK.
# Large toolchain outputs live on the external SSD; no emulator is used.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
. "$ROOT/scripts/build-env.sh"
dropbridge_build_env "$ROOT" android artifacts/releases/0.1.0-preview/android
: "${ANDROID_HOME:?set ANDROID_HOME to your Android SDK}"
: "${ANDROID_NDK_HOME:?set ANDROID_NDK_HOME to the NDK root}"
: "${JAVA_HOME:?set JAVA_HOME to JDK 17}"
export PATH="$JAVA_HOME/bin:$PATH"

rustup target add aarch64-linux-android
command -v cargo-ndk >/dev/null 2>&1 || { echo "需要已安裝的 cargo-ndk" >&2; exit 1; }

JNI=$DROPBRIDGE_ANDROID_JNI
mkdir -p "$JNI/arm64-v8a"
cd "$ROOT"
cargo ndk -t arm64-v8a --platform 26 -o "$JNI" \
  build -p dropbridge-mobile --release --features android-jni --locked

file "$JNI/arm64-v8a/libdropbridge_mobile.so" | grep -q 'ELF 64-bit.*ARM aarch64' || {
  echo "missing arm64 native library" >&2
  exit 1
}

cd "$ROOT/platform/android"
./gradlew assembleDebug --no-daemon --max-workers=2 \
  "-Djava.io.tmpdir=$TMPDIR" --project-cache-dir "$DROPBRIDGE_GRADLE_PROJECT_CACHE" \
  "-Pkotlin.project.persistent.dir=$DROPBRIDGE_GRADLE_PROJECT_CACHE/kotlin"
APK="$DROPBRIDGE_ANDROID_BUILD/app/outputs/apk/debug/app-debug.apk"
test -f "$APK" || { echo "APK not produced" >&2; exit 1; }

OUT=$DROPBRIDGE_OUTPUT_DIR
mkdir -p "$OUT"
cp "$APK" "$OUT/DropBridge-arm64-debug.apk"
( cd "$OUT" && shasum -a 256 DropBridge-arm64-debug.apk > APK_SHA256.txt )
echo "Android build complete: $OUT/DropBridge-arm64-debug.apk"
shasum -a 256 "$OUT/DropBridge-arm64-debug.apk"
