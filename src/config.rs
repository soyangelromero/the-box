//! Persisted application configuration and filesystem path helpers.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Which Xbox web portal the browser-based versions load. Kept so that both
/// can share the same file.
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

/// Process priority of the app.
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

/// What turns the voice of the player into text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DictationEngine {
    /// Superwhisper while it is installed, or else The Box.
    #[default]
    Auto,
    /// The program of the same name.
    Superwhisper,
    /// The Box itself, with a model that runs on this computer.
    TheBox,
}

/// Language the player dictates in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DictationLanguage {
    /// The one of the interface.
    #[default]
    Auto,
    Spanish,
    English,
    Portuguese,
    Italian,
}

impl DictationLanguage {
    pub fn code(self) -> &'static str {
        match self {
            Self::Auto => crate::i18n::tr("es", "en", "pt"),
            Self::Spanish => "es",
            Self::English => "en",
            Self::Portuguese => "pt",
            Self::Italian => "it",
        }
    }
}

/// Full application configuration persisted as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Interface preference, independent of site and stream locales.
    pub ui_language: crate::i18n::Language,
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
    /// Unset values inherit the original shared stream settings.
    pub remote_play_max_video_bitrate_kbps: Option<u32>,
    /// Independent Remote Play codec, or inherit the cloud profile.
    pub remote_play_codec_profile: Option<CodecProfile>,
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
    /// Microphone for the voice chat, or empty for the one the system uses.
    pub microphone_device: String,
    /// Remove echo and noise from the voice.
    pub microphone_cleanup: bool,
    /// Make up for the poor sound of Bluetooth headphones while their
    /// microphone is in use.
    pub enhance_call_audio: bool,
    /// Keys that turn the microphone on and off, such as `Ctrl+Shift+m`.
    pub microphone_shortcut: String,
    /// Write what a game asks for with the keyboard of the computer instead of
    /// the one Xbox shows.
    pub type_on_computer: bool,
    /// What dictates into the text box.
    pub dictation_engine: DictationEngine,
    /// Language of the dictation of The Box.
    pub dictation_language: DictationLanguage,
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
    /// Start the window in borderless fullscreen.
    pub start_fullscreen: bool,
    /// Apply low latency network flags.
    pub low_latency_flags: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            ui_language: Default::default(),
            portal_mode: PortalMode::PlayXbox,
            site_locale: "es-ES".to_string(),
            bypass_country: BypassCountry::Us,
            custom_bypass_ip: String::new(),
            preferred_region: "default".to_string(),
            stream_resolution: StreamResolution::P1080Hq,
            remote_play_resolution: StreamResolution::P1080,
            stream_locale: "default".to_string(),
            max_video_bitrate_kbps: 0,
            remote_play_max_video_bitrate_kbps: None,
            remote_play_codec_profile: None,
            codec_profile: CodecProfile::High,
            prefer_ipv6: false,
            remote_play_prefer_ipv6: false,
            native_mkb_mode: NativeMkbMode::Default,
            enable_vibration: true,
            microphone_device: String::new(),
            microphone_cleanup: true,
            enhance_call_audio: true,
            microphone_shortcut: "Ctrl+Shift+m".to_string(),
            type_on_computer: false,
            dictation_engine: DictationEngine::Auto,
            dictation_language: DictationLanguage::Auto,
            block_telemetry: true,
            show_stats_hud: false,
            prevent_sleep: true,
            process_priority: ProcessPriority::AboveNormal,
            auto_update_bx: true,
            start_fullscreen: false,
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
                // Files written by some editors include a UTF-8 BOM,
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
        crate::atomic_file::write_atomic(path, json.as_bytes())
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
        assert_eq!(config.microphone_device, "");
        assert!(config.microphone_cleanup);
        assert!(config.enhance_call_audio);
        assert_eq!(config.microphone_shortcut, "Ctrl+Shift+m");
        assert!(!config.type_on_computer);
        assert_eq!(config.dictation_engine, DictationEngine::Auto);
        assert_eq!(config.dictation_language, DictationLanguage::Auto);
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
}
