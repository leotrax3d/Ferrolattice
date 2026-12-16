#!/usr/bin/env bash
# Repackage the already built native library with an isolated test identity.
# Never use a release key here, including when building pull requests.
set -euo pipefail
cd "$(dirname "$0")/../.."
tools="${ANDROID_HOME:?Set ANDROID_HOME}/build-tools/35.0.0"
out="$PWD/target/android"
stage=$(mktemp -d "$out/test.XXXXXX")
trap 'rm -rf "$stage"' EXIT
lib=lib/arm64-v8a/libferrolattice_android.so
mkdir -p "$stage/lib/arm64-v8a" "$stage/res/drawable-nodpi"
unzip -p "$out/ferrolattice-unsigned.apk" "$lib" > "$stage/$lib"
test -s "$stage/$lib"
cp assets/icons/ferrolattice-256.png "$stage/res/drawable-nodpi/icon.png"
sed 's/android:label="Ferrolattice"/android:label="Ferrolattice Test"/' \
    packaging/android/AndroidManifest.xml > "$stage/AndroidManifest.xml"
"$tools/aapt" package --rename-manifest-package io.github.leotrax3d.ferrolattice.test \
    -M "$stage/AndroidManifest.xml" -S "$stage/res" \
    -I "$ANDROID_HOME/platforms/android-35/android.jar" -F "$stage/test.apk"
(cd "$stage" && zip -X -0 test.apk "$lib")
"$tools/zipalign" -P 16 4 "$stage/test.apk" "$stage/aligned.apk"
TEST_PASSWORD=$(openssl rand -hex 24)
export TEST_PASSWORD
keytool -genkeypair -keystore "$stage/temp.p12" -storepass:env TEST_PASSWORD \
    -alias test -keyalg RSA -keysize 3072 -validity 3650 -dname "CN=Ferrolattice Test"
"$tools/apksigner" sign --ks "$stage/temp.p12" --ks-pass env:TEST_PASSWORD \
    --v4-signing-enabled false --out "$stage/signed.apk" "$stage/aligned.apk"
"$tools/apksigner" verify --verbose "$stage/signed.apk"
mv "$stage/signed.apk" "$out/ferrolattice-test.apk"
