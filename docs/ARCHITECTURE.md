# Architecture

[README](../README.md) / Architecture

The Rust host owns the window, settings, controller input and Windows power management.
WebView2 runs the Xbox portal, which handles sign-in, game selection and media playback.
The injected scripts connect the portal to native features and draw the panel over the page.

```mermaid
flowchart LR
    Tray[System tray] --> Host[Rust event loop]
    Host -->|Settings and events| UI[Overlay]
    UI -->|IPC requests| Host
    Host -->|Request filters| Web[WebView2]
    Web --> Portal[Xbox portal]
    Pad[XInput worker] -->|Shared buffer or messages| Core[JavaScript core]
    Core -->|Gamepad API| Portal
    Portal -->|WebRTC statistics| Core
    Core -->|Samples| UI
    Core -->|Stream state and rumble| Host
    Host -->|Motor requests| Pad
```

## Source map

| Native module | Responsibility |
| --- | --- |
| [main.rs](../src/main.rs) | Window, event loop, startup, portal changes, IPC dispatch and shutdown. |
| [config.rs](../src/config.rs) | Defaults, validation, paths and retryable migration of legacy data. |
| [i18n.rs](../src/i18n.rs) | Windows display language lookup, native translations and splash rendering. |
| [atomic_file.rs](../src/atomic_file.rs) | Shared temporary path and file replacement helpers for settings and the script cache. |
| [ipc.rs](../src/ipc.rs) | Request and event types, configuration bootstrap, script escaping and screenshot decoding. |
| [webview_net.rs](../src/webview_net.rs) | WebView2 hooks, request filters, redirect guard, document scripts, shared buffer and suspension. |
| [gamepad.rs](../src/gamepad.rs) | XInput polling, standard button mapping, snapshot transport and rumble scheduling. |
| [regions.rs](../src/regions.rs) | Country presets, region catalog and parallel TCP probes. |
| [app_update.rs](../src/app_update.rs) | Native release selection, SHA-256 verification and executable replacement. |
| [bx_updater.rs](../src/bx_updater.rs) | Release discovery, download validation, cache recovery and userscript wrapper. |
| [tray.rs](../src/tray.rs) | Generated icon, menu and action mapping. |
| [win_opt.rs](../src/win_opt.rs) | Priority, sleep prevention, memory measurement and working-set trimming. |

| Web asset | Responsibility |
| --- | --- |
| [splash.html](../assets/splash.html) | Local startup screen shown before navigation. |
| [i18n.js](../assets/js/i18n.js) | Translations shared by the panel and Remote Play controls. |
| [bx_bridge.js](../assets/js/bx_bridge.js) | Classic mode flags and window-close handling. Leaves userscript storage untouched. |
| [the_box_core.js](../assets/js/the_box_core.js) | Fetch, XHR and WebRTC hooks, Remote Play discovery, stream state and gamepad API. |
| [overlay_ui.js](../assets/js/overlay_ui.js) | Closed shadow root containing the six-tab PC-style panel, launcher, HUD and notifications. |

## Startup and document lifetime

1. Rust attempts data migration, loads settings and applies the host priority.
2. `tao` creates the window. `wry` opens the splash page with a dedicated WebView2 profile.
3. The host installs request and permission hooks, clears stale territory data and starts the controller worker with a shared buffer when available.
4. Rust registers the document-start bundle. The completion callback queues navigation to the configured portal. A 10-second watchdog retries navigation if the page has not reported readiness.
5. On each `ready` message, Rust posts the controller buffer, requests a full input resync and sends `state_sync`. A background measurement refreshes memory statistics.

**Bundle order matters.** Configuration and the resolved Windows language run first, followed by `i18n.js`, `bx_bridge.js`, `the_box_core.js`,
the cached Better xCloud script in classic mode when available, and finally `overlay_ui.js`.
The core captures the browser APIs before the userscript can wrap them.

### Portal behavior

| Mode | URL | Streaming behavior |
| --- | --- | --- |
| `play_xbox` | `https://play.xbox.com/<locale>` | The core can adjust play requests, streaming configuration, ICE candidates and SDP. |
| `classic_better_xcloud` | `https://www.xbox.com/<locale>/play` | The bridge prepares runtime flags. When the userscript is active, the core retains passive observers for regions and stream state. |

In classic mode, the native navigation guard catches redirects to the modern portal.
It exempts migration, Remote Play and launch routes. The host waits **500 ms** after
cancellation before navigating through `/migration/clear` to avoid a stalled WebView2 request.
A sliding limit of 12 redirects per 90 seconds lets navigation proceed if the loop persists.

### Requests and latency

