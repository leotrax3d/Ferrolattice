#!/usr/bin/env bash
# Linux x86_64 host. Build an unsigned NativeActivity APK without Gradle.
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${ANDROID_HOME:?Set ANDROID_HOME to the Android SDK}"
export ANDROID_NDK="${ANDROID_NDK_ROOT:?Set ANDROID_NDK_ROOT to the NDK}"
tools="$ANDROID_HOME/build-tools/35.0.0"
platform="$ANDROID_HOME/platforms/android-35/android.jar"
bin="$ANDROID_NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
export PATH="$bin:$PATH"
export CC_aarch64_linux_android=aarch64-linux-android26-clang
export CXX_aarch64_linux_android=aarch64-linux-android26-clang++
export AR_aarch64_linux_android=llvm-ar
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0

case "${1:---release}" in
    --release) profile=release ;;
    --debug) profile=debug ;;
    *) echo "Use --debug or --release" >&2; exit 2 ;;
esac
args=(--locked --target aarch64-linux-android -p ferrolattice-app --lib)
if [[ $profile == release ]]; then args+=(--release); fi
cargo build "${args[@]}"

out="$PWD/target/android"
mkdir -p "$out"
stage=$(mktemp -d "$out/build.XXXXXX")
trap 'rm -rf "$stage"' EXIT
lib=lib/arm64-v8a/libferrolattice_android.so
mkdir -p "$stage/lib/arm64-v8a" "$stage/res/drawable-nodpi"
cp assets/icons/ferrolattice-256.png "$stage/res/drawable-nodpi/icon.png"
llvm-strip --strip-unneeded -o "$stage/$lib" \
    "${CARGO_TARGET_DIR:-target}/aarch64-linux-android/$profile/libferrolattice_android.so"
llvm-nm -D --defined-only "$stage/$lib" | grep ' ANativeActivity_onCreate$'
"$tools/aapt" package -f -M packaging/android/AndroidManifest.xml \
    -I "$platform" -S "$stage/res" -F "$stage/app.apk"
(
    cd "$stage"
    touch -t 200001010000 "$lib"
    zip -X -0 app.apk "$lib"
)
apk="$out/ferrolattice-unsigned.apk"
"$tools/zipalign" -f -P 16 4 "$stage/app.apk" "$apk"
"$tools/zipalign" -c -P 16 4 "$apk"
"$tools/aapt" dump badging "$apk"
