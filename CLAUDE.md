# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project status

Ferrolattice is a lightweight open-source Matrix client in pure Rust for Windows and Linux, with a layout modeled on WhatsApp Desktop but its own identity. Check the current branch and worktrees for implementation progress. The roadmap is `Ferrolattice-Prompts.md` (German): numbered prompts 0–11 that are executed in order, each step compiled and tested before the next begins. Read it before starting any step; it is the source of truth for scope.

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
  - `ui/main.slint` — `MainWindow`: start screen / `SetupWizard` / `LoginPage` / `Chats` (two columns, one column below 700 px; left column 300–480 px, dragged at its right edge), banners for offline and errors; compiled by `build.rs` via `slint-build`. Other files: `state.slint` (global `AppState`: all data and callbacks between UI and Rust), `models.slint` (`RoomRow`, `TimelineRow`), `chat_list.slint` (header, search, chips, `ListView` of `RoomItem`, `Ticks`), `chat_view.slint` (chat header, empty state, invite pane), `timeline.slint` (bubbles, grouping, date dividers, scrolling), `composer.slint` (Enter sends, Shift+Enter newline), `login.slint` (`LoginPage`: shared between the wizard and subsequent sign-ins), `controls.slint` (own path icons in `Icons`, `Icon`, `IconButton`, `Button`, `Avatar` with initials fallback, `TextField`), `errors.slint` (`UserError` code → translated text), `components.slint`/`globals.slint` (theme).
  - `src/main.rs` — creates the window, spawns the backend, `state::install`, runs the event loop, shuts the backend down.
  - `src/bridge.rs` — thread `ferrolattice-ui-bridge`: `blocking_recv()` on the event channel, then `invoke_from_event_loop` → `state::with(|ui| ui.apply(event))`.
  - `src/state.rs` — thread-local `Ui` (UI thread only): owns the `BackendHandle`, the models and all `AppState` callbacks (user actions → `Command`s). New UI reactions to events go into `Ui::apply`. `src/lists.rs` — `ListState`: applies `ListDiff`s one by one to a `VecModel` plus a plain mirror (`meta`: sender for grouping, avatar URL); no rebuild except `Reset`; after a diff only the neighbours' `first/last-in-group` flags are recomputed. The room list model is wrapped in a Slint `FilterModel` (chips + search, `reset()` on change). `src/convert.rs` core structs → rows, `src/format.rs` local time/date (chrono), `src/errors.rs` `UserError` → code, `src/wallpaper.rs`, `src/theme.rs`.
  - Timeline scrolling: the `ListView` knows only laid-out row heights, so `Timeline` re-scrolls to the bottom ~20× every 60 ms after `AppState.scroll-token` is bumped (Reset, own message, new message while at the bottom). Rows prepended before the visible range keep their position (Slint shifts its offset). Back-pagination is requested from `Timeline` when less than 600 px remain above (`load-older`).
  - Row components must stay cheap: flat structs, no per-row models, `if` instead of nested components where possible. Strings that depend on state (previews, date labels, system lines) are chosen in Slint from an int kind so they stay translatable.
  - `lang/<lang>/LC_MESSAGES/ferrolattice-app.po` — gettext translations (see i18n below).
