# Packaging

App ID `io.github.leotrax3d.Ferrolattice`. Nothing here publishes anything:
the release workflow only creates a **draft** GitHub release.

| Target | Where | Built by |
| --- | --- | --- |
| tar.gz (also the source of `ferrolattice-bin`) | `packaging/linux/make-tarball.sh` | CI + local |
| AppImage | `packaging/linux/make-appimage.sh` | CI (needs `appimagetool`) |
| .deb | `[package.metadata.deb]` in `crates/ferrolattice-app/Cargo.toml` | `cargo-deb` |
| AUR | `packaging/aur/ferrolattice` (source), `packaging/aur/ferrolattice-bin` | `makepkg` |
| Flatpak | `packaging/flatpak/` (own README) | `flatpak-builder` |
| .msi | `crates/ferrolattice-app/wix/main.wxs`, `License.rtf` | `cargo-wix` (WiX v3) |
| Portable .exe zip | `packaging/windows/make-portable.ps1` | CI + local on Windows |

Shared data: desktop file `assets/<id>.desktop`, icons `assets/icons/`, AppStream
`packaging/flatpak/<id>.metainfo.xml`, licenses `LICENSE-MIT`, `LICENSE-APACHE`,
`THIRD-PARTY-LICENSES.html` (regenerate with `tools/third-party-licenses.sh`
after changing `Cargo.lock`).

## Release workflow

`.github/workflows/release.yml` runs on tags `v*` and manually
(`workflow_dispatch`). Jobs: `linux` (ubuntu-22.04 for an older glibc: .deb,
tar.gz, AppImage), `windows` (.msi, portable zip), `release` (SHA256SUMS and
`gh release create --draft`). Before tagging: bump `version` in the root
`Cargo.toml` (the .msi and file names derive from it), add a `<release>` to the
AppStream file, and refresh `THIRD-PARTY-LICENSES.html`.

## Build locally (Linux)

```sh
cargo build --release --locked -p ferrolattice-app
cargo install cargo-deb --locked
cargo deb -p ferrolattice-app --no-build --output dist/        # .deb
packaging/linux/make-tarball.sh dist                            # .tar.gz
APPIMAGETOOL=/path/to/appimagetool packaging/linux/make-appimage.sh dist
```

The .deb depends on `libxkbcommon0`, `libfontconfig1`, ALSA, `libdbus-1-3`;
Wayland/X11 libraries and a Secret Service (GNOME Keyring, KWallet) are
loaded at runtime and only recommended. The AppImage bundles nothing but the
binary for the same reason, so the host needs those libraries.

## AUR

Both PKGBUILDs use `sha256sums=('SKIP')` until the release exists. After
publishing the release run `updpkgsums` in each directory, then
`makepkg --printsrcinfo > .SRCINFO` and push to the AUR (not done here).
`ferrolattice` builds the `v$pkgver` GitHub source archive; `ferrolattice-bin`
unpacks `ferrolattice-$pkgver-x86_64-linux.tar.gz` from the release.
Check syntax with `makepkg --printsrcinfo`.

## Windows

```powershell
cargo build --release --locked -p ferrolattice-app
cargo install cargo-wix --locked          # needs WiX Toolset v3
cargo wix -p ferrolattice-app --no-build --nocapture --output dist
powershell -File packaging/windows/make-portable.ps1 dist
```

`main.wxs` fixes the `UpgradeCode` (`06EB4EAA-FD34-4F8D-9D90-E794C0B326A9`) and
the component GUIDs; never change them, or upgrades install side by side. It
installs to `Program Files\Ferrolattice\bin`, adds a Start-menu shortcut with
the app icon, and shows `License.rtf` (MIT text plus a pointer to Apache-2.0).
The installer and portable zip are not code-signed; Windows SmartScreen will
warn until a certificate is added. These files have not been run on Windows.

## Flatpak

See `packaging/flatpak/README.md`. `cargo-sources.json` is generated with
flatpak-cargo-generator from `Cargo.lock` (verified in sync at the time of
writing); regenerate it after every `Cargo.lock` change:

```sh
mkdir -p ~/fcg && cd ~/fcg      # a separate, empty directory
curl -fsSLO https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/master/cargo/flatpak-cargo-generator.py
python3 -m venv venv && venv/bin/pip install aiohttp tomlkit toml
cd /path/to/Ferrolattice && ~/fcg/venv/bin/python -I ~/fcg/flatpak-cargo-generator.py Cargo.lock -o packaging/flatpak/cargo-sources.json
```

## Binary size

Measured on Linux x86_64 (`cargo build --release -p ferrolattice-app`, fat LTO, stripped):

| Profile | Size |
| --- | --- |
| `opt-level = 3` everywhere | 95.0 MB (13 min build) |
| `opt-level = "s"`, UI path at 3 (current) | 79.1 MB (6 min build) |
| `opt-level = "z"` | 79.5 MB (no gain) |

Largest contributors in `.text` (`cargo bloat --release --crates`, 69 MiB of code): `std` (monomorphized
generics, 10 MiB), `ruma_events` (7.6), `i_slint_core` (3.6), `matrix_sdk` (3.5), `serde_json` (3.3),
the app itself (3.2), `serde_core` (3.2), `matrix_sdk_crypto` (2.8), `tokio` (1.9), `zbus` (1.6),
`matrix_sdk_sqlite` (1.5), `aws_lc_sys` (1.3), `image` (1.2). Embedded data is small (emoji pack 1.5 MB,
fonts 0.1 MB); the mock backend and its test clip are not in normal builds. The size comes from
matrix-sdk/ruma generics, not from assets. Not done because of behavior or feature impact: `panic = "abort"`
(would save about 8 MB of unwind tables but turns panics that tokio now contains into crashes), dropping
the extra `image` formats pulled in by Slint's `image-default-formats`, and the duplicate crate versions
(`cargo tree -d`), which come from Slint and matrix-sdk dependencies.
