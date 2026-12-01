#!/bin/sh
# Writes and signs dist/latest.json for a release (the updater's manifest): the
# version's files found in the folder, with their size and SHA-256.
# The key never leaves this computer: keep a copy of it somewhere safe; without it,
# installed copies of 2moon cannot be updated any more.
#   scripts/sign-update.sh v1.0.2 [dir]
# Run it again after adding files to a release (Windows, Linux x86_64), then upload
# latest.json and latest.json.sig again.
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="${1:?usage: $0 <version> [dir]}"
OUT="${2:-$ROOT/dist}"
KEY="${MOON_UPDATE_KEY:-$HOME/.config/2moon-release/update-ed25519.key}"
cd "$ROOT"
command -v cargo >/dev/null 2>&1 || PATH="$HOME/.cargo/bin:$PATH"
cargo run --release -q -p moon-proto --example update-sign -- manifest "$KEY" "${VERSION#v}" "$OUT"
