#!/bin/sh
# Builds ferrolattice-<version>-x86_64-linux.tar.gz from an existing release
# binary (cargo build --release -p ferrolattice-app). Usage: make-tarball.sh <outdir>
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
out=${1:?usage: make-tarball.sh <outdir>}
target=${CARGO_TARGET_DIR:-$root/target}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -n1)
name=ferrolattice-$version-x86_64-linux
id=io.github.leotrax3d.Ferrolattice
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
d=$stage/$name
install -Dm755 "$target/release/ferrolattice" "$d/usr/bin/ferrolattice"
install -Dm644 "$root/assets/$id.desktop" -t "$d/usr/share/applications"
install -Dm644 "$root/packaging/flatpak/$id.metainfo.xml" -t "$d/usr/share/metainfo"
install -Dm644 "$root/assets/icons/$id.svg" -t "$d/usr/share/icons/hicolor/scalable/apps"
for s in 16 24 32 48 64 128 256 512; do
    install -Dm644 "$root/assets/icons/ferrolattice-$s.png" "$d/usr/share/icons/hicolor/${s}x${s}/apps/$id.png"
done
install -Dm644 "$root/LICENSE-MIT" "$root/LICENSE-APACHE" "$root/THIRD-PARTY-LICENSES.html" "$root/README.md" \
    -t "$d/usr/share/doc/ferrolattice"
mkdir -p "$out"
tar -C "$stage" --owner=0 --group=0 -czf "$out/$name.tar.gz" "$name"
echo "$out/$name.tar.gz"
