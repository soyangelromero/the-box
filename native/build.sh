#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.local/share/mise/shims:$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="$(realpath -m "$HOME/.cache/the-box-native")"
nice -n 19 ionice -c 3 cargo build --release --locked -j 1
out=$(realpath -m "$PWD/../../the-box-native-omarchy-x86_64.tar.gz")
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
app=$stage/the-box-native-omarchy
mkdir -p "$app"
install -m755 "$CARGO_TARGET_DIR/release/the-box-native" install.sh "$app/"
install -m644 ../linux/the-box.svg README.md ../LICENSE "$app/"
install -m644 assets/fonts/OFL.txt "$app/LICENSE-SELAWIK.txt"
install -m644 assets/FLUENT-ICONS-LICENSE.txt "$app/LICENSE-FLUENT-ICONS.txt"
tar --owner=0 --group=0 -C "$stage" -czf "$out" the-box-native-omarchy
sha256sum "$out"
