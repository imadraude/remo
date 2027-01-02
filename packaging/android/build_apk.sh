#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
DIST_DIR="$ROOT_DIR/dist"
JNILIBS_DIR="$ROOT_DIR/android/app/src/main/jniLibs"
BUILD_BUNDLE=0
if [[ "${1:-}" == "--bundle" ]]; then
  BUILD_BUNDLE=1
fi

mkdir -p "$DIST_DIR" "$JNILIBS_DIR"

export ANDROID_HOME="${ANDROID_HOME:-/opt/android-sdk}"
export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/28.2.13676358}"
# Обов'язкове вирівнювання 16 КБ сторінок пам'яті для Android 15/16 та Google Play.
export RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,-z,max-page-size=16384"

echo "==> [1/2] Building libremo_client_core.so (arm64-v8a, 16KB page-aligned)..."
cd "$ROOT_DIR"
cargo ndk \
  -t arm64-v8a \
  -o "$JNILIBS_DIR" \
  build --locked --release --features android -p remo-client-core

echo "==> [2/2] Building installable Android APK (assembleRelease)..."
cd "$ROOT_DIR/android"
if [[ -z "${REMO_KEYSTORE_PATH:-}" && ! -f "$ROOT_DIR/android/signing.properties" ]]; then
  echo "NOTE: No release keystore configured (REMO_KEYSTORE_PATH / android/signing.properties)."
  echo "      APK will use local debug key for testing. Do NOT ship debug-signed APKs publicly."
fi

gradle assembleRelease --no-daemon
cp "$ROOT_DIR/android/app/build/outputs/apk/release/app-release.apk" "$DIST_DIR/Remo-android.apk"
ls -lh "$DIST_DIR/Remo-android.apk"

if [[ "$BUILD_BUNDLE" -eq 1 ]]; then
  echo "==> [Bonus] Building Google Play AAB (bundleRelease)..."
  gradle bundleRelease --no-daemon
  cp "$ROOT_DIR/android/app/build/outputs/bundle/release/app-release.aab" "$DIST_DIR/Remo-android.aab"
  ls -lh "$DIST_DIR/Remo-android.aab"
fi

echo "Done! Android artifacts ready in $DIST_DIR/"
