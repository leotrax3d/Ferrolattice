# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project status

Ferrolattice is a lightweight open-source Matrix client in pure Rust for Windows and Linux, with a layout modeled on WhatsApp Desktop but its own identity. Prompt 0 (workspace scaffold: empty window, backend skeleton, CI) is done. The roadmap is `Ferrolattice-Prompts.md` (German): numbered prompts 0–11 that are executed in order, each step compiled and tested before the next begins. Read it before starting any step; it is the source of truth for scope.

`WA/` holds WhatsApp Desktop screenshots (gitignored) that serve as the **design reference** for layout, spacing, proportions and interaction patterns: look at them when building UI. They contain real contact names and messages, so never commit them or copy their text into code, mock data or docs. Ferrolattice keeps its own identity: own colors, logo, icons and chat wallpaper; no WhatsApp branding or assets.

## Fixed tech stack (do not change without asking)

- **UI:** Slint (`.slint` files), software/Skia renderer for low RAM. No web UI, Tauri or Electron.
- **Matrix:** `matrix-sdk` + `matrix-sdk-ui` (RoomListService with sliding sync, Timeline API), SQLite store encrypted with a passphrase kept in the OS keyring (`keyring` crate).
- **Async:** tokio on its own backend thread.
- **i18n:** German + English via Slint `@tr()` and gettext `.po` files. All user-facing strings must be translatable and understandable to non-technical users.
- **Targets:** < 150 MB RAM idle, fast startup, small binary. Weigh binary size and RAM cost of every new dependency.

## Architecture

Cargo workspace (edition 2024, MSRV 1.96 because `matrix-sdk` needs it, license `MIT OR Apache-2.0`). Shared versions live in `[workspace.dependencies]`, lints in `[workspace.lints]` (every crate has `[lints] workspace = true`):

- `crates/ferrolattice-app` — binary `ferrolattice` and all Slint UI.
  - `ui/main.slint` — `MainWindow` (empty for now), compiled by `build.rs` via `slint-build`.
  - `src/main.rs` — creates the window, spawns the backend, runs the event loop, shuts the backend down after the window closes.
  - `src/bridge.rs` — thread `ferrolattice-ui-bridge`: `blocking_recv()` on the event channel, then `slint::invoke_from_event_loop` → `apply(&MainWindow, &Event)` on the UI thread. New UI reactions to events go into `apply`.
  - `lang/<lang>/LC_MESSAGES/ferrolattice-app.po` — gettext translations (see i18n below).
- `crates/ferrolattice-core` — Matrix backend; **no UI code, no Slint dependency**.
  - `src/message.rs` — the whole UI-facing API (details below). `Command`/`Event` are `#[non_exhaustive]`; extend them for every new feature instead of adding side channels. All payloads are plain owned structs (no SDK types), so the UI crate does not depend on `matrix-sdk`.
  - `src/backend.rs` — `spawn()` (platform dirs + OS keyring) / `spawn_with(BackendConfig)` → `(BackendHandle, EventReceiver)`: current-thread tokio runtime on thread `ferrolattice-backend`; main loop `select!`s commands and results of spawned tasks (login, restore). Network work runs in spawned tasks, so the loop stays responsive. Channels are unbounded mpsc. Event order: `Ready`, then `Session(..)`, …, `Stopped` last; the command channel is closed before `Stopped`. `BackendHandle::shutdown()` (or `Drop`) sends `Shutdown` and joins the thread.
  - `src/session.rs` — discovery, password / OAuth 2.0 / legacy-SSO login, persist, restore, wipe. `src/room_list.rs` (sliding + classic room list), `src/room.rs` (open room: timeline, typing, pagination, sending), `src/convert.rs` (SDK → UI structs), `src/avatars.rs`, `src/config.rs` (`BackendConfig`, `SecretStorage`), `src/text.rs` (`Text`/`Secret`: `Debug` hides content), `src/error.rs` (`CoreError` → `UserError`).
  - `matrix-sdk` features: default + `bundled-sqlite` (no system SQLite on Windows), `markdown`, `sso-login` (localhost redirect listener, used for OAuth too).
  - Feature `mock` exists but is empty; it will supply fake data (layout work before real Matrix, scroll tests with 10,000 messages).