- WebView2 applies `X-Forwarded-For` to selected portal and streaming authentication requests when a country override is active. Emerald also receives `Forwarded`. The native authentication filter excludes `xhome` hosts and classic mode, where Better xCloud or the JavaScript fallback handles login.
- With telemetry blocking enabled, matching requests receive a local response. Modern mode allows Iris (`arc.msn.com`) because the home layout depends on it.
- The region probe resolves each host and tries up to two addresses on TCP port 443, preferring IPv4. Each attempt has a 1,200 ms timeout. The panel can select the fastest response among discovered regions, falling back to the catalog before discovery. Changes remain pending until saved.
- Remote Play retries specific console wake failures. The HUD and connection history share WebRTC statistics samples.

## Messages and settings

Rust accepts panel IPC only from HTTPS origins with the exact host `play.xbox.com` or `www.xbox.com`.
Page scripts send JSON via `window.ipc.postMessage`. The host serializes events for `window.__THE_BOX_ON_HOST__`.

| Direction | Example messages |
| --- | --- |
| Page to Rust | `ready`, `update_config`, `ping_regions`, `stream_state_changed`, `gamepad_rumble` |
| Rust to page | `state_sync`, `ping_results`, `memory_stats`, `bx_status`, `toggle_panel`, `toast` |

Rust saves [settings](CONFIGURATION.md) before replacing its active configuration.
A failed write reports an error and leaves host state unchanged. A HUD-only change
sends a state sync immediately. Other changes refresh network settings and rebuild the
document bundle before any requested reload. A change in the portal or effective URL locale
takes precedence over a reload and navigates to the new target.

The host resolves `ui_language: "auto"` from the Windows display language, with English as the fallback. The same preference drives the panel, tray menu and startup splash independently of the portal URL locale and stream locale. A change limited to app language and the HUD updates the live panel and refreshes the bundle for future documents without navigating.

## Panel and localization

`overlay_ui.js` renders the F9 panel in a closed shadow root with six tabs: **General**, **Video**, **Network**, **Controller**, **Remote Play** and **Performance**. Labels, row descriptions and key hints come from `i18n.js`, which is shared with Remote Play and follows `ui_language`. The panel adapts to the active engine: the native-only **Video** tab and region controls are hidden and skipped by keyboard and controller navigation while Better xCloud is active. Keyboard arrows, Home/End, Enter and Escape handle the menu; the controller poll runs only while the panel is open, neutralizes `navigator.getGamepads()` for the portal and releases input when closed. Reset and Save changes are part of the same row navigation.

## Controller transport

The host posts a read-only, 256-byte view to the page. Four slots each occupy 16 words of 32 bits.
The page reports `gamepad_shm_ready` on attachment or reports failure after 2.5 seconds without a buffer.

| Word offset | Value |
| --- | --- |
| 0 | Sequence number, odd during a write and even when complete |
| 1, 2 | Connected flag and standard button mask |
| 3, 4 | Left and right triggers as raw `f32` bits |
| 5 through 8 | Left X/Y and right X/Y stick values as raw `f32` bits |
| 9 | Change counter |
| 10 through 15 | Unused |

The reader accepts a snapshot only when both sequence reads agree and are even.
With shared memory, the host sends `xrs_gp_conn:` messages for connection changes.
When the mapping or delivery fails, `xrs_gp:` messages carry full snapshots including connection state.
Both paths feed `navigator.getGamepads()`.

| Worker state | Wait between polls |
| --- | ---: |
| Focused, streaming, shared memory available and a controller connected | 8 ms |
| Focused with a controller, otherwise | 16 ms |
| Unfocused with a controller | 50 ms |
| No connected controller | 500 ms |

Losing focus releases input and stops rumble. On exit the host shuts down the worker
before the WebView2 buffer is released, clears sleep prevention and exits the event loop.

## Stream lifetime

A 45-second launch watchdog clears a pending stream if no peer connects.
The core gives a transient disconnection a grace period before requesting an ICE restart. It limits recovery time and the number of `RTCPeerConnection.restartIce()` attempts. The portal must handle renegotiation for an ICE restart to take effect.
**F9 → Performance** shows session history for RTT, jitter and packet loss percentage. Samples live in memory for the current session.
Stream state drives the window title, sleep prevention and WebView2 helper priority.

The host requests suspension only when hidden or minimized without an active stream.
Restoring the window or opening the panel resumes the webview.
A Better xCloud update can refresh the cache during play. The classic portal reload waits until the stream ends.

See [Contributing](../CONTRIBUTING.md#checks) for automated checks and [Security](../SECURITY.md) for reporting and data handling.
