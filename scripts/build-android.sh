#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

INSTALL=0
for arg in "$@"; do
  case "$arg" in
    --install) INSTALL=1 ;;
    *) echo "Unknown argument: $arg" >&2; exit 1 ;;
  esac
done

NDK="$PWD/.local/android-ndk/android-ndk-r27d/toolchains/llvm/prebuilt/linux-x86_64/bin"
APKS_DIR="${WORKSHOP_ANDROID_APKS:-$PWD/.local/apks/357200}"
PATCHER="${WORKSHOP_PATCHER:-$PWD/tools/workshop-patcher/target/release/workshop-patcher}"
if [ -n "${WORKSHOP_SIGNING_ENV:-}" ]; then
  SIGNING_ENV="$WORKSHOP_SIGNING_ENV"
elif [ -f "$PWD/.local/keys/signing.env" ]; then
  SIGNING_ENV="$PWD/.local/keys/signing.env"
else
  SIGNING_ENV="$PWD/scripts/signing.env"
fi
OUT_APK="$PWD/target/android/workshop-client-arm64.apk"
TMP_APK="$PWD/target/android/workshop-client-arm64.merged.apk"

if ! command -v aapt >/dev/null; then
  echo "Missing aapt from Android SDK Build Tools. Add it to PATH." >&2
  exit 1
fi

if [ ! -f "$SIGNING_ENV" ]; then
  echo "Missing signing config: $SIGNING_ENV" >&2
  exit 1
fi
# shellcheck source=/dev/null
source "$SIGNING_ENV"

export RUSTUP_HOME="$PWD/.local/rustup"
export CARGO_HOME="$PWD/.local/cargo"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$NDK/aarch64-linux-android28-clang"
export CC_aarch64_linux_android="$NDK/aarch64-linux-android28-clang"
export AR_aarch64_linux_android="$NDK/llvm-ar"

echo "==> Building libworkshop_client.so (aarch64-linux-android)..."
.local/cargo/bin/cargo build --lib --no-default-features --profile dist --target aarch64-linux-android

if [ -z "${WORKSHOP_PATCHER:-}" ] && [ ! -x "$PATCHER" ]; then
  echo "==> Building workshop-patcher..."
  .local/cargo/bin/cargo build --manifest-path "$PWD/tools/workshop-patcher/Cargo.toml" --release
fi

mkdir -p "$PWD/target/android"
echo "==> Patching & merging split APKs as com.discord.workshop..."
"$PATCHER" \
  --merge \
  --package com.discord.workshop \
  --label "Workshop Client" \
  --loader "$PWD/target/aarch64-linux-android/dist/libworkshop_client.so" \
  --out "$TMP_APK" \
  "$APKS_DIR/base.apk" \
  "$APKS_DIR/config.arm64_v8a.apk" \
  "$APKS_DIR/config.xxhdpi.apk" \
  "$APKS_DIR/config.en.apk"

package_info=$(aapt dump badging "$TMP_APK")
case "$package_info" in
  "package: name='com.discord.workshop' "*) ;;
  *)
    echo "Expected package com.discord.workshop. The bundled packager preserves the input package ID." >&2
    echo "Use Workshop-prepared APK inputs. Keep your existing Discord installation." >&2
    exit 1
    ;;
esac

manifest=$(aapt dump xmltree "$TMP_APK" AndroidManifest.xml)
split_required='android:isSplitRequired\([^)]*\)=\(type 0x12\)0xffffffff'
if [[ "$manifest" == *"android:requiredSplitTypes("* ]] ||
   [[ "$manifest" =~ $split_required ]]; then
  echo "The merged APK still declares required splits. Use inputs prepared for a standalone install." >&2
  exit 1
fi

echo "==> Signing APK with persistent Workshop keystore..."
apksigner sign \
  --ks "$WORKSHOP_KEYSTORE" \
  --ks-key-alias "$WORKSHOP_KEY_ALIAS" \
  --ks-pass "pass:$WORKSHOP_KEY_PASS" \
  --key-pass "pass:$WORKSHOP_KEY_PASS" \
  --v1-signing-enabled false \
  --v2-signing-enabled true \
  --v3-signing-enabled true \
  --out "$OUT_APK" \
  "$TMP_APK"
rm -f "$TMP_APK" "${OUT_APK}.idsig"

apksigner verify --print-certs "$OUT_APK" | head -n 6
ls -lh "$OUT_APK"

if [ "$INSTALL" -eq 1 ]; then
  echo "==> Installing com.discord.workshop via ADB..."
  adb install -r "$OUT_APK"
fi
