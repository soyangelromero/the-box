# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- Added separate Remote Play bitrate and codec overrides, a fastest-region picker, controller navigation, decoder diagnostics, fullscreen startup and a reset action.
- Added verified GitHub updates through the Windows tray, with optional automatic checks and installation at startup.
- Added an app language setting under F9 for Spanish (`es`), English (`en`) and Brazilian Portuguese (`pt-BR`). The panel, Windows tray menu and startup splash follow the Windows display language by default, with an English fallback. Xbox portal and game language settings are independent.
- Added bounded WebRTC reconnection attempts through `restartIce()`. Recovery depends on portal renegotiation.
- Added in-memory session history for RTT, jitter and packet loss percentage under **F9 → Performance**.

### Changed

- Redesigned the **F9** menu as a six-tab PC-style panel (**General**, **Video**, **Network**, **Controller**, **Remote Play** and **Performance**) with localized labels, row descriptions and key hints in Spanish, English and Brazilian Portuguese. **Video** is hidden while Better xCloud is active; keyboard arrows, Home/End, Enter, Escape and controller navigation adapt to visible tabs and rows, including Reset and Save, and input is released when the panel closes.
- F9 now adapts to the active streaming engine. The Box no longer writes Better xCloud preferences or clamps the native bitrate when switching portals.
- Region changes wait for Save. The launcher hides during a stream and panel saves avoid reloading an active game.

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
