#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
export CARGO_TARGET_DIR="$(realpath -m "$HOME/.cache/the-box-linux")"
cargo build --release --locked
out=$(realpath -m "$PWD/../../the-box-omarchy-x86_64.tar.gz")
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
app=$stage/the-box-omarchy
mkdir -p "$app/extension"
install -m755 "$CARGO_TARGET_DIR/release/the-box" install.sh "$app/"
install -m644 the-box.svg README.md ../LICENSE "$app/"
install -m644 extension/* "$app/extension/"
for file in i18n.js the_box_core.js overlay_ui.js; do
  sed -e 's/window\.ipc/window.__THE_BOX_LINUX__/g' \
      -e 's/WebView2/Chromium/g' -e 's/Windows/Linux/g' \
      -e '/^    return wrap;$/i\    window.__THE_BOX_LINUX__.prepare(wrap);' \
      -e 's/^    descSectionGeneral:.*/    descSectionGeneral: ["Idioma de la aplicación y del portal.", "App and portal languages.", "Idioma do aplicativo e do portal."],/' \
      -e 's/^    descSectionPerf:.*/    descSectionPerf: ["HUD e historial de conexión.", "HUD and connection history.", "HUD e histórico de conexão."],/' \
      -e 's/^    descSectionController:.*/    descSectionController: ["Teclado, ratón y mando.", "Keyboard, mouse and controller.", "Teclado, mouse e controle."],/' \
      "../assets/js/$file" > "$app/extension/$file"
done
grep -q '__THE_BOX_LINUX__.prepare' "$app/extension/overlay_ui.js"
tar --owner=0 --group=0 -C "$stage" -czf "$out" the-box-omarchy
sha256sum "$out"