- `crates/ferrolattice-theme` — color schemes, no UI dependency (deps: `serde`, `toml`, `dark-light`). Six schemes (`rust`, `petrol`, `violet`, `blue`, `forest`, `graphite`) as TOML in `schemes/`, each with `[light]` and `[dark]` palettes of 12 `#RRGGBB` tokens (format documented in the `lib.rs` module docs), embedded via `include_str!`. API: `builtin()`, `Scheme::parse` (strict: unknown/missing keys rejected), `Mode {System, Light, Dark}`, `system_is_dark()`, `lattice_path()` (SVG path of the chat wallpaper). Unit tests check that every scheme parses and that text-primary/-secondary on background/surface/sidebar/bubbles and accent-text on accent/badge reach WCAG AA (4.5:1); keep them green when changing colors.
  - **Add a scheme:** copy a file in `schemes/`, new unique `id`, change colors, add it to `BUILTIN_SOURCES` in `lib.rs` (and bump the count in the test). The contrast test tells you which colors to fix.
  - App side: `crates/ferrolattice-app/src/theme.rs` copies the resolved palette into the Slint global `Theme` (`ui/globals.slint`, also holds typography, 4 px spacing `space-N`, radii, bubble tail size), so scheme and System/Light/Dark switch at runtime. System dark mode is polled every 5 s while mode is System. Scheme/mode are not persisted yet (settings come later). Components in `ui/components.slint` (`ChatWallpaper`, `Bubble` with tail, `ChipButton`, `UnreadBadge`). Always use `Theme.*` tokens in UI, never literal colors.
  - **Theme demo:** `cargo run -p ferrolattice-app -- --theme-demo` shows all tokens, chat preview and typography; scheme and appearance can be switched there.
  - Font: Inter (OFL, `ui/fonts/OFL.txt`), static Regular + SemiBold instanced from the variable font and subset to Latin (~110 KB total), embedded via `EmbedFiles` in `build.rs`. Regenerate with `fonttools varLib.instancer` + `pyftsubset` and fix the name table family to "Inter"; unicode ranges: U+0020-007E, U+00A0-017F, U+2010-2027, U+2030-203A, U+20AC, U+2122, U+2190-2193, U+2212.

UI and backend communicate **only** through typed Commands/Events over mpsc channels; UI updates go through `slint::invoke_from_event_loop`. Calls (MatrixRTC/LiveKit) go behind a Cargo feature `calls` so a build without them exists.

### Core API (`ferrolattice-core`, Prompt 3)

