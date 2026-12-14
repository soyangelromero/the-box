//! Persisted application configuration and filesystem path helpers.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Which Xbox web portal is loaded in the main webview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PortalMode {
    /// Modern `play.xbox.com` streaming portal.
    #[default]
    PlayXbox,
    /// Classic `www.xbox.com` portal enhanced by Better xCloud.
    ClassicBetterXcloud,
}

/// Country whose bypass server is used to reach the streaming backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BypassCountry {
    /// Do not route through a bypass server.
    Off,
    /// United States.
    #[default]
    Us,
    /// Brazil.
    Br,
    /// Japan.
    Jp,
    /// South Korea.
    Kr,
    /// Poland.
    Pl,
    /// User supplied IP address.
    Custom,
}

/// Preferred streaming resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StreamResolution {
    /// Let the portal negotiate the resolution.
    Auto,
    /// 720p.
    P720,
    /// 1080p.
    P1080,
    /// 1080p high quality (higher bitrate).
    #[default]
    P1080Hq,
}

/// Codec preference passed to the streaming portal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CodecProfile {
    /// Leave the portal default.
    Default,
    /// Prefer higher quality codecs.
    #[default]
    High,
    /// Prefer lower latency/bandwidth codecs.
    Low,
}

/// How native mouse/keyboard input is handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NativeMkbMode {
    /// Let Better xCloud decide.
    #[default]
    Default,
    /// Force native mouse/keyboard.
    On,
    /// Disable native mouse/keyboard.
    Off,
}

/// Process priority applied to the app and its webview processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProcessPriority {
    /// Normal priority.
    Normal,
    /// Slightly above normal.
    #[default]
    AboveNormal,
    /// High priority.
    High,
}

/// Full application configuration persisted as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Which portal to load.
    pub portal_mode: PortalMode,
    /// Locale used in the portal URL (for example `es-ES`).
    pub site_locale: String,
    /// Bypass country for the streaming backend.
    pub bypass_country: BypassCountry,
    /// Custom bypass IP used when [`BypassCountry::Custom`] is selected.
    pub custom_bypass_ip: String,
    /// Preferred Azure region, or `default`.
    pub preferred_region: String,
    /// Streaming resolution.
    pub stream_resolution: StreamResolution,
    /// Resolution used for remote play.
    pub remote_play_resolution: StreamResolution,
    /// Streaming locale or `default`.
    pub stream_locale: String,
    /// Maximum video bitrate in kbps (0 means automatic).
    pub max_video_bitrate_kbps: u32,
    /// Codec profile preference.
    pub codec_profile: CodecProfile,
    /// Prefer IPv6 for streaming.
    pub prefer_ipv6: bool,
    /// Prefer IPv6 for remote play.
    pub remote_play_prefer_ipv6: bool,
    /// Native mouse/keyboard handling.
    pub native_mkb_mode: NativeMkbMode,
    /// Enable controller vibration.
    pub enable_vibration: bool,
    /// Block known telemetry endpoints.
    pub block_telemetry: bool,
    /// Show the in-stream statistics HUD.
    pub show_stats_hud: bool,
    /// Prevent the system from sleeping while streaming.
    pub prevent_sleep: bool,
    /// Process priority to request.
    pub process_priority: ProcessPriority,
    /// Automatically update the Better xCloud userscript.
    pub auto_update_bx: bool,
    /// Apply low latency network flags.
    pub low_latency_flags: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            portal_mode: PortalMode::PlayXbox,
            site_locale: "es-ES".to_string(),
            bypass_country: BypassCountry::Us,
            custom_bypass_ip: String::new(),
            preferred_region: "default".to_string(),
            stream_resolution: StreamResolution::P1080Hq,
            remote_play_resolution: StreamResolution::P1080,
            stream_locale: "default".to_string(),
            max_video_bitrate_kbps: 0,
            codec_profile: CodecProfile::High,
            prefer_ipv6: false,
            remote_play_prefer_ipv6: false,
            native_mkb_mode: NativeMkbMode::Default,
            enable_vibration: true,
            block_telemetry: true,
            show_stats_hud: false,
            prevent_sleep: true,
            process_priority: ProcessPriority::AboveNormal,
            auto_update_bx: true,
            low_latency_flags: true,
        }
    }
}

