# The Box

[![CI](https://github.com/soyangelromero/the-box/actions/workflows/ci.yml/badge.svg)](https://github.com/soyangelromero/the-box/actions/workflows/ci.yml)
[![Windows 10 and 11 x64](docs/assets/windows.svg)](#install)
[![MIT license](docs/assets/license.svg)](LICENSE)

**Play from the cloud or your own Xbox in one Windows app.**
Compare streaming regions, tune video quality and check live network stats without leaving the game window.

[Download for Windows](https://github.com/soyangelromero/the-box/releases) · [Quick start](#quick-start) · [Shortcuts](#shortcuts) · [Settings](docs/CONFIGURATION.md)

![The Box overlay switching between General, Network and Remote Play alongside a sample statistics HUD](docs/assets/demo.gif)

*Earlier mockup with sample readings. The current panel adapts to the active engine.*
[View the still image](docs/assets/panel.png)

## Install

You'll need **Windows 10 or 11 (x64)** and the
[Microsoft Edge WebView2 Runtime](https://developer.microsoft.com/en-us/microsoft-edge/webview2/).

1. Open [Releases](https://github.com/soyangelromero/the-box/releases) and expand **Assets** on the latest release.
2. Download `the-box.exe`. You can run it directly without installing Rust.
3. Open the app and sign in to Xbox with your Microsoft account.

<details>
<summary>Verify the download with PowerShell</summary>

Download `the-box.exe.sha256` from the same release. In the folder containing both files, run

```powershell
$expected = (Get-Content .\the-box.exe.sha256 -Raw).Split(' ')[0]
(Get-FileHash .\the-box.exe -Algorithm SHA256).Hash -eq $expected
```

A matching file returns `True`. If it returns `False`, download both files again before running the app.

</details>

## Quick start

### Play a cloud game

Open a game you have access to on the default `play.xbox.com` portal.
Start with automatic bitrate and let the portal choose a streaming region.
Press **Ctrl + Shift + S** during play to see the incoming video frame rate, bitrate,
round-trip time (RTT), packets lost and resolution.

### Connect to your Xbox

1. Enable remote features on your console and sign in to the app with a linked account.
2. Press **Ctrl + Shift + R** to open **Remote Play**.
3. Use the top button to find your consoles, then select the one you want to play on.

Remote Play has independent resolution, IPv6, bitrate and codec preferences. Changing them leaves your cloud video settings alone.

### Compare regions

Press **F9** and open **Network** (labeled **Red** in Spanish). Choose **Measure latency** to compare 19 Azure regions.
The numbers measure TCP connection time from your PC. Use the HUD to check RTT during a real stream.

With The Box, use **Pick fastest** or select a region and choose **Save changes** to apply it.
With Better xCloud, use its own region selector. The Box keeps the latency table available for comparison.

## What you can adjust

The **F9** panel has six tabs. **Video** is shown only when The Box manages streaming; while Better xCloud is active, the panel hides it and skips it in keyboard and controller navigation.

| Panel tab | Controls |
| --- | --- |
| General | Choose The Box language, switch portals, set the portal language and start in fullscreen. Check, update or open Better xCloud settings. |
| Video | Cloud resolution, codec profile, maximum bitrate and IPv6 preference. Hidden while Better xCloud manages streaming. |
| Network | Portal country override and custom override IP, preferred Azure region, latency test, fastest-region picker, 19-region latency table and discovered regions. Native region controls are hidden while Better xCloud is active. |
| Controller | XInput bridge vibration, native mouse and keyboard mode, and the controller guide with detected controllers. |
| Remote Play | Find and connect to your consoles. When The Box manages streaming, configure a separate resolution, IPv6, codec and bitrate for Remote Play. |
| Performance | Process priority, prevent sleep, telemetry blocking, low-latency GPU flags, HUD, decoder diagnostics, memory usage and controls, and connection history. |

**App language.** The panel, Windows tray menu and startup splash use your Windows display language by default and fall back to English for unsupported languages. In **F9 → General → The Box language**, choose Automatic (Windows), Spanish (`es`), English (`en`) or Brazilian Portuguese (`pt-BR`). The Xbox portal and game language have independent settings. The six tabs, row descriptions and key hints are translated into the app language.

**Controllers.** The Box reads up to four XInput controllers and supports dual rumble.
Switching away from the window releases input and stops vibration.

**Portal choice.** The default portal uses The Box's own streaming controls.
Classic mode loads `www.xbox.com/play` with [Better xCloud](https://github.com/redphx/better-xcloud)
by redphx. The app downloads and caches this separately licensed userscript at runtime.
While it runs, **F9 → General → Better xCloud settings** opens its settings. The Box leaves its saved preferences untouched, hides the **Video** tab and removes the native region controls from **Network** and **Remote Play** navigation.
If the script is unavailable, the native controls return.

**Region settings.** The default country override is `us`. Choose `off` to use your normal location.
The override changes selected request headers. It does not hide your IP or route traffic through a VPN.
Check the applicable service terms and use only content you are entitled to access.

## Shortcuts

| Keys | Action |
| --- | --- |
| `F9` or `Ctrl + Shift + X` | Toggle the control panel |
| `Ctrl + Shift + R` | Open the Remote Play tab |
| `Ctrl + Shift + S` | Toggle the statistics HUD |
| `F11` | Toggle borderless fullscreen |
| `Esc` | Close the panel |
| `↑` / `↓` | Move between rows; `↑` from the first row returns to the tab bar, and `↓` from a tab enters its rows |
| `←` / `→` | Change the focused row value, or switch tabs when a tab is focused |
| `Home` / `End` | Jump to the first or last row, or first or last tab when a tab is focused |
| `Enter` | Activate the focused row, action button or tab |

While the panel is open it captures keyboard and controller navigation and releases both when it closes. `Reset` and `Save changes` are part of the same row navigation. Text fields keep their normal cursor keys.

The system tray menu can restore a hidden window, open the panel, switch portals,
reload the page, trim memory or [update The Box](docs/CONFIGURATION.md#the-box-updates).
The launcher hides during play. Open **F9** and use **LB/RB** to change tabs (the **Video** tab is skipped while Better xCloud is active),
the **D-pad** to move between rows or adjust a value, **A** to select or activate and **B** to close.

## Settings and privacy

The Box stores its data under `%LOCALAPPDATA%\the-box\`.

| Location | Contents |
| --- | --- |
| `config.json` | Saved preferences. See [all settings and defaults](docs/CONFIGURATION.md). |
| `webview2\` | Your persistent Xbox sign-in, cookies and site storage. **Keep this folder private.** |
| `scripts\` | Cached Better xCloud script and update metadata. |

The screenshot API saves images in the **The Box** folder under Windows Pictures.
Review images and logs for account or console details before sharing them.

## Troubleshooting

| Symptom | Try this |
| --- | --- |
| The window is hidden | Open the panel from the tray menu to bring the window back. |
| The portal won't load | Check the WebView2 Runtime and your connection, then reload from the tray. |
| No consoles appear | Check the signed-in account, console connectivity and remote features. Run discovery again. |
| The HUD shows dashes | Start a stream and wait for WebRTC to report samples. |
| The stream loses its connection | The Box can request a limited number of ICE restarts. Recovery depends on the portal completing WebRTC renegotiation. Open **F9 → Performance** to review the session's in-memory history of RTT, jitter and packet loss percentage. |
| Settings reset on launch | Close the app and check `config.json` for invalid JSON or unsupported values. |

Still stuck? [Search or report an issue](https://github.com/soyangelromero/the-box/issues).
For a vulnerability, follow the [private reporting instructions](SECURITY.md).

## Build from source

Install the [Windows development tools](CONTRIBUTING.md#development-setup), then run

```powershell
git clone https://github.com/soyangelromero/the-box.git
cd the-box
cargo run
```

For a release build, run `cargo build --release --locked`. The executable is written to `target\release\the-box.exe`.

## Project

- [Architecture](docs/ARCHITECTURE.md) covers the Rust host, WebView2 scripts and controller transport.
- [Contributing](CONTRIBUTING.md) lists the development setup and checks for pull requests.
- [Changelog](CHANGELOG.md) tracks releases and upcoming changes.
- [MIT license](LICENSE) © 2026 The Box contributors.

The Box is an unofficial community project. Microsoft and Xbox do not sponsor, endorse or support it.
