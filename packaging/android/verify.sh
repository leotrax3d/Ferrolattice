#!/usr/bin/env bash
# Verify a packaged Android APK on a Linux x86_64 host.
set -euo pipefail
export LC_ALL=C

die() {
    echo "$*" >&2
    exit 1
}

package=io.github.leotrax3d.ferrolattice
signed=false
while [[ ${1:-} == --* ]]; do
    case "$1" in
        --signed) signed=true ;;
        --test-id) package=io.github.leotrax3d.ferrolattice.test ;;
        *) die "Unknown option: $1" ;;
    esac
    shift
done
[[ $# == 1 ]] || die "Usage: $0 [--signed] [--test-id] APK"
apk="$1"
[[ -f $apk ]] || die "APK not found: $apk"
apk="$(realpath -- "$apk")"

: "${ANDROID_HOME:?Set ANDROID_HOME to the Android SDK}"
: "${ANDROID_NDK_ROOT:?Set ANDROID_NDK_ROOT to the NDK}"
tools="$ANDROID_HOME/build-tools/35.0.0"
bin="$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin"
manifest="$(dirname "$0")/AndroidManifest.xml"
version_code=$(sed -n 's/.*android:versionCode="\([^"]*\)".*/\1/p' "$manifest")
version_name=$(sed -n 's/.*android:versionName="\([^"]*\)".*/\1/p' "$manifest")
[[ -n $version_code && -n $version_name ]] || die "Missing version in $manifest"

badging=$("$tools/aapt" dump badging "$apk")
for expected in \
    "sdkVersion:'26'" \
    "targetSdkVersion:'35'" \
    "native-code: 'arm64-v8a'"; do
    grep -Fxq "$expected" <<<"$badging" || die "Missing APK metadata: $expected"
done
package_line="package: name='$package' versionCode='$version_code' versionName='$version_name'"
grep -Fq "$package_line " <<<"$badging" || die "Expected $package_line"
grep -Fq "launchable-activity: name='android.app.NativeActivity' " <<<"$badging" \
    || die "NativeActivity is not the launcher"

permissions=$("$tools/aapt" dump permissions "$apk")
expected_permissions=$(printf "package: %s\nuses-permission: name='android.permission.INTERNET'" "$package")
[[ $permissions == "$expected_permissions" ]] || die "Unexpected APK permissions: $permissions"

entry=lib/arm64-v8a/libferrolattice_android.so
libraries=$(zipinfo -1 "$apk" 'lib/*/*.so')
[[ $libraries == "$entry" ]] || die "Unexpected APK native libraries: $libraries"
library_metadata=$(zipinfo -l "$apk" "$entry")
awk '$7 == "stor" { stored++ } END { exit stored != 1 }' <<<"$library_metadata" \
    || die "APK native library must be stored uncompressed"

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
unzip -p "$apk" "$entry" > "$stage/lib.so"
elf=$("$bin/llvm-readelf" -h -lW "$stage/lib.so")
grep -Eq '^  Machine:[[:space:]]+AArch64$' <<<"$elf" || die "Expected an AArch64 ELF library"
grep -Eq '^  Type:[[:space:]]+DYN \(Shared object file\)$' <<<"$elf" || die "Expected an ELF shared object"
loads=$(awk '$1 == "LOAD" { print $2, $3, $NF }' <<<"$elf")
[[ -n $loads ]] || die "APK native library contains no ELF LOAD segments"
while read -r offset address alignment; do
    if (( alignment < 16384 || (address - offset) % 16384 != 0 )); then
        die "ELF LOAD segment at $offset is not aligned for 16 KiB pages"
    fi
done <<<"$loads"

symbols=$("$bin/llvm-nm" -D --defined-only "$stage/lib.so")
for symbol in ANativeActivity_onCreate android_main; do
    grep -q " T $symbol\$" <<<"$symbols" || die "Missing native entry point: $symbol"
done

"$tools/zipalign" -c -P 16 4 "$apk"
if "$signed"; then
    "$tools/apksigner" verify --verbose "$apk"
fi
echo "Verified $apk"