/// Root folder for application data.
pub fn app_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("the-box")
}

/// Moves the pre-rename application data directory to [`app_data_dir`] once.
///
/// The move preserves the configuration, the WebView2 login session and the
/// cached Better xCloud script. If the old directory is missing or the new one
/// already exists, this is a no-op. Failure (for example, because an older
/// build still holds the WebView2 profile open) is ignored: the app then starts
/// with a fresh profile instead of refusing to launch.
pub fn migrate_legacy_data_dir() {
    let Some(local) = dirs::data_local_dir() else {
        return;
    };
    migrate_dir(&local.join("xcloud-rs"), &app_data_dir());
}

fn migrate_dir(old: &Path, new: &Path) {
    if !new.exists() && old.is_dir() {
        let _ = std::fs::rename(old, new);
    }
}

/// Folder used by WebView2 for its user data profile.
pub fn webview_data_dir() -> PathBuf {
    app_data_dir().join("webview2")
}

/// Folder where downloaded userscripts are cached.
pub fn scripts_dir() -> PathBuf {
    app_data_dir().join("scripts")
}

/// Folder where screenshots are written.
pub fn screenshots_dir() -> PathBuf {
    dirs::picture_dir()
        .map(|p| p.join("The Box"))
        .unwrap_or_else(|| app_data_dir().join("screenshots"))
}

/// Path of the persisted configuration file.
pub fn config_file_path() -> PathBuf {
    app_data_dir().join("config.json")
}

impl AppConfig {
    /// Loads the configuration from `path`, falling back to defaults when the
    /// file is missing or cannot be parsed.
    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| {
                // Files written by some Windows editors include a UTF-8 BOM,
                // which `serde_json` rejects; strip it instead of silently
                // resetting every user setting to defaults.
                let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
                serde_json::from_str(raw).ok()
            })
            .unwrap_or_default()
    }

    /// Loads the configuration from [`config_file_path`].
    pub fn load() -> Self {
        Self::load_from(&config_file_path())
    }

    /// Writes the configuration to `path` atomically.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let json = serde_json::to_string_pretty(self)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        let tmp = tmp_path(path);
        std::fs::write(&tmp, json)?;
        if let Err(err) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        Ok(())
    }

    /// Writes the configuration to [`config_file_path`].
    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&config_file_path())
    }

    /// Resolves the bypass IP that should be injected into the page, if any.
    pub fn resolved_bypass_ip(&self) -> Option<String> {
        match self.bypass_country {
            BypassCountry::Off => None,
            BypassCountry::Custom => self
                .custom_bypass_ip
                .trim()
                .parse::<IpAddr>()
                .ok()
                .map(|ip| ip.to_string()),
            other => crate::regions::bypass_ip_for(other).map(str::to_string),
        }
    }

    /// Returns the configured site locale when it looks valid, otherwise `es-ES`.
    pub fn sanitized_locale(&self) -> String {
        let locale = self.site_locale.trim();
        let valid_length = (2..=16).contains(&locale.len());
        let valid_chars = locale
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if valid_length && valid_chars {
            locale.to_string()
        } else {
            "es-ES".to_string()
        }
    }

    /// Builds the portal URL for the currently selected [`PortalMode`].
    pub fn target_url(&self) -> String {
        let locale = self.sanitized_locale();
        match self.portal_mode {
            PortalMode::PlayXbox => {
                format!("https://play.xbox.com/{}", locale.to_ascii_lowercase())
            }
            PortalMode::ClassicBetterXcloud => format!("https://www.xbox.com/{locale}/play"),
        }
    }

    /// Builds the `/migration/clear` URL that clears Microsoft's migration
    /// cookie and redirects back to [`Self::target_url`].
    ///
    /// Used by the native navigation hook in classic mode: cancelling a
    /// navigation to `play.xbox.com` and navigating here instead keeps the
    /// classic portal even when `www.xbox.com` bounces back stronger.
    pub fn classic_migration_url(&self) -> String {
        format!(
            "https://play.xbox.com/migration/clear?returnUrl={}",
            percent_encode_component(&self.target_url())
        )
    }
}