- `crates/ferrolattice-core` — Matrix backend; **no UI code, no Slint dependency**.
  - `src/message.rs` — the whole UI-facing API (details below). `Command`/`Event` are `#[non_exhaustive]`; extend them for every new feature instead of adding side channels. All payloads are plain owned structs (no SDK types), so the UI crate does not depend on `matrix-sdk`.
  - `src/backend.rs` — `spawn()` (platform dirs + OS keyring) / `spawn_with(BackendConfig)` → `(BackendHandle, EventReceiver)`: current-thread tokio runtime on thread `ferrolattice-backend`; main loop `select!`s commands and results of spawned tasks (login, restore). Network work runs in spawned tasks, so the loop stays responsive. Channels are unbounded mpsc. Event order: `Ready`, then `Session(..)`, …, `Stopped` last; the command channel is closed before `Stopped`. `BackendHandle::shutdown()` (or `Drop`) sends `Shutdown` and joins the thread.
  - `src/session.rs` — discovery, password / OAuth 2.0 / legacy-SSO login, persist, restore, wipe. `src/room_list.rs` (sliding + classic room list), `src/room.rs` (open room: timeline, typing, pagination, sending), `src/convert.rs` (SDK → UI structs), `src/avatars.rs`, `src/config.rs` (`BackendConfig`, `SecretStorage`), `src/text.rs` (`Text`/`Secret`: `Debug` hides content), `src/error.rs` (`CoreError` → `UserError`).
  - `matrix-sdk` features: default + `bundled-sqlite` (no system SQLite on Windows), `markdown`, `sso-login` (localhost redirect listener, used for OAuth too).
  - `src/mock.rs` (feature `mock`): `spawn()` starts a mock backend instead of the real one, same `Command`/`Event` types, so the UI cannot tell. 28 generated rooms (incl. 2 invites, muted, unread), room "Large archive" with 10,000 messages (newest 60 on open, older ones via `PaginateBackwards`, as `PushFront` diffs). Sending shows a local echo that turns sent after 0.6 s; a text containing "fail" ends in `SendState::Failed` (test retry); in most rooms somebody answers after a typing indicator. No network, keyring or disk access.
- `crates/ferrolattice-theme` — color schemes, no UI dependency (deps: `serde`, `toml`, `dark-light`). Six schemes (`rust`, `petrol`, `violet`, `blue`, `forest`, `graphite`) as TOML in `schemes/`, each with `[light]` and `[dark]` palettes of 12 `#RRGGBB` tokens (format documented in the `lib.rs` module docs), embedded via `include_str!`. API: `builtin()`, `Scheme::parse` (strict: unknown/missing keys rejected), `Mode {System, Light, Dark}`, `system_is_dark()`, `lattice_path()` (SVG path of the chat wallpaper). Unit tests check that every scheme parses and that text-primary/-secondary on background/surface/sidebar/bubbles and accent-text on accent/badge reach WCAG AA (4.5:1); keep them green when changing colors.
  - **Add a scheme:** copy a file in `schemes/`, new unique `id`, change colors, add it to `BUILTIN_SOURCES` in `lib.rs` (and bump the count in the test). The contrast test tells you which colors to fix.
  - App side: `crates/ferrolattice-app/src/theme.rs` copies the resolved palette into the Slint global `Theme` (`ui/globals.slint`, also holds typography, 4 px spacing `space-N`, radii, bubble tail size), so scheme and System/Light/Dark switch at runtime. System dark mode is polled every 5 s while mode is System. The settings store persists the scheme ID and appearance mode. Components in `ui/components.slint` (`ChatWallpaper`, `Bubble` with optional tail, `ChipButton`, `UnreadBadge`). The wallpaper is a 144x48 tile drawn in `src/wallpaper.rs` and repeated by an `Image` (a window-sized `Path` was far too slow in the software renderer); `lattice_path` stays in the theme crate but is unused. Always use `Theme.*` tokens in UI, never literal colors (avatar colors are mixes of accent and text-secondary).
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

### Spaces and threads (Prompt 8)

