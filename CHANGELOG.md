# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Changed

- Reduced WebView2 overhead by disabling the spare renderer (`SpareRendererForSitePerProcess`) and component extensions with background pages.
- Reduced XInput polling overhead during gameplay: window focus is checked every ~32 ms and disconnected secondary controller slots are probed every ~128 ms.
- Blocked page-initiated `window.close()` on the top-level portal window so a stream error or "exit stream" action cannot shut down the desktop app.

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
