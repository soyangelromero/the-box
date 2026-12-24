#!/bin/sh
set -eu
cd "$(dirname "$0")"
command -v chromium >/dev/null || { echo "Install Chromium first: sudo pacman -S --needed chromium" >&2; exit 1; }
data=$HOME/.local/share
app=$data/the-box
mkdir -p "$app/extension" "$data/applications" "$HOME/.local/bin" "$data/icons/hicolor/scalable/apps"
install -m755 the-box "$app/"
install -m644 extension/* "$app/extension/"
install -m644 the-box.svg "$data/icons/hicolor/scalable/apps/"
ln -sfn "$app/the-box" "$HOME/.local/bin/the-box"
cat > "$data/applications/the-box.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=The Box
Comment=Xbox Cloud Gaming and Remote Play
Exec="$app/the-box"
Icon=the-box
StartupWMClass=the-box
Terminal=false
Categories=Game;
DESKTOP
"$app/the-box" --check
