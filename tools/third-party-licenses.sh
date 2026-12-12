#!/bin/sh
# Regenerates THIRD-PARTY-LICENSES.html for all Rust dependencies of the app.
# Needs cargo-about: cargo install cargo-about --locked --features cli
set -eu
cd "$(dirname "$0")/.."
cargo about generate --locked --workspace about.hbs -o THIRD-PARTY-LICENSES.html
