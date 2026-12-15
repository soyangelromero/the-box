# Architecture

This document describes how The Box is put together, where the important code lives, and how data flows between the native host and the injected web layers.

## High-level overview

```
┌────────────────────────────────────────────────────────────────────┐
│                         the-box.exe (Rust)                       │
│                                                                    │
│  tao event loop ──► wry WebView2 ──► Xbox web portal               │
│       │                  │                                         │
│       │                  ├─ document-start script bundle           │
│       │                  ├─ WebResourceRequested hook              │
│       │                  └─ shared gamepad buffer                  │
│       │                                                            │
│       ├─ tray icon / menu                                          │
│       ├─ XInput polling thread ──► shared memory ──► getGamepads() │
│       ├─ region latency probe (TCP :443)                           │
│       ├─ Better xCloud updater (GitHub Releases)                   │
│       └─ Win32 helpers (priority, sleep, working set, process tree)│
└────────────────────────────────────────────────────────────────────┘
```

The native host owns the window, configuration and operating-system integration. The web portal is responsible for authentication, the catalogue and the streaming session; The Box only intercepts the requests and media hooks it needs to improve.

## Source map

| Path | Responsibility |
| --- | --- |
| `src/main.rs` | Application entry point, `tao` event loop, state machine, IPC dispatch, configuration updates, title/prevent-sleep handling. |
| `src/config.rs` | `serde` configuration model, defaults, path helpers, retryable legacy data-directory migration, UTF-8 BOM tolerant loading, validation/sanitisation of locales and custom IPs. |
| `src/ipc.rs` | IPC request/host-event types, JSON (de)serialisation helpers, the document-start configuration bootstrap script, base64 decoding for screenshots. |
| `src/webview_net.rs` | WebView2 hooks: network interception, header injection, telemetry blocking, cookie cleanup, shared-buffer creation, document-start script registration, WebView2 suspension/resume, Chromium flags. |
| `src/gamepad.rs` | XInput polling thread, W3C Standard Gamepad mapping, vibration scheduling, focus handling, atomic shared-memory writer with IPC fallback. |
| `src/regions.rs` | Static lists of bypass servers and Azure streaming regions, DNS resolution and parallel TCP latency probing. |
| `src/bx_updater.rs` | Better xCloud release discovery, download, atomic cache writes, cache validation, update cadence (`auto_update_due`) and WebView wrapper. |
| `src/tray.rs` | System tray icon (generated at runtime) and context menu actions. |
| `src/win_opt.rs` | Process priority, WebView2 helper priority, `SetThreadExecutionState`, process-tree memory measurement and working-set trimming. |
| `assets/js/bx_bridge.js` | Classic-mode document-start bridge: Better xCloud flags and settings sync (the redirect guard lives natively in Rust). |
| `assets/js/the_box_core.js` | Dual-mode network/WebRTC engine: fetch/XHR hooks, region bypass, play/configuration/ICE patches, Remote Play API, gamepad bridge. |
| `assets/js/overlay_ui.js` | Closed-shadow-DOM control panel, streaming pill, statistics HUD and toasts. |

## Startup sequence

1. `main()` attempts the legacy data-directory migration (retried on later launches if it fails), loads `config.json` (falling back to defaults on error) and applies the process priority.
2. `tao` creates the window and `wry` creates the WebView2 instance showing the bundled splash screen with the Chromium arguments from `webview_net::build_chromium_args`.
3. `webview_net::attach_webview2_hooks` registers the `WebResourceRequested` and `PermissionRequested` handlers, creates the 256-byte shared gamepad buffer and clears any stale `territory` cookie.
4. The XInput thread starts with a raw view of the shared buffer.
5. The document-start bundle is registered with `AddScriptToExecuteOnDocumentCreated`. Its completion callback always resolves, including when registration fails or a newer bundle supersedes it, and only then does the host navigate to the configured portal URL. A startup/splash watchdog guards against a stalled initial load or registration.
6. On every new document the portal calls `sendIpc({ cmd: "ready" })`; the host re-publishes the shared buffer, waits for the `gamepad_shm_ready` handshake, resynchronises gamepads and sends the current state.

The document-start bundle order is significant:

```
config bootstrap → bx_bridge.js → the_box_core.js → (Better xCloud) → overlay_ui.js
```

`the_box_core.js` captures the native `fetch`, `XMLHttpRequest` and `RTCPeerConnection` before Better xCloud is injected, so the classic mode can still delegate to Better xCloud without losing the passive observers used by the stats HUD and the streaming pill.

## Portal modes

