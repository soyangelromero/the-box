#!/bin/sh
set -eu
cd "$(dirname "$0")"

data=$HOME/.local/share
app=$data/the-box-native
mkdir -p "$app" "$data/applications" "$HOME/.local/bin" "$data/icons/hicolor/scalable/apps"
install -m755 the-box-native "$app/"
install -m644 the-box.svg "$data/icons/hicolor/scalable/apps/"
ln -sfn "$app/the-box-native" "$HOME/.local/bin/the-box-native"
rm -f "$data/applications/the-box-native.desktop"
cat > "$data/applications/com.thebox.native.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=The Box Native
Comment=Native Rust Xbox Cloud Gaming and Remote Play (zero Chrome)
Exec="$app/the-box-native"
Icon=the-box
StartupWMClass=com.thebox.native
Terminal=false
Categories=Game;
StartupNotify=true
Keywords=xbox;xcloud;remote play;gaming;streaming;
DESKTOP
if command -v update-desktop-database >/dev/null 2>&1 && [ -d "$data/applications" ]; then
    update-desktop-database "$data/applications" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1 && [ -d "$data/icons/hicolor" ]; then
    gtk-update-icon-cache -f -t "$data/icons/hicolor" || true
fi
"$app/the-box-native" --check
