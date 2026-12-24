#!/bin/sh
set -eu
cd "$(dirname "$0")"

has_browser=0
for bin in /opt/google/chrome/chrome /usr/lib/chromium/chromium; do
  if [ -x "$bin" ]; then
    has_browser=1
    break
  fi
done
if [ "$has_browser" -eq 0 ]; then
  for cmd in google-chrome-stable google-chrome chromium chromium-browser; do
    if command -v "$cmd" >/dev/null 2>&1; then
      has_browser=1
      break
    fi
  done
fi
if [ "$has_browser" -eq 0 ]; then
  echo "Install Google Chrome or Chromium first (e.g. sudo pacman -S --needed chromium)" >&2
  exit 1
fi

data=$HOME/.local/share
app=$data/the-box
mkdir -p "$app" "$data/applications" "$HOME/.local/bin" "$data/icons/hicolor/scalable/apps"
install -m755 the-box "$app/"
rm -rf "$app/extension"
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