- **Core:** `spaces.rs` builds the tree of joined spaces from `m.space.child` state (pure `build_tree`: parents first, cycles cut, `room_ids` = all rooms below, nested spaces keep `parent_id`/`depth`) and emits `Event::Spaces` after each sync change (debounced, only when changed). Joined spaces are not in the room list (filtered); space invites are not surfaced. `Command::BrowseSpace` → `Event::SpaceChildren` (SDK `SpaceRoomList` hierarchy pages), `Command::JoinSpaceRoom{room_id, via}` → `Event::SpaceRoomJoined` (also works for public spaces).
- **Threads:** the client is built with `ThreadingSupport::Enabled`; the room timeline uses `TimelineFocus::Live{hide_threaded_events: true}`, so replies are hidden and the root carries `MessageItem::thread_replies`. `OpenThread{room_id, root_event_id}` opens the only extra `Timeline` (`TimelineFocus::Thread`, kept in `Session::thread`, dropped on `CloseThread`/room change) and streams `Event::ThreadTimeline` (root first). `SendThreadText`, `MarkThreadAsRead` (threaded receipt), `LoadThreads` → `Event::ThreadList` (SDK `ThreadListService` one-shot snapshot; `unread` = newest reply not own and not covered by the user's threaded receipt). New `UserError`s: `JoinFailed`, `SpaceUnavailable`, `ThreadUnavailable`.
- **UI:** `space_bar.slint` (64 px bar left of the chat list when spaces exist; "All chats" on top, nested spaces fold under their parent), selection filters the room `FilterModel` via `FilterSpec.space_rooms`; "Find chats" in the list opens `BrowseDialog` (overlays.slint). `thread_panel.slint`: thread list and one thread plus reply box, 380 px right of the chat; it replaces the chat (with back button) in single-column mode or when the window is narrower than bar + list + 720 px. Bubbles show "N replies" (opens the thread; menu entry "Reply in thread"), unread markers on bubble, thread list rows and the header button. Rust: `state/spaces.rs`, `state/threads.rs` (thread rows use their own `ListState`; thread list is refreshed 1.5 s after a thread root changed).
- **Mock:** 3 spaces (one nested, "Neighbourhood" > "Neighbourhood events"), unjoined rooms to join in the browser, thread roots in generated rooms (every 23rd text message), thread send/echo/answer. Real-server test: `spaces_hierarchy_filter_join_and_threads` in `tests/integration.rs`.

### Appearance, wallpaper, icon, loading indicators

- **Appearance controls** (`ui/appearance.slint`, `AppearancePanel`) are shared by wizard step 1 (first page, with language) and the Settings page (`ui/settings.slint`, opened from the chat list menu via `Setup.settings-open`). They read `Theme` and call the global `Appearance` (`appearance_state.slint`); `src/theme.rs` answers (preset, light/dark, custom colors, wallpaper kind/strength), applies at once and saves 400 ms later. Option groups used by both (language, notifications, desktop) live in `settings_parts.slint`; add new options there so wizard and Settings stay in sync.
- **Custom scheme:** `ferrolattice_theme::CustomScheme` (accent + optional bubble/background overrides) derives all tokens from the accent's hue/saturation and nudges colors until WCAG AA holds (tests with extreme inputs). Stored in `preferences.json` (`scheme: "custom"`, `custom`, `wallpaper`, `wallpaper_strength`, `start_minimized`). Slint color pickers use HSV sliders (`Colors.hsv`), the one place with non-theme colors.
- **Wallpaper** (`src/wallpaper.rs`): doodles (own line motifs: crystals, leaves, bubbles, sparkles, plane...), lattice, gradient (Slint gradient from `Theme.chat-gradient-*`), plain. Doodle/lattice tiles are rendered at the window scale factor (polled every second) and drawn by `ChatWallpaper` as a grid of `Image`s at logical tile size (Slint's own tiling would enlarge hi-res tiles).
- **Loading:** use `Spinner`/`BusyLine`/`ChatListSkeleton` from `controls.slint` instead of status texts; the text goes into `accessible-label`/`-description`. `Switch`/`SwitchRow` are the only on/off controls (fixed 44x24).
- **App icon / app ID:** ID `io.github.leotrax3d.Ferrolattice` (`slint::set_xdg_app_id` in `main.rs`: Wayland `app_id`, X11 class). Sources in `assets/icons/` (SVG, PNG 16-512, `.ico`), desktop entry `assets/io.github.leotrax3d.Ferrolattice.desktop`. The window `icon` is set in `main.slint`, the tray uses `ferrolattice-32.png`. **On Wayland the compositor ignores window icons**: it takes the icon from the installed `.desktop` file (matching app ID) plus the icon theme. To test locally:
  ```sh
  install -Dm644 assets/io.github.leotrax3d.Ferrolattice.desktop ~/.local/share/applications/io.github.leotrax3d.Ferrolattice.desktop
  for s in 16 24 32 48 64 128 256 512; do install -Dm644 assets/icons/ferrolattice-$s.png ~/.local/share/icons/hicolor/${s}x${s}/apps/io.github.leotrax3d.Ferrolattice.png; done
  install -Dm644 assets/icons/io.github.leotrax3d.Ferrolattice.svg ~/.local/share/icons/hicolor/scalable/apps/io.github.leotrax3d.Ferrolattice.svg
  gtk-update-icon-cache -f ~/.local/share/icons/hicolor 2>/dev/null; update-desktop-database ~/.local/share/applications 2>/dev/null
  ```
  Put `ferrolattice` on `PATH` (or edit `Exec=`), restart the app. The autostart entry (`~/.config/autostart/io.github.leotrax3d.Ferrolattice.desktop`) uses the same ID.

### First run

The five steps (appearance + language, account, security, notifications and startup, done) live in `ui/setup.slint`. The `Setup` global in `setup_state.slint` connects them to `src/settings.rs`. Preferences live in the platform configuration directory (`preferences.json`) and must never include credentials. Mock and theme-demo runs use temporary settings. Reopen the wizard from Security & devices. Registration through the browser requires a server advertising OAuth `prompt=create`. Notification and autostart preferences are stored for the desktop integration in Prompt 7.

### Desktop integration (Prompt 7)

- **Core** (`notifications.rs`): the SDK notification handler (push rules, both sync modes) emits `Event::Notification{room_id, sender, body: Text, avatar, sound}`; only recent, joined-room, non-own messages, de-duplicated. `Command::SetMuted{room_id, muted}` edits the room push rule (room list rows follow via `is_muted`), `Command::QuickReply{room_id, body}` sends plain text without opening the timeline. The mock emits matching notifications. Integration test `desktop_push_rules_and_quick_reply` in `tests/e2ee.rs`.
- **App**: `state/desktop.rs` (`Desktop`: window lifetime, close-to-tray, 200 ms poll timer, notification policy: no alert for the focused open chat, Do not disturb, preview off shows "New message"; unread badge = sum of unread of non-muted rooms), `tray.rs` (Linux: `ksni` StatusNotifierItem on its own thread; Windows: `tray-icon`; the count is drawn into the icon, no tray host means the window stays normal), `notifications.rs` (Linux: `zbus` to org.freedesktop.Notifications with inline-reply capability, portal `org.freedesktop.portal.Notification` under Flatpak or as fallback; Windows: WinRT toast with reply box; worker thread, generation counter drops stale clicks after logout), `autostart.rs` (Windows Run key, Linux `~/.config/autostart/ferrolattice.desktop`, Flatpak: `ashpd` Background portal; only runs on an explicit toggle, never in tests/mock), `instance.rs` (per-user file lock; a second start creates an `activate` marker and exits, the first instance raises its window). `--minimized` starts hidden in the tray. Preferences: `close_to_tray` next to the notification options (`Setup` global). Chat header bell button mutes/unmutes the open chat. Windows code is compile-checked only (no Windows runner here).

### Encryption and attachments

- `message/crypto.rs` defines the typed crypto protocol. `crypto.rs` and `verification.rs` handle device trust, backup, recovery and emoji verification. The UI uses `state/security.rs`, `security_state.slint` and `security.slint`. Keep SAS emoji rows separate from picker rows. Recovery key exports require a new file and use mode 0600 on Unix.
- `media.rs` in core handles SDK media encryption, thumbnails and downloads. The app receives local paths. Treat the media cache as private, since it contains decrypted files. Keep logout cleanup intact. Audio capture and playback use cpal, with Ogg Opus and waveform handling in `voice.rs`. Linux builds need ALSA development headers.
- `media_actions.rs` connects the composer, timeline and overlays to media commands. Use `mock_media.rs` for offline scenarios. Real encryption tests require the local homeserver.

### Slint configuration

`slint` is used with `default-features = false` and features `std`, `compat-1-2`, `backend-winit` (Wayland + X11 on Linux, Win32 on Windows), `renderer-software`, `accessibility`.

Renderer choice: **Slint's software renderer**. It loads no OpenGL/Vulkan driver (GPU driver stacks typically add tens of MB of RSS per process), adds the least binary size, and needs no Skia download or C++ toolchain at build time. It redraws only dirty regions, which fits a mostly static chat UI. Measured with the empty window on Linux/Wayland: ≈ 24 MB RSS (release), ≈ 42 MB (debug); release binary ≈ 16 MB. Trade-off: rendering is CPU-bound, so very large/HiDPI windows and fast scrolling cost more CPU. If scrolling in big rooms (Prompt 11) turns out too slow, try `renderer-skia-software` or `renderer-femtovg` behind a feature and measure RAM before switching.

`image-default-formats` is on (PNG/JPEG avatars). Feature deliberately off until needed: `system-tray` (Prompt 7). `std-widgets` is used only for `ListView`.

### i18n

All user-visible strings in `.slint` use `@tr("…")`; English is the source language. `build.rs` bundles translations at compile time (`with_bundled_translations("lang")`), so no `.mo` files are installed and Windows works the same as Linux. At startup Slint picks the language from the system locale (falls back to English). Default translation context is the component/global name (`msgctxt "RoomItem"`; texts chosen by int kind live in the globals `Errors` and `Texts`). To add or update strings: run `slint-tr-extractor ui/*.slint -o ferrolattice-app.pot` in `crates/ferrolattice-app` (`cargo install slint-tr-extractor`) and merge into `lang/de/LC_MESSAGES/ferrolattice-app.po` with `msgmerge --update`. Strings from Rust that reach the UI must be passed through Slint as well (or translated there), never hard-coded.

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
cargo run -p ferrolattice-app --features ferrolattice-core/mock   # mock backend: fake rooms, 10,000-message room, no login needed
cargo build --release -p ferrolattice-app     # optimized binary: target/release/ferrolattice(.exe)
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings   # pedantic comes from [workspace.lints]
cargo test --workspace
cargo test -p ferrolattice-core <test_name>   # single test
docker compose -f docker/compose.yml up -d    # test homeserver on 127.0.0.1:6167 (tmpfs, open registration)
FERROLATTICE_TEST_HOMESERVER=http://localhost:6167 \
  cargo test -p ferrolattice-core --test integration --test e2ee -- --ignored --test-threads=1
docker compose -f docker/compose.yml down
```

Release profile (in root `Cargo.toml`): `lto = "fat"`, `codegen-units = 1`, `strip = true`, `opt-level = 3`. Release builds on Windows use the GUI subsystem (no console window); debug builds keep the console for logs. Packaging targets (Prompt 10): Windows .msi (cargo-wix) and portable .exe; Linux AppImage, .deb (cargo-deb), Flatpak (portals instead of broad permissions), AUR PKGBUILDs.

### Build prerequisites

- **Rust:** stable ≥ 1.96 (via rustup), with `rustfmt` and `clippy`.
- **Linux, build time:** a C compiler (`gcc`/`clang`, for the bundled SQLite and `aws-lc-sys`), `pkg-config`, fontconfig dev headers. Debian/Ubuntu: `sudo apt install build-essential pkg-config libfontconfig1-dev libfreetype-dev libxkbcommon-dev libasound2-dev`; Fedora: `sudo dnf install gcc pkgconf-pkg-config fontconfig-devel freetype-devel libxkbcommon-devel alsa-lib-devel`; Arch: `sudo pacman -S base-devel fontconfig freetype2 libxkbcommon alsa-lib`.
- **Linux, runtime:** `libxkbcommon` plus either a Wayland compositor (`libwayland-client`) or X11 (`libX11`, `libxcb`, `libxkbcommon-x11`); these are `dlopen`ed, not linked. Without `WAYLAND_DISPLAY` winit falls back to X11.
- **Windows:** Rust MSVC toolchain (`x86_64-pc-windows-msvc`) with Visual Studio Build Tools ("Desktop development with C++" workload, provides the C compiler and Windows SDK). `aws-lc-sys` (TLS for matrix-sdk) may additionally need CMake on Windows; it uses prebuilt NASM objects, so NASM is not required. No other system libraries (SQLite is bundled).
