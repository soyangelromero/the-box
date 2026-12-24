#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.local/share/mise/shims:$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="$(realpath -m "$HOME/.cache/the-box-linux")"
cargo build --release --locked
out=$(realpath -m "$PWD/../../the-box-omarchy-x86_64.tar.gz")
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
app=$stage/the-box-omarchy
mkdir -p "$app"
install -m755 "$CARGO_TARGET_DIR/release/the-box" install.sh "$app/"
install -m644 the-box.svg README.md ../LICENSE "$app/"
tar --owner=0 --group=0 -C "$stage" -czf "$out" the-box-omarchy
sha256sum "$out"
