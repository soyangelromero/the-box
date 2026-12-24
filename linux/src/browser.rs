//! Browser discovery, performance-tuned flags, and CDP pipe spawning for Linux.

use crate::config::AppConfig;
use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::io::FromRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

#[derive(Debug, Clone)]
pub struct BrowserInfo {
    pub path: PathBuf,
    pub display_name: &'static str,
    pub profile_dir_name: &'static str,
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

fn classify_browser(path: &Path) -> (&'static str, &'static str) {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.contains("chrome") && !lower.contains("chromium") {
        ("Chrome", "profile-chrome")
    } else if lower.contains("brave") {
        ("Brave", "profile-brave")
    } else {
        ("Chromium", "profile")
    }
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Discovers the best Chromium-based browser on the system.
///
/// Prefers direct native binaries (e.g. `/opt/google/chrome/chrome` and
/// `/usr/lib/chromium/chromium`) over distro wrapper scripts so external
/// flags and unrelated extensions from `~/.config/chromium-flags.conf` are not
/// injected into The Box.
pub fn discover_browser(override_path: Option<&str>) -> io::Result<BrowserInfo> {
    let env_override = env::var("THE_BOX_BROWSER")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let Some(raw) = override_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(env_override.as_deref())
    {
        let path = if raw.contains('/') {
            PathBuf::from(raw)
        } else {
            find_in_path(raw).unwrap_or_else(|| PathBuf::from(raw))
        };
        if is_executable_file(&path) {
            let (display_name, profile_dir_name) = classify_browser(&path);
            return Ok(BrowserInfo {
                path,
                display_name,
                profile_dir_name,
            });
        }
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Configured browser not found or not executable: {raw}"),
        ));
    }

    const DIRECT_CANDIDATES: &[&str] = &[
        "/opt/google/chrome/chrome",
        "/opt/google/chrome-beta/chrome",
        "/opt/google/chrome-unstable/chrome",
        "/usr/lib/chromium/chromium",
        "/usr/lib/chromium-browser/chromium-browser",
        "/opt/brave.com/brave/brave",
    ];

    for candidate in DIRECT_CANDIDATES {
        let path = Path::new(candidate);
        if is_executable_file(path) {
            let (display_name, profile_dir_name) = classify_browser(path);
            return Ok(BrowserInfo {
                path: path.to_path_buf(),
                display_name,
                profile_dir_name,
            });
        }
    }

    for name in [
        "google-chrome-stable",
        "google-chrome",
        "chromium",
        "chromium-browser",
        "brave",
    ] {
        if let Some(path) = find_in_path(name) {
            let (display_name, profile_dir_name) = classify_browser(&path);
            return Ok(BrowserInfo {
                path,
                display_name,
                profile_dir_name,
            });
        }
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "No Google Chrome or Chromium binary found. Install google-chrome or chromium, or set THE_BOX_BROWSER.",
    ))
}

pub fn browser_version(browser: &BrowserInfo) -> io::Result<String> {
    let output = Command::new(&browser.path)
        .arg("--version")
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "{} --version failed",
            browser.path.display()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub fn write_splash_file(app_dir: &Path, splash_html: &str) -> io::Result<String> {
    fs::create_dir_all(app_dir)?;
    let path = app_dir.join("splash.html");
    fs::write(&path, splash_html.as_bytes())?;
    let url = url::Url::from_file_path(&path)
        .map_err(|_| io::Error::other("Could not build file:// URL for splash.html"))?;
    Ok(url.to_string())
}

/// Builds performance-tuned Chrome/Chromium arguments for Linux & Wayland.
pub fn build_launch_args(
    config: &AppConfig,
    profile_dir: &Path,
    splash_data_url: &str,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::with_capacity(48);

    // Wayland native rendering + IME when running under Wayland (e.g. Hyprland/Omarchy).
    if env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
        args.push("--ozone-platform=wayland".into());
        args.push("--ozone-platform-hint=wayland".into());
        args.push("--enable-wayland-ime".into());
        args.push("--disable-vulkan".into());
    }

    // Match Omarchy / freedesktop secret-service keyring when D-Bus session exists.
    if env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|v| !v.is_empty()) {
        args.push("--password-store=gnome-libsecret".into());
    }

    // Isolated profile and CDP pipe transport (zero open network ports).
    let mut user_data_flag = OsString::from("--user-data-dir=");
    user_data_flag.push(profile_dir);
    args.push(user_data_flag);
    args.push("--remote-debugging-pipe".into());

    // Hardware video decode (VA-API zero-copy GL) & GPU compositing.
    args.push("--enable-gpu-rasterization".into());
    args.push("--enable-zero-copy".into());
    args.push("--enable-accelerated-video-decode".into());
    args.push("--enable-accelerated-mjpeg-decode".into());
    args.push(
        "--enable-features=AcceleratedVideoDecodeLinuxGL,AcceleratedVideoDecodeLinuxZeroCopyGL,AcceleratedVideoEncoder,VaapiIgnoreDriverChecks"
            .into(),
    );

    // Low-latency GPU & WebRTC scheduling flags.
    if config.low_latency_flags {
        args.push("--ignore-gpu-blocklist".into());
        args.push("--enable-hardware-overlays=single-fullscreen,single-on-top,underlay".into());
        args.push("--disable-renderer-backgrounding".into());
        args.push("--disable-background-timer-throttling".into());
        args.push("--disable-backgrounding-occluded-windows".into());
    }

    // Strip background bloat, telemetry, extensions, and on-device AI models.
    for flag in [
        "--autoplay-policy=no-user-gesture-required",
        "--no-first-run",
        "--no-default-browser-check",
        "--no-pings",
        "--metrics-recording-only",
        "--disable-extensions",
        "--disable-component-extensions-with-background-pages",
        "--disable-component-update",
        "--disable-background-networking",
        "--disable-sync",
        "--disable-translate",
        "--disable-default-apps",
        "--disable-breakpad",
        "--disable-crash-reporter",
        "--disable-in-process-stack-traces",
        "--disable-speech-api",
        "--disable-domain-reliability",
        "--disable-client-side-phishing-detection",
        "--disable-notifications",
        "--disable-print-preview",
        "--renderer-process-limit=2",
        "--disk-cache-size=268435456",
        "--media-cache-size=33554432",
        "--disable-features=Translate,BackForwardCache,MediaRouter,OptimizationHints,InterestFeedContentSuggestions,AutofillServerCommunication,PreloadMediaEngagementData,SpareRendererForSitePerProcess,OptimizationGuideModelDownloading,OptimizationHintsFetching,OptimizationTargetPrediction,OptimizationGuideOnDeviceModel,OnDeviceModelService",
        "--class=the-box",
    ] {
        args.push(flag.into());
    }

    if config.start_fullscreen {
        args.push("--start-fullscreen".into());
    }

    args.push(format!("--app={splash_data_url}").into());
    args
}

