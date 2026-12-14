# Ferrolattice

**Ferrolattice is a lightweight Matrix chat client written in Rust, for Windows and Linux, with an experimental Android port.**

The interface is built with [Slint](https://slint.dev), the Matrix
protocol is handled by [matrix-rust-sdk](https://github.com/matrix-org/matrix-rust-sdk), and there is no web
view, no Electron and no Tauri. The desktop goal is a chat app that starts fast, stays small and uses little memory:

- under 150 MB of RAM when idle,
- a single native binary with no runtime dependencies besides system libraries (about 80 MB release build, most of it the Matrix SDK),
- software rendering, so no GPU driver stack is loaded.

Ferrolattice has a familiar two-column chat layout (chat list on the left, conversation on the right) but its
own look: its own colors, icons and chat wallpapers.

## Screenshots

The screenshots show the mock backend with made-up data.

| Chat list | Conversation (dark mode) |
| --- | --- |
| ![Chat list and a group chat in light mode](packaging/flatpak/screenshots/chat-list.png) | ![Conversation in dark mode](packaging/flatpak/screenshots/chat-dark.png) |

## Features

- **Matrix basics:** sign in with a password or in the browser (OAuth 2.0 / single sign-on), sliding sync with
  a fallback to classic sync, invites, leaving chats, typing indicators, unread counters.
- **End-to-end encryption:** device verification with emojis, key backup and recovery key, device list,
  encrypted local database whose passphrase is kept in the operating system's keyring.
- **Messages:** Markdown, replies, edits, deleting, forwarding, emoji reactions, mentions, drafts per chat,
  link previews (optional), color emoji.
- **Threads and spaces:** reply threads with a thread list, spaces with nested spaces, and a browser to join
  rooms of a space.
- **Media:** photos, files, video and audio, image viewer, drag and drop, clipboard images, voice messages
  with waveform, playback speed and recording. Videos open in your system's video player.
- **Chat list:** pinning, archiving, muting, marking as unread, search that ignores case and accents.
- **Looks:** several color schemes, light, dark or system mode, your own accent color, chat wallpapers,
  calm and optional animations (respects the reduced-motion setting).
- **Desktop integration:** notifications with quick reply, system tray icon with unread count, close to tray,
  start minimized, autostart, one running instance per user.
- **Languages:** English and German.
- **Packaging:** a Flatpak manifest is included (`packaging/flatpak/`).

### Voice and video calls (experimental)

In a joined room, select the phone icon and choose audio or video. A running
call offers **Join call**. Incoming ring notifications appear in the running
app and can be answered or declined. Answering opens the same confirmation
dialog. Muted rooms and Do Not Disturb suppress the prompt.

The default `calls` feature uses the Matrix SDK widget driver and
[Element Call](https://call.element.io/) in your browser. Your homeserver
needs MatrixRTC with a compatible LiveKit service. Keep Ferrolattice running.
Grant browser permissions only when you want to participate. Hang up in the
browser to release media devices. Android can suspend the client in the
background, and a stopped app cannot ring. This implementation does not
provide native background calling or a push gateway.

The widget sees the selected room's identity, member data and call keys.
It receives restricted Matrix capabilities via a temporary loopback page.
The browser handles WebRTC. Encrypted rooms use per-participant keys.
The widget is remote code and must be trusted. Disable calls at build time
with `cargo build -p ferrolattice-app --no-default-features`.

## Android (experimental)

The [Android build guide](packaging/android/README.md) covers ARM64 devices from Android 8.0,
limitations and signing. The [F-Droid submission checklist](packaging/fdroid/README.md) tracks
remaining release work. There is no published F-Droid build yet.

## Build from source

You need Rust 1.96 or newer (install with [rustup](https://rustup.rs)), including `rustfmt` and `clippy`.

**Linux** (build time): a C compiler, `pkg-config` and the fontconfig, freetype, xkbcommon and ALSA
development headers.

```sh
# Debian / Ubuntu
sudo apt install build-essential pkg-config libfontconfig1-dev libfreetype-dev libxkbcommon-dev libasound2-dev
# Fedora
sudo dnf install gcc pkgconf-pkg-config fontconfig-devel freetype-devel libxkbcommon-devel alsa-lib-devel
# Arch
sudo pacman -S base-devel fontconfig freetype2 libxkbcommon alsa-lib
```

At run time you need `libxkbcommon` and either a Wayland compositor or X11, plus a running Secret Service
(GNOME Keyring, KWallet) to store your secrets.

**Windows:** the Rust MSVC toolchain with the Visual Studio Build Tools ("Desktop development with C++").
CMake may be needed for the TLS library. SQLite is bundled.

```sh
cargo run -p ferrolattice-app                 # debug build
cargo build --release -p ferrolattice-app     # optimized binary in target/release/
```

### Try it without an account

The mock backend replaces the network with generated chats, spaces, threads and a room with 10,000 messages.
It touches no network, keyring or disk.

```sh
cargo run -p ferrolattice-app --features ferrolattice-core/mock
```

`cargo run -p ferrolattice-app -- --theme-demo` shows the design tokens and color schemes.

### Tests and checks

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

The Matrix integration tests are ignored by default because they need a local homeserver
([Continuwuity](https://github.com/continuwuity/continuwuity) in Docker):

```sh
docker compose -f docker/compose.yml up -d
FERROLATTICE_TEST_HOMESERVER=http://localhost:6167 \
  cargo test -p ferrolattice-core --test integration --test e2ee -- --ignored --test-threads=1
docker compose -f docker/compose.yml down
```

## Privacy

- Ferrolattice has **no telemetry** and no analytics. It talks only to the homeserver you sign in to.
- Your data stays on your device and on your homeserver. The local database is encrypted; its passphrase and
  your access tokens live in the operating system's keyring. Logging out wipes them.
- **Link previews** are optional (Settings, Privacy). When on, your homeserver, not your device, loads the
  linked page to build the preview, so the server learns which links you see. Because of that they are
  off by default in encrypted chats.
- Message contents, tokens and keys are never written to logs.

## License

Ferrolattice is licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Ferrolattice
by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or
conditions.

## Third-party credits

- The user interface is built with [Slint](https://slint.dev), used under the Slint Royalty-free Desktop,
  Mobile and Web Application License 2.0.

- Color emoji pictures are [Twemoji](https://github.com/jdecked/twemoji), (c) Twitter, Inc and other
  contributors, licensed under CC-BY 4.0 (`crates/ferrolattice-app/data/LICENSE-TWEMOJI`).
- The font is [Inter](https://rsms.me/inter/), licensed under the SIL Open Font License 1.1
  (`crates/ferrolattice-app/ui/fonts/OFL.txt`).
- All Rust dependencies and their licenses are listed in [THIRD-PARTY-LICENSES.html](THIRD-PARTY-LICENSES.html).
  Regenerate it with `tools/third-party-licenses.sh`.

## Disclaimer

Ferrolattice is an independent project and is not affiliated with or endorsed by The Matrix.org Foundation.

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-light.svg)](https://slint.dev)
