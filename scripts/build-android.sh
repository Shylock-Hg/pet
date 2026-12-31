#!/usr/bin/env bash
# Build the Rust cdylib and copy it into the Gradle project.
# Requires: rustup target add aarch64-linux-android, cargo-ndk, Android SDK/NDK.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
API="${ANDROID_API_LEVEL:-26}"
TARGET="${1:-aarch64-linux-android}"
ABI="arm64-v8a"
if [[ "$TARGET" == "x86_64-linux-android" ]]; then
  ABI="x86_64"
fi
if ! command -v cargo-ndk >/dev/null 2>&1; then
  echo "cargo-ndk is required: cargo install cargo-ndk" >&2
  exit 1
fi
cd "$ROOT"
cargo ndk -t "$TARGET" --platform "$API" -o android/app/src/main/jniLibs build --release --locked -p pet-android
echo "Packaged $TARGET into android/app/src/main/jniLibs/$ABI"
echo "Now run: cd android && ./gradlew assembleDebug"
