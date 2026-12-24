# Configuration

[README](../README.md) / Configuration

Press **F9** (or **Ctrl + Shift + X**) to open the panel and **Esc** to close it. It has six tabs: **General**, **Video**, **Network**, **Controller**, **Remote Play** and **Performance**. **Video** appears only when The Box manages streaming; while Better xCloud is active, that tab is hidden and skipped by keyboard and controller navigation.
Move between rows with **↑/↓** (**↑** from the first row returns to the tab bar and **↓** from a tab enters its rows), change values or switch focused tabs with **←/→**, jump with **Home/End**, and activate with **Enter**. With a controller, **LB/RB** switch tabs, the **D-pad** moves and adjusts values, **A** selects and **B** closes. Text fields keep their normal cursor keys. **Reset** and **Save changes** are part of the same row navigation.

Save between sessions because applying a change can reload the portal.
Selecting a region updates the draft. **Save changes** applies the draft across tabs.
**Reset** restores The Box defaults after confirmation. It leaves Better xCloud preferences and the native updater switch untouched.
The HUD toggle under **F9 → Performance** (or **Ctrl + Shift + S**) saves immediately without reloading or applying pending edits.

## App language

Open **F9 → General → The Box language** to select **Automatic (Windows)**, Spanish, English or Brazilian Portuguese. The choice applies to The Box's panel, Windows tray menu and startup splash. Automatic uses the Windows display language, with English as the fallback for unsupported languages. Portal and game language are configured separately.

| Key | Default | Accepted values |
| --- | --- | --- |
| `ui_language` | `"auto"` | `"auto"`, `"es"`, `"en"` or `"pt-BR"`. An unrecognized string uses `"auto"`. |

## Edit the file

Close The Box before editing `%LOCALAPPDATA%\the-box\config.json`. Save as UTF-8 and reopen the app.
A byte order mark is accepted. The app writes the file when you save settings.

Missing keys inherit their defaults. If the file is unreadable, contains malformed JSON or
uses an invalid enum value, the app loads **all defaults**. Keep a backup before replacing the file.

This minimal example uses the normal network location, an English portal and an automatic bitrate cap.
Merge the keys into your existing file to keep other preferences.

```json
{
  "site_locale": "en-US",
  "bypass_country": "off",
  "preferred_region": "default",
  "max_video_bitrate_kbps": 0
}
```

## Portal and location

| Key | Default | Accepted values and effect |
| --- | --- | --- |
| `portal_mode` | `"play_xbox"` | `"play_xbox"` for the modern portal or `"classic_better_xcloud"` for the classic portal with Better xCloud. |
| `site_locale` | `"es-ES"` | Portal URL locale, such as `"en-US"`. |
| `bypass_country` | `"us"` | `"off"`, `"us"`, `"br"`, `"jp"`, `"kr"`, `"pl"` or `"custom"`. Controls the country override on selected requests. |
| `custom_bypass_ip` | `""` | Plain IPv4 or IPv6 address for `"custom"`. A hostname, a port or an invalid address disables the override. |
| `preferred_region` | `"default"` | Let Xbox choose or request a [region ID](../src/regions.rs) such as `"EastUS"` or `"ChileCentral"` when offered. |
| `stream_locale` | `"default"` | Leave the stream language to the service or request a locale such as `"en-US"`. |

A country override can affect the catalog. A preferred region selects a streaming endpoint.
Neither setting changes your network route. Availability depends on the service and account.

The app trims `site_locale` and accepts 2 to 16 ASCII letters, digits or hyphens.
Other values fall back to `es-ES` when building the URL.
Changing the portal, site locale, bypass country or custom IP clears the previous territory cookie.

## Video and connectivity

| Key | Default | Accepted values and effect |
| --- | --- | --- |
| `stream_resolution` | `"p1080_hq"` | Cloud video request. Choose `"auto"`, `"p720"`, `"p1080"` or `"p1080_hq"`. |
| `remote_play_resolution` | `"p1080"` | Same choices for your console. |
| `max_video_bitrate_kbps` | `0` | Nonnegative integer in kbps. Zero leaves bitrate automatic. The native panel caps input at 25,000. Better xCloud manages its own bitrate. |
| `remote_play_max_video_bitrate_kbps` | `null` | Inherit Cloud when blank, use `0` for automatic or choose a cap in kbps. |
| `remote_play_codec_profile` | `null` | Inherit Cloud or choose a separate codec profile. |
| `codec_profile` | `"high"` | H.264 preference. Choose `"default"`, `"high"` or `"low"`. |
| `prefer_ipv6` | `false` | Prefer IPv6 connection candidates for cloud games. |
| `remote_play_prefer_ipv6` | `false` | Prefer IPv6 connection candidates for Remote Play. |

Resolution and bitrate are requests. Press **Ctrl + Shift + S** to see the actual incoming stream.
In the panel, cloud video settings are under **F9 → Video** while The Box manages streaming. Better xCloud uses its own video controls, so **Video** is hidden when Better xCloud is active.

## Input and performance

Use JSON booleans (`true` or `false`) without quotes for the switches below.

| Key | Default | Accepted values and effect |
| --- | --- | --- |
| `native_mkb_mode` | `"default"` | Native mouse and keyboard preference. Choose `"default"`, `"on"` or `"off"`. Game support varies. |
| `enable_vibration` | `true` | Allow controller rumble. |
| `start_fullscreen` | `false` | Start in borderless fullscreen. |
| `show_stats_hud` | `false` | Display the WebRTC statistics overlay. |
| `prevent_sleep` | `true` | Keep the display and system awake during streaming. |
| `process_priority` | `"above_normal"` | Windows host priority. Choose `"normal"`, `"above_normal"` or `"high"`. |
| `low_latency_flags` | `true` | Enable extra Chromium GPU and overlay switches. **Restart the app** to apply changes. |
| `block_telemetry` | `true` | Block known telemetry hosts. Modern mode allows Iris for the home page layout. |
| `auto_update_bx` | `true` | Check for a stale Better xCloud cache in classic mode at startup and when applying settings. |

## The Box updates

Use **Update The Box from GitHub** in the Windows tray to install a newer stable release for the next launch.
Enable **Update The Box at startup** for automatic updates at startup. This is off by default and stored separately
in `auto-update.enabled` under the app data directory. Only the tray changes this preference.
The updater requires a writable folder and an executable named `the-box.exe`. It checks the asset against GitHub's SHA-256 digest
and keeps the previous binary as `the-box.<version>.bak`. The digest checks integrity and is not a publisher signature.

## Better xCloud updates

Classic mode downloads a missing or invalid script even with automatic updates off.
With updates enabled, a refresh is due after 24 hours or when metadata is missing or mismatched.
You can also request an update from **F9 → General → Download / Update Better xCloud**. If a stream is active, the app waits
until it ends before reloading the classic portal.

See the [configuration model](../src/config.rs) for defaults and the
[architecture guide](ARCHITECTURE.md) for the save and reload sequence.
