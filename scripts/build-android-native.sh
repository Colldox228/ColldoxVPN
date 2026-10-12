#!/usr/bin/env bash
# Builds the experimental NQX library (clients/android-native) for the APK.
# Output: android/app/src/main/jniLibs/<abi>/libnyqorix_android.so (gitignored).
# Needs: Android NDK (ANDROID_NDK_HOME or $ANDROID_HOME/ndk/<ver>), cargo-ndk,
#        rustup targets aarch64-linux-android armv7-linux-androideabi x86_64-linux-android.
# Without this library the app still works with WireGuard only.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PROFILE="${PROFILE:-release}"
ABIS="${ABIS:-arm64-v8a armeabi-v7a x86_64}"

if [ -z "${ANDROID_NDK_HOME:-}" ]; then
  sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
  if [ -n "$sdk" ] && [ -d "$sdk/ndk" ]; then
    ANDROID_NDK_HOME="$sdk/ndk/$(ls "$sdk/ndk" | sort -V | tail -1)"
  fi
fi
[ -n "${ANDROID_NDK_HOME:-}" ] && [ -d "$ANDROID_NDK_HOME" ] || { echo "Android NDK not found: set ANDROID_NDK_HOME" >&2; exit 1; }
export ANDROID_NDK_HOME
command -v cargo-ndk >/dev/null || { echo "cargo-ndk missing: cargo install cargo-ndk --locked" >&2; exit 1; }

args=()
for a in $ABIS; do args+=(-t "$a"); done
flag=(); [ "$PROFILE" = release ] && flag=(--release)
cd "$ROOT"
# minSdk of the app is 26 (Android 8.0).
cargo ndk "${args[@]}" -P 26 -o android/app/src/main/jniLibs build -p nyqorix-android --locked "${flag[@]}"
ls -l android/app/src/main/jniLibs/*/libnyqorix_android.so
