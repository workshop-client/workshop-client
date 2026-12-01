#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

INSTALL=0
INSTALL_SPLITS=0
for arg in "$@"; do
  case "$arg" in
    --install) INSTALL=1 ;;
    --install-splits) INSTALL_SPLITS=1 ;;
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

if [ "$INSTALL_SPLITS" -eq 1 ]; then
  if [ "$INSTALL" -eq 1 ]; then
    echo "Choose either --install or --install-splits." >&2
    exit 1
  fi

  split_dir=$(mktemp -d)
  trap 'rm -rf -- "$split_dir"' EXIT
  signed_splits=()
  version_code=
  version_pattern=" versionCode='([0-9]+)'"
  for name in base config.arm64_v8a config.xxhdpi config.en; do
    input="$APKS_DIR/$name.apk"
    package_info=$(aapt dump badging "$input")
    case "$package_info" in
      "package: name='com.discord.workshop' "*) ;;
      *)
        echo "$input must be built as com.discord.workshop before split installation." >&2
        exit 1
        ;;
    esac

    package_line=${package_info%%$'\n'*}
    if [[ ! "$package_line" =~ $version_pattern ]]; then
      echo "Cannot read the version code from $input." >&2
      exit 1
    fi
    version_code=${version_code:-${BASH_REMATCH[1]}}
    if [[ "${BASH_REMATCH[1]}" != "$version_code" ]] ||
       { [[ "$name" == base ]] && [[ "$package_line" == *" split="* ]]; } ||
       { [[ "$name" != base ]] && [[ "$package_line" != *" split='$name'"* ]]; }; then
      echo "Unexpected split name or version code in $input." >&2
      exit 1
    fi

    signed_splits+=("$split_dir/$name.apk")
  done

  for output in "${signed_splits[@]}"; do
    apksigner sign \
      --ks "$WORKSHOP_KEYSTORE" \
      --ks-key-alias "$WORKSHOP_KEY_ALIAS" \
      --ks-pass "pass:$WORKSHOP_KEY_PASS" \
      --key-pass "pass:$WORKSHOP_KEY_PASS" \
      --out "$output" \
      "$APKS_DIR/${output##*/}"
    apksigner verify "$output"
  done

  adb install-multiple -r "${signed_splits[@]}"
  exit 0
fi

for tool in apktool python3 zip unzip; do
  if ! command -v "$tool" >/dev/null; then
    echo "Missing $tool. Add it to PATH to patch Android startup." >&2
    exit 1
  fi
done

export RUSTUP_HOME="$PWD/.local/rustup"
export CARGO_HOME="$PWD/.local/cargo"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$NDK/aarch64-linux-android28-clang"
export CC_aarch64_linux_android="$NDK/aarch64-linux-android28-clang"
export AR_aarch64_linux_android="$NDK/llvm-ar"

echo "==> Building libworkshop_client.so (aarch64-linux-android)..."
.local/cargo/bin/cargo build --lib --no-default-features --profile dist --target aarch64-linux-android

if [ -z "${WORKSHOP_PATCHER:-}" ]; then
  echo "==> Building workshop-patcher..."
  .local/cargo/bin/cargo build --locked --manifest-path "$PWD/tools/workshop-patcher/Cargo.toml" --release
fi

mkdir -p "$PWD/target/android"
work_dir=$(mktemp -d)
trap 'rm -rf -- "$work_dir"' EXIT
loader="$PWD/target/aarch64-linux-android/dist/libworkshop_client.so"
echo "==> Making Phoenix the startup client and adding the Workshop load call..."
apktool d -r -o "$work_dir/decoded" "$APKS_DIR/base.apk"
python3 scripts/patch-android-startup.py "$work_dir/decoded"
apktool b --no-apk "$work_dir/decoded"
patched_dex="$work_dir/decoded/build/apk/classes.dex"
cp "$APKS_DIR/base.apk" "$work_dir/base.apk"
zip -q -j "$work_dir/base.apk" "$patched_dex"

echo "==> Patching & merging split APKs as com.discord.workshop..."
"$PATCHER" \
  --merge \
  --package com.discord.workshop \
  --label "Workshop Client" \
  --loader "$loader" \
  --out "$TMP_APK" \
  "$work_dir/base.apk" \
  "$APKS_DIR/config.arm64_v8a.apk" \
  "$APKS_DIR/config.xxhdpi.apk" \
  "$APKS_DIR/config.en.apk"

if ! unzip -p "$TMP_APK" classes.dex | cmp -s "$patched_dex" -; then
  echo "The merged APK is missing the patched Phoenix startup code." >&2
  exit 1
fi
if ! unzip -p "$TMP_APK" lib/arm64-v8a/libworkshop_client.so | cmp -s "$loader" -; then
  echo "The merged APK is missing the freshly built Workshop loader." >&2
  exit 1
fi

package_info=$(aapt dump badging "$TMP_APK")
case "$package_info" in
  "package: name='com.discord.workshop' "*) ;;
  *)
    echo "Expected package com.discord.workshop from the APK patcher." >&2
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
