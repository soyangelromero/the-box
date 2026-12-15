# Configuration reference

The Box stores its settings in:

```
%LOCALAPPDATA%\the-box\config.json
```

The file is created on first run. The in-app panel (`F9`) writes it automatically; manual edits are picked up on the next start. A UTF-8 BOM is tolerated, and a missing or invalid file falls back to the defaults below.

## Fields

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `portal_mode` | `"play_xbox"` \| `"classic_better_xcloud"` | `"play_xbox"` | Portal loaded in the webview. |
| `site_locale` | string | `"es-ES"` | Locale inserted into the portal URL (for example `en-US`). Invalid values fall back to `es-ES`. |
| `bypass_country` | `"off"` \| `"us"` \| `"br"` \| `"jp"` \| `"kr"` \| `"pl"` \| `"custom"` | `"us"` | Bypass server used for the `X-Forwarded-For` header. |
| `custom_bypass_ip` | string | `""` | IPv4/IPv6 address used when `bypass_country` is `"custom"`. |
| `preferred_region` | string | `"default"` | Azure streaming region ID (for example `"ChileCentral"`), or `"default"` to let the portal choose. |
| `stream_resolution` | `"auto"` \| `"p720"` \| `"p1080"` \| `"p1080_hq"` | `"p1080_hq"` | Requested cloud streaming resolution. |
| `remote_play_resolution` | `"auto"` \| `"p720"` \| `"p1080"` \| `"p1080_hq"` | `"p1080"` | Requested Remote Play resolution. |
| `stream_locale` | string | `"default"` | Streaming locale, or `"default"` to keep the account/portal locale. |
| `max_video_bitrate_kbps` | integer | `0` | Maximum video bitrate in kbps. `0` means automatic (portal default). In classic (Better xCloud) mode values are clamped to 15360 kbps. |
| `codec_profile` | `"default"` \| `"high"` \| `"low"` | `"high"` | H.264 profile preference applied to the SDP. |
| `prefer_ipv6` | boolean | `false` | Prefer IPv6 ICE candidates for cloud streaming. |
| `remote_play_prefer_ipv6` | boolean | `false` | Prefer IPv6 ICE candidates for Remote Play. |
| `native_mkb_mode` | `"default"` \| `"on"` \| `"off"` | `"default"` | Native mouse/keyboard handling for cloud games. |
| `enable_vibration` | boolean | `true` | Enable controller rumble. |
| `block_telemetry` | boolean | `true` | Block known telemetry hosts before they leave WebView2. |
| `show_stats_hud` | boolean | `false` | Show the WebRTC statistics HUD when a stream starts. |
| `prevent_sleep` | boolean | `true` | Prevent the display/system from sleeping during a stream. |
| `process_priority` | `"normal"` \| `"above_normal"` \| `"high"` | `"above_normal"` | Process priority class requested for `the-box.exe`. |
| `auto_update_bx` | boolean | `true` | Check for and refresh the cached Better xCloud userscript automatically on a ~24 h cadence (`auto_update_due`); updates are deferred while a stream is active. |
| `low_latency_flags` | boolean | `true` | Add GPU/hardware-overlay Chromium switches. Requires an app restart. |

## Notes

- Changing `portal_mode`, `site_locale`, `bypass_country` or `custom_bypass_ip` reloads or navigates the webview and clears the stale `territory` cookie.
- The `territory` cookie is session-scoped and is also cleared at startup. It only exists to let the server pick the catalogue region from the spoofed IP.
- `custom_bypass_ip` must contain a plain IP address, not a hostname or a port.
- The release profile uses `strip = true` and `panic = "abort"`; there is intentionally no crash reporter.
- Configuration changes from the panel are saved with confirmation and rolled back if writing fails; a diff of the effective settings is sent to the HUD.
- Legacy data-directory migration is retried on each launch until it succeeds or the old directory no longer exists.
