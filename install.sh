#!/bin/sh
# Installs The Box for the current user. Run it from the unpacked folder.
set -eu
cd "$(dirname "$0")"

data=${XDG_DATA_HOME:-$HOME/.local/share}
app=$data/the-box
mkdir -p "$app" "$data/applications" "$HOME/.local/bin" "$data/icons/hicolor/scalable/apps"
install -m755 the-box "$app/"
install -m644 the-box.svg "$data/icons/hicolor/scalable/apps/"
ln -sfn "$app/the-box" "$HOME/.local/bin/the-box"
# The launcher of the earlier version that ran on Chrome.
rm -f "$data/applications/the-box.desktop"
cat > "$data/applications/com.thebox.app.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=The Box
Comment=Xbox Cloud Gaming and Remote Play, with games at 30 FPS shown at 60
Exec="$app/the-box"
Icon=the-box
StartupWMClass=com.thebox.app
Terminal=false
Categories=Game;
StartupNotify=true
Keywords=xbox;xcloud;remote play;gaming;streaming;
DESKTOP
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$data/applications" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1 && [ -d "$data/icons/hicolor" ]; then
    gtk-update-icon-cache -f -t "$data/icons/hicolor" || true
fi
"$app/the-box" --check