- **Commands:** `CheckHomeserver{server}` (→ `HomeserverChecked(HomeserverInfo)`: password / oauth / sso flags, identity providers, sliding-sync support), `LoginPassword{server, username, password: Secret}`, `LoginBrowser{server, identity_provider}` (OAuth 2.0 if the server has it, else legacy SSO; emits `LoginInBrowser{url}`), `CancelLogin`, `Logout` (server logout + wipe), `RemoveSession` (wipe only), `AcceptInvite`/`DeclineInvite{room_id}`, `OpenRoom{room_id}` (one open room at a time), `CloseRoom`, `PaginateBackwards{room_id, count}`, `SendText{room_id, body: Text}` (Markdown), `RetrySend`/`CancelSend{room_id, transaction_id}`, `MarkAsRead{room_id}`, `SetTyping{room_id, typing}`. `server` accepts a server name, a Matrix ID or a URL.
- **Events:** `Session(LoggedOut | Restoring | LoggingIn | LoggedIn(SessionInfo))`, `Sync(Starting | Running(SlidingSync|Classic) | Offline | Stopped)`, `RoomList(Vec<ListDiff<RoomSummary>>)` (sorted by recent activity, invites included), `Timeline{room_id, diffs: Vec<ListDiff<TimelineItem>>}` (starts with `Reset`), `Pagination{room_id, state}`, `Typing{room_id, users}`, `AvatarLoaded{mxc_uri, path}`, `Error(UserError)` (non-technical kinds the UI translates).
- **Lists** are incremental: `ListDiff` mirrors `eyeball_im::VectorDiff` (`Append`, `Clear`, `PushFront/Back`, `PopFront/Back`, `Insert`, `Set`, `Remove`, `Truncate`, `Reset`); apply the diffs of one event in order (`ListDiff::apply` is the reference). Items carry stable IDs (`RoomSummary::room_id`, `TimelineItem::id`, which survives local echo → remote). Message texts are `Text`, whose `Debug` prints only the length, so `?event` logging never leaks content.
- **Sync:** sliding sync (`SyncService` + `RoomListService`, offline mode) if `/versions` announces MSC4186, else classic `/sync` with lazy-loaded members, own sorting and a diffing room list. Only the open room has a `Timeline`; sliding sync subscribes to just that room.
- **Storage:** `<data>/session.json` (store ID, user ID, homeserver URL; no secrets); `<data>/stores/<store_id>/` SQLite state/crypto/event-cache stores encrypted with a random 256-bit passphrase; keyring entry service `Ferrolattice`, account `<store_id>`, holds JSON `{passphrase, auth}` (access/refresh tokens), rewritten on token refresh. Avatars: `<cache>/avatars/<server>_<media-id>.<ext>` (96 px thumbnails, SDK media cache bypassed, max. 4 parallel downloads). Logout/RemoveSession/expired token delete keyring entry, store, `session.json` and avatar cache; stores without session (failed or cancelled logins, Windows file locks) are removed on the next start. Linux needs a running Secret Service (GNOME Keyring, KWallet); otherwise `UserError::KeyringUnavailable`.
- **Tests:** unit tests use `BackendConfig::in_dir(tmp)` with in-memory secrets, never the real keyring or data dir. Integration tests (`tests/integration.rs`, `#[ignore]`d) run the backend against Continuwuity from `docker/compose.yml` and cover homeserver check, password login (and wrong password cleanup), restore after restart, logout, room list ordering by activity, invite accept/decline, open room, send with Markdown, local echo keeping its ID in the remote echo, back-pagination to the room start, typing, mark as read. Not automated: browser login (OAuth/SSO) and the real OS keyring. Compose env vars use the `CONTINUWUITY_` prefix; the image lacks the `openreg` feature, so the tests register through a static registration token, and `CONTINUWUITY_ADMIN_EXECUTE` creates the bootstrap account (otherwise the server accepts only a one-time token from its log until a first user exists).

### Slint configuration

`slint` is used with `default-features = false` and features `std`, `compat-1-2`, `backend-winit` (Wayland + X11 on Linux, Win32 on Windows), `renderer-software`, `accessibility`.

Renderer choice: **Slint's software renderer**. It loads no OpenGL/Vulkan driver (GPU driver stacks typically add tens of MB of RSS per process), adds the least binary size, and needs no Skia download or C++ toolchain at build time. It redraws only dirty regions, which fits a mostly static chat UI. Measured with the empty window on Linux/Wayland: ≈ 24 MB RSS (release), ≈ 42 MB (debug); release binary ≈ 16 MB. Trade-off: rendering is CPU-bound, so very large/HiDPI windows and fast scrolling cost more CPU. If scrolling in big rooms (Prompt 11) turns out too slow, try `renderer-skia-software` or `renderer-femtovg` behind a feature and measure RAM before switching.

Features deliberately off for now, enable them when the step needs them: `system-tray` (Prompt 7), `image-default-formats` (PNG/JPEG decoding for avatars and media, Prompt 2/5).

### i18n

All user-visible strings in `.slint` use `@tr("…")`; English is the source language. `build.rs` bundles translations at compile time (`with_bundled_translations("lang")`), so no `.mo` files are installed and Windows works the same as Linux. At startup Slint picks the language from the system locale (falls back to English). Default translation context is the component name (`msgctxt "MainWindow"`). To add or update strings: run `slint-tr-extractor ui/*.slint -o ferrolattice-app.pot` in `crates/ferrolattice-app` (`cargo install slint-tr-extractor`) and merge into `lang/de/LC_MESSAGES/ferrolattice-app.po` with `msgmerge --update`. Strings from Rust that reach the UI must be passed through Slint as well (or translated there), never hard-coded.

