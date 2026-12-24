//! Bridge types exchanged between the Rust host and the injected webview
//! scripts.

use crate::i18n::tr;
use serde::{Deserialize, Serialize};

use crate::config::AppConfig;
use crate::regions::RegionPingResult;

/// A streaming region discovered from the portal.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscoveredRegion {
    /// Display name reported by the portal.
    pub name: String,
    /// Base streaming URI.
    pub base_uri: String,
    /// Whether the portal marked this region as the default.
    pub is_default: bool,
}

/// Point-in-time memory usage of the app and its webview.
#[derive(Debug, Clone, Serialize, Default)]
pub struct MemorySnapshot {
    /// Total system memory in megabytes.
    pub total_mb: f64,
    /// Memory used by the Rust host process in megabytes.
    pub app_mb: f64,
    /// Memory used by the webview processes in megabytes.
    pub webview_mb: f64,
    /// Number of processes measured.
    pub process_count: u32,
}

/// Status of the cached Better xCloud userscript.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BxScriptStatus {
    /// Whether a cached script is present.
    pub installed: bool,
    /// Cached script version, when known.
    pub version: Option<String>,
    /// Path to the cached script.
    pub path: Option<String>,
    /// Whether an update is currently in progress.
    pub updating: bool,
    /// Last update error, if any.
    pub last_error: Option<String>,
}

/// Messages sent from the webview to the Rust host.
#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    /// The injected scripts finished loading.
    Ready,
    /// Request a full state sync.
    GetState,
    /// Persist a new configuration.
    UpdateConfig {
        /// Configuration to persist.
        config: AppConfig,
        /// Whether the webview should be reloaded afterwards.
        #[serde(default)]
        reload: bool,
    },
    /// Measure latency against every Azure region.
    PingRegions,
    /// Download or update the Better xCloud userscript.
    UpdateBetterXcloud,
    /// Toggle the main window fullscreen state.
    ToggleFullscreen,
    /// Trim working sets to reduce memory usage.
    TrimMemory,
    /// Request a fresh memory snapshot.
    GetMemoryStats,
    /// Reload the main webview.
    Reload,
    /// Navigate the main webview to a URL.
    Navigate {
        /// Destination URL.
        url: String,
    },
    /// Persist a screenshot provided as base64.
    SaveScreenshot {
        /// Optional filename hint.
        name: Option<String>,
        /// Base64 encoded image bytes.
        data_base64: String,
    },
    /// The portal reported its available streaming regions.
    DiscoveredRegions {
        /// Discovered regions.
        regions: Vec<DiscoveredRegion>,
    },
    /// The stream started or stopped.
    StreamStateChanged {
        /// Whether a stream is active.
        active: bool,
        /// Stream title, when known.
        title: Option<String>,
        /// Stream mode, when known.
        mode: Option<String>,
    },
    /// A notification emitted by the Better xCloud userscript.
    BxNotification {
        /// Severity level.
        level: String,
        /// Notification text.
        message: String,
    },
    /// Reports whether the shared gamepad buffer handshake succeeded.
    GamepadShmReady {
        /// Whether the page received the shared buffer.
        ready: bool,
    },
    /// Trigger or stop native XInput dual-rumble vibration on a controller slot.
    GamepadRumble {
        /// Controller slot index (`0..4`).
        index: u32,
        /// Low-frequency (left/strong) motor strength (`0.0..=1.0`).
        #[serde(default)]
        strong: f32,
        /// High-frequency (right/weak) motor strength (`0.0..=1.0`).
        #[serde(default)]
        weak: f32,
        /// Rumble duration in milliseconds.
        #[serde(default)]
        duration_ms: u32,
        /// Optional start delay in milliseconds.
        #[serde(default)]
        start_delay_ms: u32,
    },
    /// Close the application.
    CloseApp,
}

