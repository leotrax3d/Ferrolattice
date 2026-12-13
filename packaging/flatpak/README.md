# Flatpak packaging

App ID `io.github.leotrax3d.Ferrolattice`.

## Build locally

Install Flatpak Builder and the 26.08 SDK, including its Rust extension, from Flathub.

```sh
flatpak install --user flathub org.flatpak.Builder \
  org.freedesktop.Platform//26.08 org.freedesktop.Sdk//26.08 \
  org.freedesktop.Sdk.Extension.rust-stable//26.08
```

Run the following from the repository root. The source snapshot contains only
tracked files from the current commit. The builder keeps its outputs outside
that snapshot.

```sh
work=$(mktemp -d)
mkdir "$work/source"
git archive HEAD | tar -xf - -C "$work/source"
cd "$work"
flatpak run org.flatpak.Builder --user --repo=repo build-dir \
  source/packaging/flatpak/io.github.leotrax3d.Ferrolattice.yml
```

For a local installation, add `--install` to the builder command. Then run
`flatpak run io.github.leotrax3d.Ferrolattice`.

### Notes from the local test build

- `org.flatpak.Builder` is itself a Flatpak with a private `/tmp` and `$HOME`
  as working directory. Use absolute paths, grant the scratch directory with
  `--filesystem=<scratch>` and pass `--state-dir=<scratch>/state`; otherwise
  the builder writes `.flatpak-builder` into the repository and fails because
  state and target are on different file systems.
- Lint: `flatpak run --filesystem=<scratch> --command=flatpak-builder-lint org.flatpak.Builder repo <scratch>/repo`
  (also `manifest <file>` and `appstream <metainfo>`). Before the first public
  release the linter reports only the unreachable GitHub URLs and the missing
  screenshots (`appid-url-not-reachable`, `appstream-missing-screenshots`,
  `appstream-screenshots-not-mirrored-in-ostree`); they disappear once the
  repository is public.
- Smoke test next to a running instance: every launch of the same app ID shares
  one private runtime directory, so the single-instance lock works inside the
  sandbox (a second `flatpak run` just activates the first window and exits).
  For an independent test run
  `flatpak run --env=XDG_RUNTIME_DIR=/tmp/rt --env=WAYLAND_DISPLAY=/run/user/1000/wayland-1 --env=XDG_DATA_HOME=/tmp/x --env=XDG_CONFIG_HOME=/tmp/y io.github.leotrax3d.Ferrolattice`.

## Update the offline Cargo sources

After changing `Cargo.lock`, regenerate the list using the script from
[flatpak-builder-tools](https://github.com/flatpak/flatpak-builder-tools/tree/master/cargo).
The script needs `aiohttp` and `tomlkit` (see `packaging/README.md`).

```sh
python -I flatpak-cargo-generator.py Cargo.lock -o packaging/flatpak/cargo-sources.json
```

## Prepare a Flathub submission

1. Publish the release source and create the release tag. Keep the release
   version and date in the AppStream file in sync with the tag.
2. Publish the AppStream screenshots at the URLs in the metadata. Capture
   only the app window using the mock backend and synthetic data when updating them.
3. Copy the manifest and `cargo-sources.json` into a Flathub submission branch.
   Replace the local `type: dir` source with the public repository URL,
   release tag and full commit hash using a `type: git` source.
4. Validate the metadata and lint the submission manifest and exported repo
   with `flatpak-builder-lint`. Check the submission instructions for the
   target branch and GitHub verification.

## Update the third-party license list

`THIRD-PARTY-LICENSES.html` is installed into `/app/share/licenses/` by the
manifest. After changing `Cargo.lock`, regenerate it with
`tools/third-party-licenses.sh` (needs `cargo install cargo-about --locked --features cli`).