pub struct SpawnedBrowser {
    pub child: Child,
    pub cdp_write: File,
    pub cdp_read: File,
}

fn make_cloexec_pipe() -> io::Result<(libc::c_int, libc::c_int)> {
    let mut fds = [0 as libc::c_int; 2];
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((fds[0], fds[1]))
}

/// Spawns the browser with CDP connected over file descriptors 3 (read) and 4 (write).
pub fn spawn_with_cdp_pipe(
    browser: &BrowserInfo,
    profile_dir: &Path,
    config: &AppConfig,
    splash_html: &str,
) -> io::Result<SpawnedBrowser> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(profile_dir)?;

    let app_dir = profile_dir.parent().unwrap_or(profile_dir);
    let splash_url = write_splash_file(app_dir, splash_html)?;
    let args = build_launch_args(config, profile_dir, &splash_url);

    // Pipe 1: parent writes -> child reads on fd 3.
    let (child_read, parent_write) = make_cloexec_pipe()?;
    // Pipe 2: child writes on fd 4 -> parent reads.
    let (parent_read, child_write) = match make_cloexec_pipe() {
        Ok(pair) => pair,
        Err(err) => {
            unsafe {
                libc::close(child_read);
                libc::close(parent_write);
            }
            return Err(err);
        }
    };

    let debug = env::var_os("THE_BOX_DEBUG").is_some();
    let mut cmd = Command::new(&browser.path);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(if debug {
            Stdio::inherit()
        } else {
            Stdio::null()
        });

    // SAFETY: only async-signal-safe syscalls (`fcntl`, `dup2`, `close`) run in `pre_exec`.
    unsafe {
        cmd.pre_exec(move || {
            // Move both pipe ends to >= 10 first so dup2(.., 3) and dup2(.., 4) never collide.
            let r_tmp = libc::fcntl(child_read, libc::F_DUPFD_CLOEXEC, 10);
            if r_tmp < 0 {
                return Err(io::Error::last_os_error());
            }
            let w_tmp = libc::fcntl(child_write, libc::F_DUPFD_CLOEXEC, 10);
            if w_tmp < 0 {
                libc::close(r_tmp);
                return Err(io::Error::last_os_error());
            }
            if libc::dup2(r_tmp, 3) < 0 {
                libc::close(r_tmp);
                libc::close(w_tmp);
                return Err(io::Error::last_os_error());
            }
            if libc::dup2(w_tmp, 4) < 0 {
                libc::close(r_tmp);
                libc::close(w_tmp);
                return Err(io::Error::last_os_error());
            }
            libc::close(r_tmp);
            libc::close(w_tmp);
            if libc::fcntl(3, libc::F_SETFD, 0) < 0 || libc::fcntl(4, libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let spawn_result = cmd.spawn();
    unsafe {
        libc::close(child_read);
        libc::close(child_write);
    }

    match spawn_result {
        Ok(child) => {
            let cdp_write = unsafe { File::from_raw_fd(parent_write) };
            let cdp_read = unsafe { File::from_raw_fd(parent_read) };
            Ok(SpawnedBrowser {
                child,
                cdp_write,
                cdp_read,
            })
        }
        Err(err) => {
            unsafe {
                libc::close(parent_write);
                libc::close(parent_read);
            }
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_launch_args_includes_performance_and_low_latency_flags() {
        let cfg = AppConfig {
            low_latency_flags: true,
            start_fullscreen: true,
            ..Default::default()
        };
        let args: Vec<String> = build_launch_args(&cfg, Path::new("/tmp/p"), "data:text/html,hi")
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();

        assert!(args.iter().any(|a| a == "--remote-debugging-pipe"));
        assert!(args.iter().any(|a| a == "--disable-extensions"));
        assert!(args.iter().any(|a| a == "--ignore-gpu-blocklist"));
        assert!(args.iter().any(|a| a == "--start-fullscreen"));
        assert!(args
            .iter()
            .any(|a| a.contains("AcceleratedVideoDecodeLinuxZeroCopyGL")));
        assert!(args.iter().any(|a| a.contains("OnDeviceModelService")));
    }

    #[test]
    fn build_launch_args_omits_low_latency_and_fullscreen_when_disabled() {
        let cfg = AppConfig {
            low_latency_flags: false,
            start_fullscreen: false,
            ..Default::default()
        };
        let args: Vec<String> = build_launch_args(&cfg, Path::new("/tmp/p"), "data:text/html,hi")
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();

        assert!(!args.iter().any(|a| a == "--ignore-gpu-blocklist"));
        assert!(!args.iter().any(|a| a == "--start-fullscreen"));
    }
}
