# The Box

A lightweight Windows desktop client for **Xbox Cloud Gaming** (`play.xbox.com`) and **Xbox Remote Play**, written in **Rust** with a native **WebView2** front end.

The Box focuses on low overhead, fast startup and a small memory footprint while adding practical features that the web portal does not expose: a region selector for the 19 Xbox streaming regions, a Better xCloud integration mode, native XInput support with rumble, and a compact in-app control panel.

> **Disclaimer:** This is an unofficial, community project. It is not affiliated with, endorsed by, or supported by Microsoft or Xbox. Use it at your own risk and make sure it complies with the Microsoft Services Agreement in your region.

---

## Features

- **Dual portal modes**
  - **`play.xbox.com`** — the modern portal, driven by a native Rust host plus a small injected JavaScript engine.
  - **`www.xbox.com/play` + Better xCloud** — automatically downloads, caches and injects the official [Better xCloud](https://github.com/redphx/better-xcloud) userscript.
- **Region bypass without a VPN**
  - Spoofs `X-Forwarded-For` / `Forwarded` on the Xbox endpoints that derive the client region.
  - Keeps the Game Pass catalogue, cloud sessions and remote play working from regions where the portal would otherwise be unavailable.
- **Streaming region selector**
  - Lists all 19 Azure regions used by Xbox Cloud Gaming.
  - Measures TCP handshake latency in parallel from Rust and picks the fastest region.
- **Remote Play**
  - Discovers consoles linked to the account, launches them directly and supports 1080p HQ streaming.
  - Retries the console wake-up handshake when the console is in connected standby.
  - Optional IPv6 preference and ICE host candidate injection.
- **Native gamepad bridge**
  - Reads up to four XInput controllers directly from Rust (`xinput1_4.dll`), including the Xbox Guide button.
  - Publishes state through a WebView2 shared-memory buffer, so moving a stick does **not** generate IPC calls or `ExecuteScript` work every frame.
  - Dual-rumble vibration support and automatic release when the window loses focus.
- **Performance oriented**
  - Telemetry hosts are blocked before they leave WebView2.
  - WebView2 is suspended while the window is minimised (never during an active stream) and resumed on restore.
  - Low-memory mode when the window loses focus, configurable process priority and working-set trimming.
  - Low-latency Chromium/WebView2 switches (hardware overlays, GPU blocklist bypass, reduced background services).
- **Quality-of-life**
  - Persistent WebView2 profile, so the Microsoft/Xbox login survives restarts.
  - In-app panel with region, resolution, codec, vibration, IPv6 and memory settings.
  - WebRTC statistics HUD, screenshots, borderless fullscreen and a system tray menu.

---

## Requirements

| Component | Requirement |
| --- | --- |
| OS | Windows 10 or Windows 11 (x64) |
| Runtime | [Microsoft Edge WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/) (preinstalled on most Windows 10/11 systems) |
| Toolchain | Rust `stable-x86_64-pc-windows-msvc`, version 1.80 or newer |
| Build tools | Visual Studio 2022 Build Tools with the **Desktop development with C++** workload |

The application only targets Windows. The Rust code uses Win32 APIs directly for XInput, process priority, power management and working-set trimming.

---

## Build

```powershell
# Clone the repository
git clone https://github.com/soyangelromero/the-box.git
cd the-box

# Run the unit tests
cargo test

# Build a production binary
cargo build --release
```

The executable is written to:

```
target\release\the-box.exe
```

Run it directly:

```powershell
.\target\release\the-box.exe
```

For development builds, WebView2 developer tools are enabled automatically:

```powershell
cargo run
```

---

## Usage

1. Start `the-box.exe`.
2. Sign in with the Microsoft account that owns your Game Pass subscription.
3. Choose the portal mode from the in-app panel (`F9`) or the tray menu:
   - **`play.xbox.com`** for the modern portal.
   - **Classic + Better xCloud** for `www.xbox.com/play`.
4. Select a bypass country and, if desired, a preferred streaming region.
5. Open a cloud game or the **Remote Play** tab and connect to a console.

### Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| `F9` or `Ctrl + Shift + X` | Open/close the control panel |
| `F11` | Toggle borderless fullscreen |
| `Ctrl + Shift + S` | Toggle the WebRTC statistics HUD |
| `Ctrl + Shift + R` | Open the panel directly on the Remote Play tab |
| `Esc` | Close the panel |

### Tray menu

The tray icon exposes the same actions without focusing the window: show/hide, switch portal mode, fullscreen, reload, trim memory and quit.

---

## Configuration and data paths

The Box keeps everything under `%LOCALAPPDATA%\the-box`:

| Path | Purpose |
| --- | --- |
| `config.json` | User settings (portal mode, bypass country, preferred region, resolution, etc.) |
| `webview2\` | Dedicated WebView2 profile: cookies, local storage and login session |
| `scripts\` | Cached Better xCloud userscript and metadata |
| `%USERPROFILE%\Pictures\The Box` | Screenshots saved from the panel |

The `webview2` directory contains Microsoft authentication cookies. Treat it as sensitive data and never commit or share it.

If `config.json` is missing or invalid, the application falls back to safe defaults. A UTF-8 BOM is tolerated. Every key is documented in [docs/CONFIGURATION.md](docs/CONFIGURATION.md).

On the first launch after the project rename, The Box moves the previous data directory to `%LOCALAPPDATA%\the-box`, preserving the configuration, login session and cached Better xCloud script. Close any older build before launching it so the WebView2 profile is not locked.

---

## Region bypass

Xbox decides the available catalogue and streaming regions from the client IP. The Box injects an `X-Forwarded-For` (and, where required, an RFC 7239 `Forwarded`) header into the requests that matter:

- the `play.xbox.com` document request, so the server-rendered territory matches the selected country;
- `emerald.xboxservices.com` (the experimentation/territory service);
- `POST /v2/login/user` and `POST /v1/offerings/user` on `gssv-play-prod.xboxlive.com`.

The available bypass servers mirror Better xCloud (`US`, `BR`, `JP`, `KR`, `PL`) and a custom IPv4/IPv6 address can be supplied. This is a header-based workaround, not a full tunnel: peer-to-peer Remote Play traffic still uses your real network path.

> Region bypass may conflict with Microsoft's terms of service. Use it only where you are entitled to the content and at your own responsibility.

---

## How it works

The Box is deliberately split into a small native core and thin JavaScript layers injected at document start:

- **Rust host** — window, WebView2, tray, configuration, region latency probing, Better xCloud updater, XInput bridge, process/memory optimisation.
- **`bx_bridge.js`** — classic-mode bridge: opt-out redirect, Better xCloud flags and configuration synchronisation.
- **`the_box_core.js`** — network/WebRTC engine: fetch and XHR hooks, region selection, play/configuration/ICE patches, Remote Play API and the gamepad bridge.
- **`overlay_ui.js`** — closed-shadow-DOM control panel, micro-pill, statistics HUD and toasts.

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the module map, data flow and the shared-memory gamepad protocol.

---

## Security and privacy

- The application stores its session in a dedicated WebView2 profile under `%LOCALAPPDATA%`; it never writes tokens into the repository or the executable.
- Known telemetry hosts are blocked before the request leaves WebView2. Microsoft's promotional channel (Iris) is allowed on `play.xbox.com` because blocking it breaks the home layout; it remains blocked in classic mode where Better xCloud handles the UI.
- No analytics, crash reporting or update pings are sent by The Box itself. The only outbound update check is the GitHub Releases API request used to refresh Better xCloud.
- The app requests clipboard read permission only on `play.xbox.com` and `www.xbox.com`.
- Report security issues privately as described in [SECURITY.md](SECURITY.md).

---

## Project status

The project is usable but still evolving. Expect breaking changes in configuration keys and internal APIs between minor versions until `1.0`.

The in-app interface is currently in Spanish; the source code and documentation are in English. Internationalisation is a welcome contribution.

---

## Credits

- [Better xCloud](https://github.com/redphx/better-xcloud) by **redphx** — region bypass data, userscript and inspiration for the classic mode. Better xCloud is downloaded at runtime and is licensed separately.
- [wry](https://github.com/tauri-apps/wry) and [tao](https://github.com/tauri-apps/tao) — WebView2 and window integration.
- [webview2-com](https://github.com/wravery/webview2-rs) and the [windows](https://github.com/microsoft/windows-rs) crate — Win32 and WebView2 bindings.
- [tray-icon](https://github.com/tauri-apps/tray-icon), [ureq](https://github.com/algesten/ureq), [serde](https://serde.rs/), [url](https://github.com/servo/rust-url) and [dirs](https://github.com/dirs-dev/dirs-rs).

---

## Contributing

Issues and pull requests are welcome. Please read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a PR, and run the same checks as CI:

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
node --check assets/js/the_box_core.js
node --check assets/js/overlay_ui.js
node --check assets/js/bx_bridge.js
```

---

## License

[MIT](LICENSE) © 2026 The Box contributors.
