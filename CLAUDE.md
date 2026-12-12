# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project status

Ferrolattice is a lightweight open-source Matrix client in pure Rust for Windows and Linux, with a layout modeled on WhatsApp Desktop but its own identity. **No code exists yet.** The roadmap is `Ferrolattice-Prompts.md` (German): numbered prompts 0–11 that are executed in order, each step compiled and tested before the next begins. Read it before starting any step; it is the source of truth for scope.

`WA/` holds WhatsApp Desktop screenshots (gitignored) that serve as the **design reference** for layout, spacing, proportions and interaction patterns: look at them when building UI. They contain real contact names and messages, so never commit them or copy their text into code, mock data or docs. Ferrolattice keeps its own identity: own colors, logo, icons and chat wallpaper; no WhatsApp branding or assets.

## Fixed tech stack (do not change without asking)

- **UI:** Slint (`.slint` files), software/Skia renderer for low RAM. No web UI, Tauri or Electron.
- **Matrix:** `matrix-sdk` + `matrix-sdk-ui` (RoomListService with sliding sync, Timeline API), SQLite store encrypted with a passphrase kept in the OS keyring (`keyring` crate).
- **Async:** tokio on its own backend thread.
- **i18n:** German + English via Slint `@tr()` and gettext `.po` files. All user-facing strings must be translatable and understandable to non-technical users.
- **Targets:** < 150 MB RAM idle, fast startup, small binary. Weigh binary size and RAM cost of every new dependency.

## Planned architecture

Cargo workspace:

- `crates/ferrolattice-app` — binary and all Slint UI.
- `crates/ferrolattice-core` — Matrix backend; **no UI code**. A `mock` feature supplies fake data (used for the layout before real Matrix is wired in, and for scroll tests with 10,000 messages).
- `crates/ferrolattice-theme` — color schemes. Schemes are TOML files (light + dark variant each) so the community can contribute; exposed to Slint as a `Theme` global with semantic tokens (background, surface, sidebar, bubble-outgoing/incoming, text-primary/secondary, accent, accent-text, divider, unread-badge, chat-wallpaper-pattern). Light/dark follows the system by default, overridable, switchable at runtime.

UI and backend communicate **only** through typed Commands/Events over mpsc channels; the backend pushes UI updates via `slint::invoke_from_event_loop`. Calls (MatrixRTC/LiveKit) go behind a Cargo feature `calls` so a build without them exists.

## Code rules

- No `unwrap` in the backend; errors via `thiserror` (libraries) / `anyhow` (binary).
- `clippy::pedantic` must be clean.
- `ferrolattice-core` needs tests; Matrix integration tests run against a local Conduit/Synapse container via `docker compose` in the repo.
- Never log message contents, tokens or keys.

## Commands

Once the workspace exists (standard Cargo; CI runs these on `ubuntu-latest` and `windows-latest`):

```sh
cargo run -p ferrolattice-app                 # start the app
cargo run -p ferrolattice-app --features ferrolattice-core/mock   # with mock data
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings -W clippy::pedantic
cargo test --workspace
cargo test -p ferrolattice-core <test_name>   # single test
```

Release profile (planned): `lto = "fat"`, `codegen-units = 1`, `strip = true`, `opt-level = 3`. Packaging targets: Windows .msi (cargo-wix) and portable .exe; Linux AppImage, .deb (cargo-deb), Flatpak (portals instead of broad permissions), AUR PKGBUILDs.

Update this file with the real commands and structure as soon as Prompt 0 is done.
