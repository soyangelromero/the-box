# The Box for Omarchy / Linux (x86_64)

Native Rust host that drives your installed **Google Chrome** (or **Chromium** as
fallback) via Chrome DevTools Protocol over an isolated pipe (`--remote-debugging-pipe`),
giving full feature parity with the Windows client without browser extensions.

## Features

- **Google Chrome first** (`/opt/google/chrome/chrome`, fallback `/usr/lib/chromium/chromium`
  or `THE_BOX_BROWSER=/path/to/browser`), launched cleanly without inheriting unrelated
  browser flags or extensions.
- **Full F9 settings parity**:
  - Modern (`play.xbox.com`) and Classic (`www.xbox.com/play` + **Better xCloud**)
    portal modes, with automatic Better xCloud download/update and native redirect guard.
  - Country bypass (`X-Forwarded-For` / `Forwarded` headers + `OculusBrowser VR` UA in
    classic mode) and network-level Microsoft telemetry blocking.
  - TCP latency probe across all 19 Azure streaming regions.
  - Real-time process-tree memory monitor (`/proc`) and V8/Blink memory trim.
  - Fullscreen toggle (`F11` / startup fullscreen), process priority (`nice`),
    and sleep inhibition (`systemd-inhibit`) during active streams.
  - Native Wayland + Intel/AMD VA-API zero-copy hardware video decoding and low-latency
    GPU/WebRTC flags.

## Install & Run

Extract the archive, enter `the-box-omarchy` and run `./install.sh` as your regular user.
Launch **The Box** from the application menu or run `~/.local/bin/the-box`.

```bash
./the-box --check
./the-box --browser /usr/lib/chromium/chromium   # optional override
```

Data and configuration are stored in `$XDG_DATA_HOME/the-box` (default
`~/.local/share/the-box`): `config.json`, `scripts/`, and isolated browser profiles
(`profile-chrome` / `profile`).

## Build from Source

```bash
bash linux/build.sh
```

The archive `the-box-omarchy-x86_64.tar.gz` is written one directory above the repository.