## Code rules

- No `unwrap`/`expect`/`panic!` in `ferrolattice-core` (enforced by `#![deny(...)]` in its `lib.rs`); errors via `thiserror` (libraries) / `anyhow` (binary).
- `clippy::pedantic` must be clean (set to `warn` in `[workspace.lints]`, CI turns warnings into errors). `unsafe_code` is denied workspace-wide (not `forbid`, because Slint's generated code needs a local `allow`).
- `ferrolattice-core` needs tests; Matrix integration tests (`crates/ferrolattice-core/tests/integration.rs`, all `#[ignore]`d so `cargo test --workspace` needs no Docker) run against Continuwuity (Conduit successor, starts in ~1 s, supports sliding sync) from `docker/compose.yml`.
- Never log message contents, tokens or keys.

## Commands

CI (`.github/workflows/ci.yml`) runs fmt on ubuntu, and clippy + tests on `ubuntu-latest` and `windows-latest` (rust-cache, `--locked`).

```sh
cargo run -p ferrolattice-app                 # start the app (binary: target/debug/ferrolattice)
RUST_LOG=debug cargo run -p ferrolattice-app  # with debug logs (stderr, tracing EnvFilter syntax)
cargo run -p ferrolattice-app -- --theme-demo  # design-token demo page
cargo run -p ferrolattice-app --features ferrolattice-core/mock   # with mock data (feature still empty)
cargo build --release -p ferrolattice-app     # optimized binary: target/release/ferrolattice(.exe)
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings   # pedantic comes from [workspace.lints]
cargo test --workspace
cargo test -p ferrolattice-core <test_name>   # single test
docker compose -f docker/compose.yml up -d    # test homeserver on 127.0.0.1:6167 (tmpfs, open registration)
FERROLATTICE_TEST_HOMESERVER=http://localhost:6167 \
  cargo test -p ferrolattice-core --test integration -- --ignored --test-threads=1
docker compose -f docker/compose.yml down
```

Release profile (in root `Cargo.toml`): `lto = "fat"`, `codegen-units = 1`, `strip = true`, `opt-level = 3`. Release builds on Windows use the GUI subsystem (no console window); debug builds keep the console for logs. Packaging targets (Prompt 10): Windows .msi (cargo-wix) and portable .exe; Linux AppImage, .deb (cargo-deb), Flatpak (portals instead of broad permissions), AUR PKGBUILDs.

### Build prerequisites

- **Rust:** stable ≥ 1.96 (via rustup), with `rustfmt` and `clippy`.
- **Linux, build time:** a C compiler (`gcc`/`clang`, for the bundled SQLite and `aws-lc-sys`), `pkg-config`, fontconfig dev headers. Debian/Ubuntu: `sudo apt install build-essential pkg-config libfontconfig1-dev libfreetype-dev libxkbcommon-dev`; Fedora: `sudo dnf install gcc pkgconf-pkg-config fontconfig-devel freetype-devel libxkbcommon-devel`; Arch: `sudo pacman -S base-devel fontconfig freetype2 libxkbcommon`.
- **Linux, runtime:** `libxkbcommon` plus either a Wayland compositor (`libwayland-client`) or X11 (`libX11`, `libxcb`, `libxkbcommon-x11`); these are `dlopen`ed, not linked. Without `WAYLAND_DISPLAY` winit falls back to X11.
- **Windows:** Rust MSVC toolchain (`x86_64-pc-windows-msvc`) with Visual Studio Build Tools ("Desktop development with C++" workload, provides the C compiler and Windows SDK). `aws-lc-sys` (TLS for matrix-sdk) may additionally need CMake on Windows; it uses prebuilt NASM objects, so NASM is not required. No other system libraries (SQLite is bundled).
