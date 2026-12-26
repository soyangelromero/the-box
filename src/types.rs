//! Shared data types for `the-box`.
//!
//! Submodules import these types directly so auth, API, protocol, gamepad,
//! media, and UI layers share a single stable contract.

#![allow(dead_code)]

use std::fmt;
use std::time::Duration;

use gstreamer::glib;
use serde::{Deserialize, Serialize};

/// Whether a stream targets Xbox Cloud Gaming (xCloud) or a local console (xHome).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamKind {
    Cloud,
    Home,
}

/// Typed stage of the streaming connection lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectStage {
    #[default]
    Session,
    Console,
    Sdp,
    Ice,
    Channels,
    Video,
}

/// Classification of the primary artwork URL selected for a catalog title.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtworkKind {
    Poster,
    Tile,
    #[default]
    Unknown,
}

/// Controlled WebRTC SDP offer bundle policy for interoperability negotiation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OfferMode {
    #[default]
    Compatible,
    SingleTransport,
}

/// Structured, sanitized failure emitted when a stream fails to connect or stops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamFailure {
    pub stage: ConnectStage,
    pub code: &'static str,
    pub detail: String,
    pub retryable: bool,
}

/// A user's physical Xbox console available for Remote Play.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleInfo {
    pub device_name: String,
    pub server_id: String,
    pub power_state: String,
    pub console_type: String,
    pub play_path: String,
    pub out_of_home_warning: bool,
    pub wireless_warning: bool,
    pub is_dev_kit: bool,
}

/// A playable Xbox Cloud Gaming catalog entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudTitle {
    pub title_id: String,
    pub product_id: String,
    pub name: String,
    pub box_art_url: Option<String>,
    #[serde(default)]
    pub artwork_kind: ArtworkKind,
    #[serde(default)]
    pub alternate_art_url: Option<String>,
    pub has_entitlement: bool,
    #[serde(default)]
    pub game_pass: Option<bool>,
}

/// Streaming edge region returned by GSSV `/v2/login/user`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamingRegion {
    pub name: String,
    pub base_uri: String,
    pub is_default: bool,
}

/// Active authenticated session across xCloud and xHome offerings.
#[derive(Clone, Default)]
pub struct AuthSession {
    pub gamertag: Option<String>,
    pub resolved_region: Option<String>,
    pub xcloud_token: Option<String>,
    pub xcloud_host: Option<String>,
    pub xcloud_expires_at: Option<u64>,
    pub xcloud_regions: Vec<StreamingRegion>,
    pub xhome_token: Option<String>,
    pub xhome_host: String,
    pub xhome_expires_at: Option<u64>,
    pub msal_lpt: Option<String>,
    pub msal_lpt_error: Option<String>,
    /// The xCloud login failed on the network, not because of the account.
    pub xcloud_network_error: bool,
    /// The xHome login failed on the network, not because of the account.
    pub xhome_network_error: bool,
}

impl fmt::Debug for AuthSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthSession")
            .field("gamertag", &self.gamertag)
            .field("resolved_region", &self.resolved_region)
            .field(
                "xcloud_token",
                &self.xcloud_token.as_ref().map(|_| "<redacted>"),
            )
            .field("xcloud_host", &self.xcloud_host)
            .field("xcloud_expires_at", &self.xcloud_expires_at)
            .field("xcloud_regions", &self.xcloud_regions.len())
            .field(
                "xhome_token",
                &self.xhome_token.as_ref().map(|_| "<redacted>"),
            )
            .field("xhome_host", &self.xhome_host)
            .field("xhome_expires_at", &self.xhome_expires_at)
            .field("msal_lpt", &self.msal_lpt.as_ref().map(|_| "<redacted>"))
            .field("msal_lpt_error", &self.msal_lpt_error)
            .field("xcloud_network_error", &self.xcloud_network_error)
            .field("xhome_network_error", &self.xhome_network_error)
            .finish()
    }
}

/// Microsoft OAuth2 device code login prompt shown to the user.
#[derive(Clone, Serialize, Deserialize)]
pub struct DeviceCodePrompt {
    pub user_code: String,
    pub device_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
    pub message: String,
}

impl fmt::Debug for DeviceCodePrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceCodePrompt")
            .field("user_code", &"<redacted>")
            .field("device_code", &"<redacted>")
            .field("verification_uri", &self.verification_uri)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .field("message", &"<redacted>")
            .finish()
    }
}

/// Normalized snapshot of a single Xbox controller.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GamepadState {
    pub index: u8,
    pub nexus: bool,
    pub menu: bool,
    pub view: bool,
    pub a: bool,
    pub b: bool,
    pub x: bool,
    pub y: bool,
    pub dpad_up: bool,
    pub dpad_down: bool,
    pub dpad_left: bool,
    pub dpad_right: bool,
    pub lb: bool,
    pub rb: bool,
    pub ls: bool,
    pub rs: bool,
    /// Left thumbstick X in `-1.0..=1.0` (right is positive).
    pub lx: f32,
    /// Left thumbstick Y in `-1.0..=1.0` (up is positive; sent up-positive on Xbox wire).
    pub ly: f32,
    /// Right thumbstick X in `-1.0..=1.0` (right is positive).
    pub rx: f32,
    /// Right thumbstick Y in `-1.0..=1.0` (up is positive; sent up-positive on Xbox wire).
    pub ry: f32,
    /// Left trigger in `0.0..=1.0`.
    pub lt: f32,
    /// Right trigger in `0.0..=1.0`.
    pub rt: f32,
}