| Mode | URL | Behaviour |
| --- | --- | --- |
| `play_xbox` | `https://play.xbox.com/<locale>` | The Box injects only `bx_bridge`, `the_box_core` and `overlay_ui`. |
| `classic_better_xcloud` | `https://www.xbox.com/<locale>/play` | The cached Better xCloud userscript is appended to the bundle. The native Rust guard redirects away from `play.xbox.com`, and `bx_bridge` mirrors the Rust configuration into `localStorage.BetterXcloud`. |

When Better xCloud is active, `the_box_core` keeps its passive observers (peer-connection state, region discovery, token capture) but returns pristine WebRTC objects and delegates network calls to the native implementations managed by Better xCloud.

## Network interception

`WebResourceRequested` is registered for the following filters:

- `play.xbox.com` documents and fetches;
- `www.xbox.com/*/play` documents and fetches;
- `gssv-play-prod.xboxlive.com` `POST /v2/login/user` and `POST /v1/offerings/user` (including subdomains, excluding `xhome.*`);
- `emerald.xboxservices.com/*`;
- every telemetry host, exact and subdomain.

For each request the handler can:

1. **Block telemetry** with a JSON body. `arc.msn.com` is treated specially: blocking the Iris advertising selection breaks the home layout on `play.xbox.com`, so the request is only blocked in classic mode, where the old UI and Better xCloud tolerate it. `X-Forwarded-For`/`Forwarded` always overwrite existing values so a proxy-provided header cannot leak the real client IP.
2. **Inject `X-Forwarded-For`** on `play.xbox.com` documents and on the GSSV auth/offerings endpoints. `emerald` additionally receives the RFC 7239 `Forwarded` header.
3. **Append the `OculusBrowser VR` token** to the `User-Agent` in classic mode, which tells the portal to use the desktop VR/controller layout expected by Better xCloud.

The `territory` cookie is cleared before the first navigation and whenever the configuration changes, because `play.xbox.com` prefers that cookie over the IP-derived territory. A stale value would keep the catalogue pinned to an old region.

### Native classic-portal guard

Microsoft intermittently bounces `www.xbox.com/play` back to `play.xbox.com` (`307`, then a service-worker shell served at `/`). In classic mode a native `NavigationStarting` handler therefore cancels main-frame navigations to `play.xbox.com` (except `/migration/clear`, Remote Play and launch routes) before the new portal loads, and asks the host event loop to navigate to the `/migration/clear` URL instead. The redirect is deferred through a navigation sink because calling `Navigate` from inside the event leaves a cancelled, errored page. The host waits `CLASSIC_MIGRATION_DELAY_MS` (500 ms) before following `/migration/clear`: navigating in the same instant the bounce is cancelled leaves that request stalled for ~60 s in WebView2. The native Rust limiter is the single shared redirect budget (sliding window of 12 redirects per 90 s); there is no duplicated JavaScript opt-out guard. When the budget is exhausted, the navigation is allowed and the new portal loads. The child-frame filter compares the event sender with the core WebView2 identity, since this WebView2 SDK does not expose `IsMainFrame` on `NavigationStartingEventArgs`.

## JavaScript layers

### `the_box_core.js`

- **Fetch hook** — clones `Request` objects safely, captures GSSV tokens passively, forwards the bypass header where the native layer cannot, retries the Remote Play `GET /state` request while the console is waking (`WNSError` / `WaitingForServerToRegister`), and delegates to `nativeFetch` once Better xCloud owns the session.
- **XHR hook** — passive token capture and optional telemetry simulation in classic mode.
- **Play optimizer** — rewrites the body of `/sessions/cloud/play` and `/sessions/home/play` to apply the requested resolution, locale and device information.
- **Configuration patch** — merges vibration, native mouse/keyboard and touch settings into `clientStreamingConfigOverrides`.
- **ICE patch** — optionally prefers IPv6 candidates and injects console host candidates for Remote Play. When neither feature applies, the response is returned untouched.
- **Peer-connection wrapper** — patches local/remote SDP for bitrate and codec profile, records live connections for the stats HUD, and reports stream state to the host.
- **Remote Play API** — `window.__THE_BOX_REMOTE_PLAY__` exposes `findGssvToken`, `listConsoles` and `launchConsole` to the panel.
- **Gamepad bridge** — replaces `navigator.getGamepads()` with a reader of the native shared buffer, emitting `gamepadconnected`/`gamepaddisconnected` and implementing `vibrationActuator.playEffect("dual-rumble")` over IPC.

### `overlay_ui.js`

Runs in a closed shadow root so portal CSS cannot affect it. It registers the host event callback immediately and buffers events until `document.body` exists. The HUD interval is created only while the HUD is visible; otherwise the panel is entirely event-driven.

### `bx_bridge.js`

Only runs in classic mode on `www.xbox.com` and `play.xbox.com`. It:

