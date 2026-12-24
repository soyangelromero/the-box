# The Box for Omarchy · experimental x86_64 build

Install Chromium with `sudo pacman -S --needed chromium`. Extract the archive,
enter the-box-omarchy and run `./install.sh` as your regular user. Launch
**The Box** from the application menu or run `~/.local/bin/the-box`.
Run `./the-box --check` to check the browser and bundled files.

The Rust executable launches system Chromium in app mode with a dedicated
profile under $XDG_DATA_HOME/the-box/profile (default ~/.local/share/the-box/profile).
It selects Wayland when WAYLAND_DISPLAY is set. Keep the extension directory
next to the executable. Google Chrome is not supported.

The bundled extension runs only on https://play.xbox.com/. It shares the Windows
client's web scripts for F9, the HUD (Ctrl+Shift+S), network history, WebRTC
recovery and Remote Play. Preferences live in site storage. Clearing site data
resets them. The page can access these settings. There is no native messaging.
Use Chromium's controller support. Classic Better xCloud, native region probes,
XInput, memory controls and Windows-specific integrations are unavailable.
Streaming, region availability and console discovery depend on the service,
browser and network. Live sessions on Omarchy still need testing.

To update, quit The Box and rerun install.sh from the new archive.
To uninstall, remove ~/.local/bin/the-box, ~/.local/share/applications/the-box.desktop,
~/.local/share/icons/hicolor/scalable/apps/the-box.svg and the installed executable
and extension under ~/.local/share/the-box. Keep the profile to retain sign-in.

From source, run `bash linux/build.sh` with stable Rust, GNU sed and tar.
The archive is created one directory above the repository.