/// Four-motor rumble vibration command received from the Xbox host.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct VibrationFrame {
    pub gamepad_index: u8,
    pub left_motor_percent: f32,
    pub right_motor_percent: f32,
    pub left_trigger_motor_percent: f32,
    pub right_trigger_motor_percent: f32,
    pub duration_ms: u16,
    pub delay_ms: u16,
    pub repeat: u8,
}

/// A decoded video frame that still belongs to the decoder's buffer pool.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: FramePixels,
    /// When its last packet arrived, as told by `glib::monotonic_time`.
    pub arrived: Option<i64>,
    /// When it was made, by the clock of the stream: free of network hiccups.
    pub made: Option<std::time::Duration>,
    /// Position among the decoded pictures of this stream.
    pub number: u64,
    /// Has its own turn on the screen, so the next one must not replace it.
    pub in_turn: bool,
}

#[derive(Debug, Clone)]
pub enum FramePixels {
    /// Opaque BGRX rows in system memory.
    Bgrx { stride: usize, bytes: glib::Bytes },
    /// GPU memory shared with the display without touching the CPU.
    Dmabuf(DmabufFrame),
}

#[derive(Debug, Clone)]
pub struct DmabufFrame {
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: Vec<DmabufPlane>,
    pub bt601: bool,
    pub full_range: bool,
    /// Owns the descriptors in `planes`; must outlive any texture using them.
    pub owner: Owner,
}

/// Whatever keeps the memory of a picture alive.
#[derive(Clone)]
pub struct Owner(#[allow(dead_code)] std::sync::Arc<dyn std::any::Any + Send + Sync>);

impl Owner {
    pub fn new(memory: std::sync::Arc<dyn std::any::Any + Send + Sync>) -> Self {
        Self(memory)
    }
}

impl std::fmt::Debug for Owner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Owner")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmabufPlane {
    pub fd: std::os::fd::RawFd,
    pub offset: u32,
    pub stride: u32,
}

/// Live stream telemetry displayed in the HUD.
#[derive(Debug, Clone, Default)]
pub struct StreamStats {
    pub fps: f32,
    pub width: u32,
    pub height: u32,
    pub decoder: String,
    pub bitrate_kbps: Option<f64>,
    pub rtt_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub packet_loss_pct: Option<f64>,
    pub transport_family: Option<String>,
    /// From the last packet of a picture to that picture decoded.
    pub decode_ms: Option<f64>,
    /// Pictures received, and how many of them never came out of the decoder.
    pub frames: (u64, u64),
    pub downloaded: u64,
    pub uploaded: u64,
    pub playing: Duration,
}

/// What the microphone is doing during a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceState {
    #[default]
    Off,
    Opening,
    On {
        speaking: bool,
    },
    Failed(VoiceFailure),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceFailure {
    NoMicrophone,
    Unplugged,
    /// Xbox did not take the voice.
    Refused,
}

/// A text the game asks the player for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextRequest {
    pub id: String,
    pub title: String,
    pub description: String,
    /// What is already written.
    pub text: String,
    /// In UTF-16 units; zero is no limit.
    pub max_length: usize,
}

/// Events emitted from the GStreamer/WebRTC session thread to the UI.
#[derive(Debug, Clone)]
pub enum StreamEvent {
    Connecting(String),
    Progress(ConnectStage),
    Connected,
    Frame(VideoFrame),
    Stats(StreamStats),
    Vibration(VibrationFrame),
    /// View and Menu were held: the player wants the app, not the game.
    AppMenu,
    Voice(VoiceState),
    AskText(TextRequest),
    /// The game no longer waits for the text of this request.
    ForgetText(String),
    Failed(StreamFailure),
    Error(String),
    Disconnected,
}

/// GStreamer runtime plugin diagnostic result used by `--check` and stream startup.
#[derive(Debug, Clone, Default)]
pub struct PluginDiagnostics {
    pub gstreamer_version: String,
    pub webrtcbin: bool,
    pub ice_ok: bool,
    pub dtls_ok: bool,
    pub sctp_ok: bool,
    pub video_decoder: Option<String>,
    pub available_decoders: Vec<&'static str>,
    pub vapostproc: bool,
    pub rtph264depay: bool,
    pub h264parse: bool,
    pub rtpopusdepay: bool,
    pub opusdec: bool,
    pub audio_sink: Option<String>,
    pub appsink: bool,
    pub missing_packages: Vec<&'static str>,
}

/// Memory in use, by the app alone and with the processes it started.
#[derive(Debug, Clone, Default)]
pub struct MemorySnapshot {
    pub total_mb: f64,
    pub app_mb: f64,
}