/// Percent-encodes a URL component value (same set as JavaScript
/// `encodeURIComponent` for the characters that appear in portal URLs).
fn percent_encode_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_owned();
    os.push(".tmp");
    PathBuf::from(os)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir() -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("the-box-config-{}-{nanos}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults_match_specification() {
        let config = AppConfig::default();
        assert_eq!(config.portal_mode, PortalMode::PlayXbox);
        assert_eq!(config.site_locale, "es-ES");
        assert_eq!(config.bypass_country, BypassCountry::Us);
        assert_eq!(config.custom_bypass_ip, "");
        assert_eq!(config.preferred_region, "default");
        assert_eq!(config.stream_resolution, StreamResolution::P1080Hq);
        assert_eq!(config.remote_play_resolution, StreamResolution::P1080);
        assert_eq!(config.stream_locale, "default");
        assert_eq!(config.max_video_bitrate_kbps, 0);
        assert_eq!(config.codec_profile, CodecProfile::High);
        assert!(!config.prefer_ipv6);
        assert!(!config.remote_play_prefer_ipv6);
        assert_eq!(config.native_mkb_mode, NativeMkbMode::Default);
        assert!(config.enable_vibration);
        assert!(config.block_telemetry);
        assert!(!config.show_stats_hud);
        assert!(config.prevent_sleep);
        assert_eq!(config.process_priority, ProcessPriority::AboveNormal);
        assert!(config.auto_update_bx);
        assert!(config.low_latency_flags);
    }

    #[test]
    fn serde_roundtrip_preserves_values() {
        let config = AppConfig {
            portal_mode: PortalMode::ClassicBetterXcloud,
            site_locale: "en-US".to_string(),
            bypass_country: BypassCountry::Custom,
            custom_bypass_ip: "203.0.113.7".to_string(),
            stream_resolution: StreamResolution::P720,
            codec_profile: CodecProfile::Low,
            max_video_bitrate_kbps: 12_000,
            enable_vibration: false,
            ..AppConfig::default()
        };

        let json = serde_json::to_string(&config).unwrap();
        let restored: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, config);
    }

    #[test]
    fn partial_json_uses_defaults() {
        let config: AppConfig =
            serde_json::from_str(r#"{"portal_mode":"classic_better_xcloud"}"#).unwrap();
        assert_eq!(config.portal_mode, PortalMode::ClassicBetterXcloud);
        assert_eq!(config.site_locale, "es-ES");
        assert_eq!(config.bypass_country, BypassCountry::Us);
        assert!(config.enable_vibration);
    }

    #[test]
    fn resolved_bypass_ip_handles_all_modes() {
        let mut config = AppConfig::default();
        assert_eq!(
            config.resolved_bypass_ip().as_deref(),
            Some("143.244.47.65")
        );

        config.bypass_country = BypassCountry::Br;
        assert_eq!(
            config.resolved_bypass_ip().as_deref(),
            Some("169.150.198.66")
        );

        config.bypass_country = BypassCountry::Off;
        assert_eq!(config.resolved_bypass_ip(), None);

        config.bypass_country = BypassCountry::Custom;
        config.custom_bypass_ip = " 10.20.30.40 ".to_string();
        assert_eq!(config.resolved_bypass_ip().as_deref(), Some("10.20.30.40"));

        config.custom_bypass_ip = "not-an-ip".to_string();
        assert_eq!(config.resolved_bypass_ip(), None);

        config.custom_bypass_ip = "::1".to_string();
        assert_eq!(config.resolved_bypass_ip().as_deref(), Some("::1"));
    }

    #[test]
    fn target_url_follows_portal_mode() {
        let config = AppConfig::default();
        assert_eq!(config.target_url(), "https://play.xbox.com/es-es");

        let config = AppConfig {
            portal_mode: PortalMode::ClassicBetterXcloud,
            site_locale: "en-US".to_string(),
            ..AppConfig::default()
        };
        assert_eq!(config.target_url(), "https://www.xbox.com/en-US/play");
    }

    #[test]
    fn classic_migration_url_clears_and_returns_to_classic_portal() {
        let config = AppConfig {
            portal_mode: PortalMode::ClassicBetterXcloud,
            site_locale: "en-US".to_string(),
            ..AppConfig::default()
        };
        assert_eq!(
            config.classic_migration_url(),
            "https://play.xbox.com/migration/clear?returnUrl=https%3A%2F%2Fwww.xbox.com%2Fen-US%2Fplay"
        );
    }

    #[test]
    fn sanitized_locale_rejects_bad_values() {
        assert_eq!(AppConfig::default().sanitized_locale(), "es-ES");

        let mut config = AppConfig {
            site_locale: "pt-BR".to_string(),
            ..AppConfig::default()
        };
        assert_eq!(config.sanitized_locale(), "pt-BR");

        config.site_locale = "x".to_string();
        assert_eq!(config.sanitized_locale(), "es-ES");

        config.site_locale = "bad locale".to_string();
        assert_eq!(config.sanitized_locale(), "es-ES");

        config.site_locale = "a".repeat(17);
        assert_eq!(config.sanitized_locale(), "es-ES");
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = temp_dir();
        let path = dir.join("nested").join("config.json");

        let config = AppConfig {
            portal_mode: PortalMode::ClassicBetterXcloud,
            site_locale: "ja-JP".to_string(),
            stream_resolution: StreamResolution::Auto,
            ..AppConfig::default()
        };
        config.save_to(&path).unwrap();

        assert!(path.is_file());
        assert_eq!(AppConfig::load_from(&path), config);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_missing_or_corrupt_falls_back_to_default() {
        let dir = temp_dir();
        let missing = dir.join("missing.json");
        assert_eq!(AppConfig::load_from(&missing), AppConfig::default());

        let corrupt = dir.join("corrupt.json");
        std::fs::write(&corrupt, "{ not valid json").unwrap();
        assert_eq!(AppConfig::load_from(&corrupt), AppConfig::default());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_tolerates_utf8_bom() {
        let dir = temp_dir();
        let path = dir.join("bom.json");
        let config = AppConfig {
            portal_mode: PortalMode::PlayXbox,
            bypass_country: BypassCountry::Off,
            ..AppConfig::default()
        };
        let json = serde_json::to_string_pretty(&config).unwrap();
        std::fs::write(&path, format!("\u{feff}{json}")).unwrap();

        let loaded = AppConfig::load_from(&path);
        assert_eq!(loaded.portal_mode, PortalMode::PlayXbox);
        assert_eq!(loaded.bypass_country, BypassCountry::Off);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrates_legacy_data_directory_once() {
        let dir = temp_dir();
        let old = dir.join("xcloud-rs");
        let new = dir.join("the-box");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("config.json"), "{}").unwrap();

        migrate_dir(&old, &new);

        assert!(new.join("config.json").is_file());
        assert!(!old.exists());

        // A later run must leave the migrated directory untouched.
        migrate_dir(&old, &new);
        assert!(new.join("config.json").is_file());
        assert!(!old.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_helpers_are_consistent() {
        assert_eq!(webview_data_dir(), app_data_dir().join("webview2"));
        assert_eq!(scripts_dir(), app_data_dir().join("scripts"));
        assert_eq!(config_file_path(), app_data_dir().join("config.json"));
        assert!(
            screenshots_dir().ends_with("The Box") || screenshots_dir().ends_with("screenshots")
        );
    }
}