/// Messages sent from the Rust host to the webview.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostEvent {
    /// Full state synchronization.
    StateSync {
        /// Current configuration.
        config: AppConfig,
        /// Resolved bypass IP, if any.
        bypass_ip: Option<String>,
        /// Static catalog payload.
        catalog: serde_json::Value,
        /// Regions discovered by the portal.
        discovered_regions: Vec<DiscoveredRegion>,
        /// Current memory snapshot.
        memory: MemorySnapshot,
        /// Better xCloud userscript status.
        bx_status: BxScriptStatus,
        /// Whether the window is fullscreen.
        is_fullscreen: bool,
    },
    /// Latency probe results.
    PingResults {
        /// Per-region results.
        results: Vec<RegionPingResult>,
    },
    /// Updated memory snapshot.
    MemoryStats {
        /// Current memory snapshot.
        memory: MemorySnapshot,
    },
    /// Updated Better xCloud userscript status.
    BxStatus {
        /// Current status.
        status: BxScriptStatus,
    },
    /// Ask the UI to toggle the settings panel.
    TogglePanel,
    /// Ask the UI to toggle the statistics HUD.
    #[allow(dead_code)]
    ToggleStatsHud,
    /// Ask the UI to open remote play in a new tab.
    #[allow(dead_code)]
    OpenRemotePlayTab,
    /// Show a toast notification.
    Toast {
        /// Severity level.
        level: String,
        /// Notification text.
        message: String,
    },
}

/// Serializes a [`HostEvent`] into a JavaScript statement that dispatches it to
/// `window.__THE_BOX_ON_HOST__`.
pub fn host_event_to_js(event: &HostEvent) -> String {
    let json = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_string());
    let escaped = json
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    format!("window.__THE_BOX_ON_HOST__ && window.__THE_BOX_ON_HOST__({escaped});")
}

/// Builds the bootstrap script that exposes the configuration (including the
/// resolved bypass IP) to the injected scripts.
pub fn config_bootstrap_script(config: &AppConfig) -> String {
    let mut value = serde_json::to_value(config).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(object) = value.as_object_mut() {
        let bypass_ip =
            serde_json::to_value(config.resolved_bypass_ip()).unwrap_or(serde_json::Value::Null);
        object.insert("bypass_ip".to_string(), bypass_ip);
    }
    let json = serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_string());
    let escaped = json
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    format!("window.__THE_BOX_CONFIG__ = {escaped};")
}

