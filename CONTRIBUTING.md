# Contributing to Ferrolattice

Thanks for helping! Bug reports, translations and pull requests are welcome.
For security problems, please follow [SECURITY.md](SECURITY.md) instead of
opening a public issue.

## Building

You need Rust 1.96 or newer (via [rustup](https://rustup.rs)) with `rustfmt`
and `clippy`, plus the system packages listed in the
[README](README.md#build-from-source).

```sh
cargo run -p ferrolattice-app                                   # the app
cargo run -p ferrolattice-app --features ferrolattice-core/mock # fake data, no account needed
cargo run -p ferrolattice-app -- --theme-demo                   # design tokens
```

The mock backend is the easiest way to work on the interface: it has many
chats, a room with 10,000 messages, spaces, threads and media, and never
touches the network, your keyring or your files.

`CLAUDE.md` describes the architecture in detail (crates, UI/backend
messages, storage, i18n).

## Checks

Run these before opening a pull request; CI runs the same:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy -p ferrolattice-core --all-targets --features mock --locked -- -D warnings
cargo test --workspace --locked
cargo deny check        # licenses, advisories, sources (cargo install cargo-deny)
```

The Matrix integration tests are ignored by default and need a local
homeserver from `docker/compose.yml`:

```sh
docker compose -f docker/compose.yml up -d --wait
FERROLATTICE_TEST_HOMESERVER=http://localhost:6167 \
  cargo test -p ferrolattice-core --test integration --test e2ee -- --ignored --test-threads=1
docker compose -f docker/compose.yml down
```

## Code rules

- The UI (`ferrolattice-app`, Slint) and the Matrix backend
  (`ferrolattice-core`) talk only through the typed `Command`/`Event`
  messages. `ferrolattice-core` has no UI or Slint dependency.
- No `unwrap`, `expect` or `panic!` in `ferrolattice-core`; handle errors
  explicitly (`thiserror` in libraries, `anyhow` in the app).
- `clippy::pedantic` must stay clean, and `unsafe` code is not allowed.
- **Never log message contents, passwords, tokens, keys, recovery keys or QR
  data.** Wrap user content in `Text` and secrets in `Secret` (their `Debug`
  output hides the value), and write a manual `Debug` for new structs that
  carry content.
- Use the `Theme` color tokens in `.slint` files, never literal colors.
- Weigh binary size and memory use of every new dependency; the app should
  stay below 150 MB of RAM when idle.
- Keep pull requests focused, and add tests for backend changes.

## Translations

All visible text in `.slint` files goes through `@tr("…")`, with English as
the source language. Text that Rust code passes to the UI must be
translatable as well (pick it in Slint from a number, or pass it through a
translated Slint property), never hard-coded.

To update the German translation (`cargo install slint-tr-extractor`, and
gettext for `msgmerge`/`msgfmt`):

```sh
cd crates/ferrolattice-app
slint-tr-extractor ui/*.slint -o /tmp/ferrolattice-app.pot
msgmerge --update --backup=none lang/de/LC_MESSAGES/ferrolattice-app.po /tmp/ferrolattice-app.pot
msgfmt -c --statistics -o /dev/null lang/de/LC_MESSAGES/ferrolattice-app.po
```

Then fill in the empty and `fuzzy` entries. German texts use the informal
"du" and should be easy to understand for people who are not technical.
A new language is a new folder `lang/<code>/LC_MESSAGES/` with its own
`ferrolattice-app.po`.

## License

Ferrolattice is dual-licensed under the MIT license and the Apache License,
Version 2.0, at your option. Unless you explicitly state otherwise, any
contribution you intentionally submit for inclusion in the work, as defined
in the Apache-2.0 license, shall be dual-licensed as above, without any
additional terms or conditions.
