# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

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