- pre-seeds `window.BX_FLAGS`;
- mirrors the Rust configuration into `localStorage.BetterXcloud` using the uppercase region keys expected by Better xCloud;
- intentionally does **not** install `window.AppInterface`, so Better xCloud runs in native Windows desktop mode.

## Gamepad shared memory

The host creates a 256-byte WebView2 shared buffer and posts it to the document with `PostSharedBufferToScript` (read-only). Each of the four XInput slots owns 16 `u32` words:

| Word | Contents |
| --- | --- |
| `+0` | `seq` — odd while a write is in progress |
| `+1` | `connected` (`0`/`1`) |
| `+2` | `buttons_mask` (W3C Standard Gamepad bit layout) |
| `+3` | left trigger (`f32` bits) |
| `+4` | right trigger (`f32` bits) |
| `+5` | left stick X (`f32` bits) |
| `+6` | left stick Y (`f32` bits) |
| `+7` | right stick X (`f32` bits) |
| `+8` | right stick Y (`f32` bits) |
| `+9` | `change_counter` |

Writers use a seqlock: the sequence becomes odd with release ordering, a release fence prevents the relaxed payload stores from being reordered ahead of it, then the sequence is published even. Readers retry if the sequence is odd or changed between the two reads. No IPC, `ExecuteScript` or JSON serialisation is involved while a controller is being used.

The page acknowledges shared-buffer attachment with a `gamepad_shm_ready` handshake. If posting or delivering the shared buffer fails, the bridge falls back to IPC: whole snapshots (and connection transitions) are sent through `window.chrome.webview` string messages (`xrs_gp:...` / `xrs_gp_conn:...`) and decoded by the JavaScript bridge. Games and the polling thread behave the same in both modes.

The polling interval is adaptive: 8 ms during active input, 16 ms when idle and 250 ms when no controller is connected. Snapshots are compared through a quantised key, so a resting pad emits nothing. Rumble requests honour their start delay and are deduplicated so repeated effect calls do not restart motors unnecessarily.

## IPC

The web layer talks to Rust through `window.ipc.postMessage(JSON)`. Requests are deserialised into `ipc::IpcRequest`; only messages from `play.xbox.com` and `www.xbox.com` are accepted. Host-to-web events are sent with `HostEvent` and serialised by `host_event_to_js`.

| Direction | Examples |
| --- | --- |
| Web → host | `ready`, `get_state`, `update_config`, `ping_regions`, `stream_state_changed`, `gamepad_rumble`, `gamepad_shm_ready`, `trim_memory`, `save_screenshot`, `discovered_regions` |
| Host → web | `state_sync`, `ping_results`, `memory_stats`, `bx_status`, `toast`, `toggle_panel` (gamepad connect/disconnect and the IPC snapshot fallback use lightweight WebView2 string messages) |

The document-start bootstrap is a small inline script that assigns `window.__THE_BOX_CONFIG__`; it is regenerated on every configuration change.

## Streaming and suspension

The injected WebRTC wrapper tracks stream launch and peer-connection state rather than trusting a single transition. Stream launch is guarded by a watchdog, and transient WebRTC `disconnected` states get a grace period before the stream is reported as ended, so brief network blips do not clear the streaming state, window title, prevent-sleep or process priorities.

While a stream is active, WebView2 helper processes inherit the configured priority when `process_priority` is not `normal`, capped at `AboveNormal`; idle helpers are left untouched. Better xCloud cache updates are deferred during streaming and applied afterwards.

WebView2 is suspended only when the app is hidden or minimised and no stream is active. The host records the real outcome of `TrySuspend` and resumes the webview when the window is restored or `TogglePanel` is requested, including restoring a hidden window. Configuration updates are saved with confirmation and roll back on failure, and the host sends a diff to the HUD when settings change.

## Testing

- **Rust**: unit tests cover URL/IPC validation, config round-trips and BOM handling, region catalogs, header formatting, host matching and memory snapshots. Run `cargo test`.
- **Static analysis**: `cargo clippy --all-targets -- -D warnings` is expected to stay clean.
- **JavaScript**: `node --check` validates syntax; the network and gamepad hooks are pure ES2020 with no DOM dependency outside the page guards.
- **Manual**: the panel exposes a WebRTC HUD and a memory tab; the release binary can be driven through the WebView2 DevTools protocol for end-to-end checks during development.

## Design constraints

- Keep the native core free of JavaScript evaluation in hot paths; prefer shared memory and one-shot messages.
- Never suspend WebView2 while a stream is active.
- Never log or persist Microsoft tokens; the WebView2 profile is the only place where session material lives.
- Treat every web response as untrusted input: validate JSON shapes before mutating them.
- Keep optional features best-effort: a failing telemetry block, cookie deletion or memory trim must never crash or block the stream.
