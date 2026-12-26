# The Box Native (Omarchy / Linux x86_64)

100% native Rust client for **Xbox Cloud Gaming (xCloud)** and **Remote Play (xHome)** — zero Chrome, Chromium, or WebView required.

Installs cleanly alongside the Chrome-based `the-box` client without replacing it.

## Stack

- **Auth & API**: Microsoft OAuth2 Device Code (`native-tokens.json`, mode `0o600`), XBL/XSTS/GSSV, Game Pass catalog hydration, Teredo ICE decoding.
- **Media**: GStreamer WebRTC (`webrtcbin`) with hardware-first H.264 decode (`vah264dec` → `vaapih264dec` → `avdec_h264`) and low-latency PipeWire audio (`pipewiresink`). Decoded frames stay on the GPU (DMABuf) when the display accepts them, and fall back to system memory when it does not.
- **Input**: Event-driven Linux `evdev` controllers (0.06 deadzone) and `FF_RUMBLE` vibration feedback.
- **UI**: Native GTK4. Home puts the selected game or console behind everything, with what you played last first; Library and Consoles are one step away. The library comes in pages, and the games of the last time show at once while the account signs in. At rest the only timer is the clock, once a minute.

What you played last is kept in `native-recents.json`, only on this computer, and signing out deletes it.

## Runtime Packages (Arch / Omarchy)

```bash
sudo pacman -S --needed libnice gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugin-pipewire gst-plugin-va gst-libav
```

Run `./the-box-native --check` to verify GStreamer plugins, detected controllers, and `systemd-inhibit`.

## Shortcuts

- `F9` / `Ctrl+Shift+X`: Toggle Settings
- `F11`: Toggle Fullscreen
- `Ctrl+F`: Search the library
- `Page Up` / `Page Down`, or LT / RT on a controller: Previous or next page of the library
- `Ctrl+Shift+S`: Show or hide statistics: ping, delay added by the PC, decoding time, jitter, FPS, bitrate, packets and frames lost, data used and time played
- `Ctrl+Shift+M`: Turn the microphone on or off during a game (Settings → Voice changes it, also to a single key)
- Arrow keys, `Home`, `End` and `Enter`: Move along Home and play
- `Esc`: Go back or close Settings (press twice to discard unsaved changes). During a live stream, press twice to disconnect; while connecting or on an error it leaves at once

## Controller

The controller moves around the whole app, and a game takes it over when it starts.

- D-pad or left stick: Move. Right stick: scroll
- `A`: Select. `B`: Go back
- `LB` / `RB`: Previous or next section, also inside Settings
- `Y`: Search. `X`: Reload games and consoles
- Menu: Settings. View: Fullscreen
- During a game, hold View and Menu together for a second to reach the top bar (statistics, microphone, refresh the picture, settings, fullscreen, disconnect); `B` goes back to the game

## Voice chat

The microphone starts off in every game. Turn it on from the top bar or with its shortcut; a small icon stays in the corner while it is on and lights up when it hears you. Turning it off releases the device. Settings → Voice picks the microphone and removes echo and noise (needs `webrtcdsp`, part of `gst-plugins-bad`).

Bluetooth headphones switch to call mode while their microphone is in use: mono and up to about 8 kHz. Meanwhile the app brings out voices and footsteps and raises quiet sounds; Settings → Voice can turn that off.

Capture runs in a pipeline of its own, so losing the microphone never affects the game. Xbox is told about the voice the first time it is turned on in each game.

## Writing in games

Settings → General chooses who shows the keyboard when a game asks for a text: Xbox, to write with the controller, or the app, which opens a box to write with the keyboard of the computer (or any dictation program). `Enter` sends the text and `Esc` gives up. With Superwhisper installed, the box also has a button to dictate (`Y` on the controller): press it, speak and press it again. It applies from the next game on.

## Staying awake

While connecting, playing or using the controller, the app asks both logind (`systemd-inhibit`, against suspending) and the desktop (`org.freedesktop.ScreenSaver`, against the screensaver and the lock). Settings → System turns it off.

## Build & Install

```bash
chmod +x native/build.sh native/install.sh
bash native/build.sh
```

The archive `the-box-native-omarchy-x86_64.tar.gz` is written one directory above the repository.

## Looking at the interface without an account

```bash
cargo run --features preview -- --preview home --ids games.json
```

Pages: `login`, `device`, `home`, `game`, `library`, `consoles`, `settings`, `settings-voice`, `connecting`, `error`, `empty`, `start` (a slow sign-in over the saved games) and `play` (with `--video file.mp4`, or `--xbox http://127.0.0.1:port` for a local stand-in of the Xbox service). It never reads the saved session. `games.json` is a list such as `[{"id": "9NBLGGH4R315"}]` with public product ids.

## Credits

Text uses [Selawik](https://github.com/microsoft/Selawik) (SIL Open Font License) and the icons are [Fluent UI System Icons](https://github.com/microsoft/fluentui-system-icons) (MIT). Not affiliated with Microsoft or Xbox.