/// Decodes a standard base64 payload, accepting an optional `data:` URL prefix
/// and ignoring whitespace.
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let mut payload: String = input.chars().filter(|ch| !ch.is_whitespace()).collect();

    if let Some(index) = payload.find(";base64,") {
        if payload[..index].starts_with("data:") {
            payload = payload[index + ";base64,".len()..].to_string();
        }
    }

    let mut output = Vec::with_capacity(payload.len() * 3 / 4);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;

    for byte in payload.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            other => {
                return Err(format!(
                    "{}: '{}'",
                    tr(
                        "carácter base64 inválido",
                        "Invalid base64 character",
                        "Caractere base64 inválido"
                    ),
                    other as char
                ));
            }
        };

        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }

    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_ipc_request_variant_deserializes() {
        let samples = [
            r#"{"cmd":"ready"}"#,
            r#"{"cmd":"get_state"}"#,
            r#"{"cmd":"update_config","config":{},"reload":true}"#,
            r#"{"cmd":"update_config","config":{}}"#,
            r#"{"cmd":"ping_regions"}"#,
            r#"{"cmd":"update_better_xcloud"}"#,
            r#"{"cmd":"toggle_fullscreen"}"#,
            r#"{"cmd":"trim_memory"}"#,
            r#"{"cmd":"get_memory_stats"}"#,
            r#"{"cmd":"reload"}"#,
            r#"{"cmd":"navigate","url":"https://play.xbox.com/es-ES/play"}"#,
            r#"{"cmd":"save_screenshot","name":"shot","data_base64":"aGVsbG8="}"#,
            r#"{"cmd":"save_screenshot","data_base64":"aGVsbG8="}"#,
            r#"{"cmd":"discovered_regions","regions":[{"name":"East US","base_uri":"https://eus.example","is_default":true}]}"#,
            r#"{"cmd":"stream_state_changed","active":true,"title":"Halo","mode":"cloud"}"#,
            r#"{"cmd":"bx_notification","level":"info","message":"hola"}"#,
            r#"{"cmd":"gamepad_shm_ready","ready":true}"#,
            r#"{"cmd":"gamepad_rumble","index":0,"strong":0.8,"weak":0.4,"duration_ms":200,"start_delay_ms":0}"#,
            r#"{"cmd":"close_app"}"#,
        ];

        for sample in samples {
            assert!(
                serde_json::from_str::<IpcRequest>(sample).is_ok(),
                "failed to deserialize {sample}"
            );
        }
    }

    #[test]
    fn update_config_defaults_reload_to_false() {
        match serde_json::from_str::<IpcRequest>(r#"{"cmd":"update_config","config":{}}"#).unwrap()
        {
            IpcRequest::UpdateConfig { reload, .. } => assert!(!reload),
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn host_events_serialize_with_type_tag() {
        let event = HostEvent::Toast {
            level: "info".to_string(),
            message: "hello".to_string(),
        };
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["type"], "toast");
        assert_eq!(value["level"], "info");
        assert_eq!(value["message"], "hello");

        let value = serde_json::to_value(HostEvent::TogglePanel).unwrap();
        assert_eq!(value["type"], "toggle_panel");

        let value = serde_json::to_value(HostEvent::PingResults {
            results: Vec::new(),
        })
        .unwrap();
        assert_eq!(value["type"], "ping_results");
    }

    #[test]
    fn state_sync_serializes_all_fields() {
        let event = HostEvent::StateSync {
            config: AppConfig::default(),
            bypass_ip: Some("143.244.47.65".to_string()),
            catalog: crate::regions::catalog_json(),
            discovered_regions: vec![DiscoveredRegion {
                name: "East US".to_string(),
                base_uri: "https://eus.example".to_string(),
                is_default: true,
            }],
            memory: MemorySnapshot::default(),
            bx_status: BxScriptStatus::default(),
            is_fullscreen: false,
        };

        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["type"], "state_sync");
        assert_eq!(value["bypass_ip"], "143.244.47.65");
        assert_eq!(value["config"]["portal_mode"], "play_xbox");
        assert_eq!(value["discovered_regions"][0]["name"], "East US");
    }

    #[test]
    fn host_event_to_js_wraps_and_escapes() {
        let event = HostEvent::Toast {
            level: "warn".to_string(),
            message: "line\u{2028}separator\u{2029}here".to_string(),
        };
        let js = host_event_to_js(&event);
        assert!(js.starts_with("window.__THE_BOX_ON_HOST__ && window.__THE_BOX_ON_HOST__("));
        assert!(js.ends_with(");"));
        assert!(!js.contains('\u{2028}'));
        assert!(!js.contains('\u{2029}'));
        assert!(js.contains("\\u2028"));
        assert!(js.contains("\\u2029"));
    }

    #[test]
    fn config_bootstrap_script_includes_bypass_ip() {
        let mut config = AppConfig::default();
        config.bypass_country = crate::config::BypassCountry::Jp;

        let script = config_bootstrap_script(&config);
        let prefix = "window.__THE_BOX_CONFIG__ = ";
        assert!(script.starts_with(prefix));
        assert!(script.ends_with(';'));

        let json = &script[prefix.len()..script.len() - 1];
        let value: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(value["bypass_ip"], "138.199.21.239");
        assert_eq!(value["portal_mode"], "play_xbox");

        config.bypass_country = crate::config::BypassCountry::Off;
        let script = config_bootstrap_script(&config);
        let json = &script[prefix.len()..script.len() - 1];
        let value: serde_json::Value = serde_json::from_str(json).unwrap();
        assert!(value["bypass_ip"].is_null());
    }

    #[test]
    fn decode_base64_handles_common_inputs() {
        assert_eq!(decode_base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(decode_base64("SGVsbG8gV29ybGQh").unwrap(), b"Hello World!");
        assert_eq!(
            decode_base64("data:image/png;base64,aGVsbG8=").unwrap(),
            b"hello"
        );
        assert_eq!(
            decode_base64("SGVs\nbG8g  V29y\tbGQh").unwrap(),
            b"Hello World!"
        );
        // Missing padding is tolerated.
        assert_eq!(decode_base64("aGVsbG8").unwrap(), b"hello");
        assert_eq!(decode_base64("").unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn decode_base64_rejects_invalid_characters() {
        assert!(decode_base64("aGVs*bG8=").is_err());
        assert!(decode_base64("!!!!").is_err());
    }
}
