# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and this project adheres to [Semantic Versioning](https://semver.org/).

## [0.5.0] - 2026-12-29

**Type and dictate on your own Xbox too, with Remote Play.**

### How to install

Follow the two steps for your system, in [English](https://github.com/soyangelromero/the-box#install) or [Spanish](https://github.com/soyangelromero/the-box/blob/main/README.es.md#instalar). If you already have The Box, repeat step 2 to update.

### Added

- In Remote Play, open the keyboard of the Xbox and press `Ctrl + Shift + T`, or the new keyboard button in the bar at the top. Type or dictate, and the text shows up on the console.
- If the text does not get through, The Box tells you and keeps it, so you can try again.

Your voice still never leaves your computer. In Remote Play only the finished text is sent, through the servers of Xbox. It has been tried with the keyboard of the Xbox itself; a game that draws its own keyboard may not take the text.

## [0.4.0] - 2026-12-29

**Talk instead of typing: The Box now has its own dictation.**

### How to install

Follow the two steps for your system, in [English](https://github.com/soyangelromero/the-box#install) or [Spanish](https://github.com/soyangelromero/the-box/blob/main/README.es.md#instalar). If you already have The Box, repeat step 2 to update.

### Added

- Dictation built in, with nothing else to install. When a game asks you for a text, press **Dictate**, or `Y` on the controller, and talk. It understands Spanish, English, Portuguese and Italian.
- Your voice is turned into text on your own computer and never leaves it. The first time, it downloads 34 MB.
- **Settings → Voice → Dictation** lets you choose between The Box and Superwhisper, pick the language you speak and try how it goes. If you already dictate with Superwhisper, nothing changes until you choose.

## [0.3.2] - 2026-12-27

**Extra smoothness no longer loses things when the camera turns fast.**

### How to install

Follow the two steps for your system, in [English](https://github.com/soyangelromero/the-box#install) or [Spanish](https://github.com/soyangelromero/the-box/blob/main/README.es.md#instalar). If you already have The Box, repeat step 2 to update.

### Fixed

- Windows, signs and people could vanish for an instant, or show dark patches, when the camera turned quickly in games helped to 60 FPS, such as Grand Theft Auto VI. The app now looks for where each thing came from, instead of what looks alike halfway.

## [0.3.1] - 2026-12-26

**The Box now also installs on Debian 13, Ubuntu 26.04 and Fedora.**

### How to install

Follow the two steps for your system, in [English](https://github.com/soyangelromero/the-box#install) or [Spanish](https://github.com/soyangelromero/the-box/blob/main/README.es.md#instalar). If you already have The Box on Arch Linux, repeat step 2 to update.

### Added

- The download runs on Arch Linux, Debian 13, Ubuntu 26.04, Fedora and systems based on them. Each version is installed and checked on the four before it is published. Real games have only been played on Arch so far.
- When a component is missing, the app gives the command for your distribution.

## [0.3.0] - 2026-12-25

**Play Xbox Cloud Gaming and Remote Play on Linux, with 30 FPS games shown at 60.**

The Box is now a native Linux app. It replaces the Windows app, whose last release is 0.1.4.

### How to install

On Arch Linux, Omarchy and similar:

```bash
sudo pacman -S --needed gtk4 libnice gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugin-pipewire gst-plugin-va gst-libav
cd /tmp
curl -L https://github.com/soyangelromero/the-box/releases/latest/download/the-box-linux-x86_64.tar.gz | tar xz
sh the-box/install.sh
```

Then open **The Box** from your apps menu. More help in [English](https://github.com/soyangelromero/the-box#install) and [Spanish](https://github.com/soyangelromero/the-box/blob/main/README.es.md#instalar).

### Added

- Extra smoothness (frame generation): games below 60 FPS, such as Grand Theft Auto VI, are shown at 60. Turn it on or off with `F10`.
- Cloud gaming and Remote Play without a browser, with video decoded by the graphics card.
- Home, library and consoles that can be used entirely with a controller.
- Voice chat with echo and noise removal, and clearer sound for Bluetooth headphones in call mode.
- A box to type, or dictate, what a game asks for.
- Statistics with ping, delay, FPS, bitrate and losses.

### Changed

- Regions are measured against the Azure endpoint of each one, so the times reflect the real distance.

### Removed

- The Windows app, with WebView2 and Better xCloud. Its code stays under the `v0.1.4` tag.

## [0.1.4] - 2026-12-14

### Changed

- Deduplicated atomic file writes in `config.rs` and `bx_updater.rs`, portal switching and shutdown handling in `main.rs`, the panel save flow in `overlay_ui.js`, and response/region helpers in `the_box_core.js`.
- Removed unused `fullscreen` state from the overlay UI.
- Refreshed the README and technical guides with an illustrated panel walkthrough and a sample stats HUD.
- Synchronized the application version to 0.1.4.

## [0.1.3] - 2026-12-14

### Added

- Added a gamepad shared-memory handshake (`gamepad_shm_ready`) and an IPC fallback that delivers controller snapshots through the WebView2 message channel when shared-buffer delivery fails.
- Added a startup and splash-screen watchdog so a stalled initial page or script registration cannot leave the app stuck.
- Added stream launch state tracking with a watchdog and a grace period for transient WebRTC `disconnected` states.
- Added validated Better xCloud cache loading and `auto_update_due` so `auto_update_bx` checks for updates on a ~24 h cadence.
- Added retryable legacy data-directory migration so a failed move can be attempted again on the next launch.
- Added config-save confirmation with rollback and a config diff for the HUD; added `TogglePanel` window restoration and real-result WebView2 suspension/resume handling.
- Added vibration start-delay and deduplication handling, Remote Play `listConsoles` timeouts and error reporting, concurrent region searches, effective maximum-bitrate clamping, and key-repeat handling for shortcuts.
- Added multi-stream statistics collection, duplicate XHR handling, millisecond-precision screenshot names, background tasks, and a single native shared redirect budget (12 redirects per 90 s).
- Added a release workflow version check against the Git tag and a SHA-256 checksum file (`the-box.exe.sha256`) attached to GitHub releases.

### Changed

- Deferred Better xCloud updates while a stream is active.
- `max_video_bitrate_kbps` is now clamped to 15360 kbps in classic (Better xCloud) mode.
- Synchronized the application version to 0.1.3.

### Fixed

- Fixed WebView2 suspension state tracking to follow the real `TrySuspend` result and resume cleanly when the window is restored.
- Fixed the classic-portal redirect guard so the native Rust limiter is the single shared budget instead of duplicating the opt-out logic in JavaScript.
- Fixed bundle registration so its callback always resolves, even when registration fails or is superseded.

## [0.1.2] - 2026-12-14

### Changed

- Reduced WebView2 overhead by disabling the spare renderer (`SpareRendererForSitePerProcess`) and component extensions with background pages.
- Reduced XInput polling overhead during gameplay: window focus is checked every ~32 ms and disconnected secondary controller slots are probed every ~128 ms.
- Blocked page-initiated `window.close()` on the top-level portal window so a stream error or "exit stream" action cannot shut down the desktop app.
- Added a branded startup splash screen and fixed a ~60 s first-load stall by delaying the classic `/migration/clear` redirect 500 ms so WebView2's cancellation of the `play.xbox.com` bounce settles first.
- Increased the WebView2 disk cache from 64 MB to 256 MB to keep portal assets between launches.
- Fixed controller focus recovery after Alt-Tab, the gamepad seqlock publish barrier, low-memory mode on focus, and the delayed classic migration guard race.
- Optimized `navigator.getGamepads()` (native pads first, no per-frame allocations when the bridge is idle, cached button masks) and added a Better xCloud fetch fast path.
- Propagated the configured priority to WebView2 helper processes while streaming (capped at AboveNormal; idle helpers untouched).
- Improved blocked-telemetry CORS for credentialed requests, cached the WebView2 environment, disabled zoom/general autofill/SmartScreen reputation checks, and removed duplicate telemetry host filters.
- Relabelled the HUD frame-rate row to "FPS vídeo" (with a tooltip) so it is clear it reports the received WebRTC stream rate, not the game's internal render rate.

## [0.1.0] - 2026-12-08

### Added

- Native Rust + WebView2 desktop client for `play.xbox.com` and Xbox Remote Play.
- Dual portal mode with automatic Better xCloud download, caching and injection.
- Region bypass via `X-Forwarded-For` / `Forwarded` headers.
- Parallel latency probing for all 19 Xbox streaming regions.
- Remote Play console discovery, launch and wake-up retry.
- XInput gamepad bridge with shared-memory transport, Guide button and dual-rumble.
- Closed-shadow-DOM control panel, streaming pill, WebRTC statistics HUD and screenshots.
- Tray menu, borderless fullscreen, process priority, prevent-sleep and memory trimming.
- WebView2 suspension when minimised and low-memory mode on focus loss.
- Telemetry blocking and stale territory-cookie cleanup.
