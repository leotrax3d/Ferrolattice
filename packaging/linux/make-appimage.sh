#!/bin/sh
# Builds Ferrolattice-<version>-x86_64.AppImage from an existing release binary.
# Needs appimagetool (https://github.com/AppImage/appimagetool) on PATH or in
# $APPIMAGETOOL. Usage: make-appimage.sh <outdir>
# Wayland, X11, xkbcommon, ALSA, libdbus and the Secret Service are loaded from
# the host at runtime, so nothing is bundled besides the binary.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
out=${1:?usage: make-appimage.sh <outdir>}
target=${CARGO_TARGET_DIR:-$root/target}
tool=${APPIMAGETOOL:-appimagetool}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -n1)
id=io.github.leotrax3d.Ferrolattice
app=$(mktemp -d)/Ferrolattice.AppDir
trap 'rm -rf "$(dirname "$app")"' EXIT
install -Dm755 "$target/release/ferrolattice" "$app/usr/bin/ferrolattice"
install -Dm644 "$root/assets/$id.desktop" "$app/$id.desktop"
install -Dm644 "$root/assets/$id.desktop" -t "$app/usr/share/applications"
install -Dm644 "$root/packaging/flatpak/$id.metainfo.xml" "$app/usr/share/metainfo/$id.appdata.xml"
install -Dm644 "$root/assets/icons/ferrolattice-256.png" "$app/$id.png"
install -Dm644 "$root/assets/icons/$id.svg" -t "$app/usr/share/icons/hicolor/scalable/apps"
for s in 16 24 32 48 64 128 256 512; do
    install -Dm644 "$root/assets/icons/ferrolattice-$s.png" "$app/usr/share/icons/hicolor/${s}x${s}/apps/$id.png"
done
install -Dm644 "$root/LICENSE-MIT" "$root/LICENSE-APACHE" "$root/THIRD-PARTY-LICENSES.html" \
    -t "$app/usr/share/doc/ferrolattice"
# Exec=ferrolattice in the desktop file resolves through PATH set by AppRun.
cat > "$app/AppRun" <<'RUN'
#!/bin/sh
here=$(dirname "$(readlink -f "$0")")
export PATH="$here/usr/bin:$PATH"
exec "$here/usr/bin/ferrolattice" "$@"
RUN
chmod 755 "$app/AppRun"
mkdir -p "$out"
ARCH=x86_64 VERSION=$version "$tool" --appimage-extract-and-run --no-appstream "$app" "$out/Ferrolattice-$version-x86_64.AppImage"
