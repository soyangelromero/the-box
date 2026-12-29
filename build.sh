#!/usr/bin/env bash
# Builds The Box and packs it, ready to install, next to this folder.
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.local/share/mise/shims:$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/the-box-build}"
nice cargo build --release --locked
out=$(realpath -m "${1:-..}/the-box-linux-x86_64.tar.gz")
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
app=$stage/the-box
mkdir -p "$app"
install -m755 "$CARGO_TARGET_DIR/release/the-box" install.sh "$app/"
install -m644 assets/the-box.svg README.md LICENSE "$app/"
install -m644 assets/fonts/OFL.txt "$app/LICENSE-SELAWIK.txt"
install -m644 assets/FLUENT-ICONS-LICENSE.txt "$app/LICENSE-FLUENT-ICONS.txt"
install -m644 vendor/tinyasr/LICENSE "$app/LICENSE-TINYASR.txt"
tar --owner=0 --group=0 -C "$stage" -czf "$out" the-box
sha256sum "$out"
