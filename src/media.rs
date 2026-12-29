//! GStreamer WebRTC media pipeline with VA-API hardware decode and PipeWire audio.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::glib;
use gstreamer::prelude::*;
use gstreamer_allocators::DmaBufMemory;
use gstreamer_app::{AppSink, AppSinkCallbacks, AppSrc};
use gstreamer_sdp::SDPMessage;
use gstreamer_video::video_frame::Readable;
use gstreamer_video::{
    VideoFrame as GstVideoFrame, VideoFrameExt, VideoInfo, VideoInfoDmaDrm, VideoMeta,
};
use gstreamer_webrtc::{
    WebRTCBundlePolicy, WebRTCDataChannel, WebRTCDataChannelState, WebRTCICEConnectionState,
    WebRTCICEGatheringState, WebRTCPeerConnectionState, WebRTCRTPTransceiver,
    WebRTCRTPTransceiverDirection, WebRTCSDPType, WebRTCSessionDescription, WebRTCSignalingState,
    WebRTCStatsType,
};

use crate::call_sound::{self, CallModeWatch};
use crate::config::{AppConfig, CodecProfile, StreamResolution};
use crate::gamepad::{AppMenuCombo, GamepadManager};
use crate::h264;
use crate::i18n::tr;
use crate::metrics::StreamMetrics;
use crate::packages::{self, install_command};
use crate::protocol::{self, ServerInputEvent};
use crate::stop::StopFlag;
use crate::types::{
    ConnectStage, DmabufFrame, DmabufPlane, FramePixels, GamepadState, OfferMode, Owner,
    PluginDiagnostics, StreamEvent, StreamFailure, StreamKind, StreamStats, VideoFrame,
    VoiceFailure, VoiceState,
};
use crate::voice::{Microphone, MicrophoneNews, VoiceOptions};
use crate::xbox_api::{
    is_safe_error_code, session_error_code, Exchange, IceCandidatePayload, XboxApiClient,
};

const STUN_SERVER_URI: &str = "stun://worldaz.relay.teams.microsoft.com:3478";
const VIDEO_DECODER_FACTORIES: [&str; 4] =
    ["vah264dec", "vaapih264dec", "avdec_h264", "openh264dec"];
/// Often enough to compare with what the player was doing.
const VOICE_RECEIPT_INTERVAL: Duration = Duration::from_secs(5);
/// Seconds that the share of lost packets looks back.
const LOSS_WINDOW: usize = 10;
const AUDIO_SINK_FACTORIES: [&str; 3] = ["pipewiresink", "pulsesink", "autoaudiosink"];
const LOG_READ_CAP: u64 = 64 * 1024;
const SDP_PENDING_TIMEOUT: Duration = Duration::from_secs(18);
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(15);
const ICE_POLL_WINDOW: Duration = Duration::from_secs(20);
const ICE_DEADLINE: Duration = Duration::from_secs(25);
const CHANNELS_TIMEOUT: Duration = Duration::from_secs(20);
const PROMISE_WAIT_SLICE: Duration = Duration::from_millis(25);
const MAX_KEYFRAME_REQUESTS: u32 = 4;
const KEYFRAME_REQUEST_INTERVAL: Duration = Duration::from_secs(3);
const GAMEPAD_MAX_BUFFERED_BYTES: u64 = 65_536;
const QUEUE_MAX_SIZE_TIME_NS: u64 = 60_000_000;
/// Sequence 0 is used by the client metadata packet on the input channel.
const CLIENT_METADATA_SEQUENCE: u32 = 0;
const FIRST_GAMEPAD_SEQUENCE: u32 = CLIENT_METADATA_SEQUENCE + 1;
/// Repeats the last state so the host keeps the controller alive.
const GAMEPAD_HEARTBEAT: Duration = Duration::from_millis(500);
/// Shortest gap between packets that only carry stick or trigger movement.
const GAMEPAD_PACE: Duration = Duration::from_millis(8);
/// How often a held View and Menu is measured, as holding sends no events.
const GAMEPAD_COMBO_CHECK: Duration = Duration::from_millis(100);
const MAX_TRANSIENT_ERRORS: u32 = 3;
/// How long state requests may keep failing before the wait is abandoned.
const QUEUE_ERROR_GRACE: Duration = Duration::from_secs(120);
const PROVISION_ERROR_GRACE: Duration = Duration::from_secs(20);
const STALL_KEYFRAME_SECS: u64 = 3;
const STALL_RECONNECT_SECS: u64 = 6;
const STALL_ICE_FAIL_SECS: u64 = 15;
const STALL_FAIL_SECS: u64 = 30;
const FROZEN_KEYFRAME_SECS: u64 = 5;
/// Wait after a refused keepalive in a game that goes on.
const KEEPALIVE_RETRY_SECS: u64 = 30;
const FROZEN_KEYFRAME_RETRY_SECS: u64 = 10;
const MAX_FROZEN_REQUESTS: u32 = 3;
const CLOUD_QUEUE_LIMIT: Duration = Duration::from_secs(30 * 60);
const PROVISION_LIMIT: Duration = Duration::from_secs(90);
/// How long Xbox may take to answer about the voice; it is only logged after.
const VOICE_ANSWER_LIMIT: Duration = Duration::from_secs(5);
const SOFTWARE_DECODER_FACTORIES: [&str; 2] = ["avdec_h264", "openh264dec"];
/// Keys whose short lowercase values are diagnostics, not secrets.
const SAFE_DIAGNOSTIC_KEYS: [&str; 10] = [
    "code", "stage", "state", "shape", "tier", "decoder", "target", "status", "source", "memory",
];

/// Set when VA-API decoding crashed at runtime, so retries start in software.
static VAAPI_RUNTIME_FAILED: AtomicBool = AtomicBool::new(false);

static LOG_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Directory holding sanitized diagnostic logs for the native stream client.
fn stream_log_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("the-box")
}

/// Canonical path of the most recent sanitized stream diagnostic log.
pub fn stream_log_path() -> PathBuf {
    stream_log_dir().join("last-stream.log")
}

/// Reads the latest sanitized diagnostic log, capped at 64 KB.
pub fn sanitized_stream_log() -> Result<String, String> {
    let path = stream_log_path();
    let mut file =
        File::open(&path).map_err(|_| "Stream diagnostic log is not available".to_string())?;
    let len = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    if len > LOG_READ_CAP {
        let start = len.saturating_sub(LOG_READ_CAP);
        let _ = file.seek(SeekFrom::Start(start));
    }
    let mut buffer = Vec::with_capacity(LOG_READ_CAP as usize);
    file.take(LOG_READ_CAP)
        .read_to_end(&mut buffer)
        .map_err(|_| "Failed to read stream diagnostic log".to_string())?;
    let text = String::from_utf8_lossy(&buffer);
    let cleaned = text
        .lines()
        .map(sanitize_log_line)
        .collect::<Vec<_>>()
        .join("\n");
    Ok(cleaned)
}

/// Constant-time-ish byte comparison helpers for log sanitization.
fn is_hex_byte(byte: u8) -> bool {
    byte.is_ascii_hexdigit()
}

fn is_sensitive_key_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn is_uuid_at(bytes: &[u8], start: usize) -> bool {
    if start + 36 > bytes.len() {
        return false;
    }
    for (offset, byte) in bytes[start..start + 36].iter().enumerate() {
        let expected_hyphen = matches!(offset, 8 | 13 | 18 | 23);
        if expected_hyphen {
            if *byte != b'-' {
                return false;
            }
        } else if !is_hex_byte(*byte) {
            return false;
        }
    }
    if start > 0 && is_hex_byte(bytes[start - 1]) {
        return false;
    }
    if start + 36 < bytes.len() && is_hex_byte(bytes[start + 36]) {
        return false;
    }
    true
}

fn contains_uuid(token: &str) -> bool {
    let bytes = token.as_bytes();
    if bytes.len() < 36 {
        return false;
    }
    for index in 0..=bytes.len() - 36 {
        if is_uuid_at(bytes, index) {
            return true;
        }
    }
    false
}

fn contains_ipv4(token: &str) -> bool {
    let bytes = token.as_bytes();
    let len = bytes.len();
    for start in 0..len {
        if !bytes[start].is_ascii_digit() {
            continue;
        }
        let mut pos = start;
        let mut groups = 0usize;
        let mut valid = true;
        while groups < 4 {
            let group_start = pos;
            while pos < len && bytes[pos].is_ascii_digit() {
                pos += 1;
            }
            let group_len = pos - group_start;
            if group_len == 0 || group_len > 3 {
                valid = false;
                break;
            }
            let value = token[group_start..pos].parse::<u32>().unwrap_or(999);
            if value > 255 {
                valid = false;
                break;
            }
            groups += 1;
            if groups < 4 {
                if pos < len && bytes[pos] == b'.' {
                    pos += 1;
                } else {
                    valid = false;
                    break;
                }
            }
        }
        if valid && groups == 4 {
            return true;
        }
    }
    false
}

fn contains_ipv6(token: &str) -> bool {
    let mut colon_count = 0usize;
    let mut has_hex = false;
    let flush = |colon_count: &mut usize, has_hex: &mut bool| -> bool {
        let matched = *colon_count >= 2 && *has_hex;
        *colon_count = 0;
        *has_hex = false;
        matched
    };
    for ch in token.chars() {
        if ch.is_ascii_hexdigit() || ch == ':' || ch == '.' {
            if ch == ':' {
                colon_count += 1;
            } else if ch.is_ascii_hexdigit() {
                has_hex = true;
            }
        } else if flush(&mut colon_count, &mut has_hex) {
            return true;
        }
    }
    flush(&mut colon_count, &mut has_hex)
}

const SENSITIVE_KEYS: &[&str] = &[
    "proxy-authorization",
    "x-ms-device-info",
    "x-forwarded-for",
    "authorization",
    "session_path",
    "access_token",
    "refresh_token",
    "sessionpath",
    "set-cookie",
    "user_token",
    "usertoken",
    "ice-ufrag",
    "ice-pwd",
    "accesskey",
    "password",
    "session_id",
    "sessionid",
    "secret",
    "cookie",
    "token",
    "ufrag",
    "passwd",
    "bearer",
    "path",
    "lpt",
    "msal",
    "pwd",
];

fn key_matches_at(bytes: &[u8], index: usize, key: &str) -> bool {
    let key_bytes = key.as_bytes();
    if index + key_bytes.len() > bytes.len() {
        return false;
    }
    if !bytes[index..index + key_bytes.len()].eq_ignore_ascii_case(key_bytes) {
        return false;
    }
    if index > 0 && is_sensitive_key_char(bytes[index - 1]) {
        return false;
    }
    if index + key_bytes.len() < bytes.len()
        && is_sensitive_key_char(bytes[index + key_bytes.len()])
    {
        return false;
    }
    true
}

fn redact_sensitive_pairs(text: &str) -> String {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    let mut index = 0usize;
    while index < len {
        if !text.is_char_boundary(index) {
            index += 1;
            continue;
        }
        let mut matched_key: Option<usize> = None;
        for key in SENSITIVE_KEYS {
            if key_matches_at(bytes, index, key) {
                matched_key = Some(key.len());
                break;
            }
        }
        let Some(key_len) = matched_key else {
            index += 1;
            continue;
        };
        let key_end = index + key_len;
        let mut cursor = key_end;
        while cursor < len && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor < len && (bytes[cursor] == b'"' || bytes[cursor] == b'\'') {
            cursor += 1;
            while cursor < len && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
        }
        if cursor >= len || (bytes[cursor] != b'=' && bytes[cursor] != b':') {
            index = key_end;
            continue;
        }
        cursor += 1;
        while cursor < len && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        let mut quote: Option<u8> = None;
        if cursor < len && (bytes[cursor] == b'"' || bytes[cursor] == b'\'') {
            quote = Some(bytes[cursor]);
            cursor += 1;
        }
        let replace_start = cursor;
        let mut value_cursor = cursor;
        if quote.is_none()
            && value_cursor + 6 <= len
            && bytes[value_cursor..value_cursor + 6].eq_ignore_ascii_case(b"bearer")
            && (value_cursor + 6 == len || bytes[value_cursor + 6].is_ascii_whitespace())
        {
            value_cursor += 6;
            while value_cursor < len && bytes[value_cursor].is_ascii_whitespace() {
                value_cursor += 1;
            }
        }
        while value_cursor < len {
            let byte = bytes[value_cursor];
            if let Some(quote_byte) = quote {
                if byte == quote_byte || byte == b'\n' || byte == b'\r' {
                    break;
                }
            } else if byte.is_ascii_whitespace() || matches!(byte, b',' | b';' | b'}' | b']' | b')')
            {
                break;
            }
            value_cursor += 1;
        }
        out.push_str(&text[last..replace_start]);
        out.push_str("<redacted>");
        last = value_cursor;
        index = value_cursor;
    }
    out.push_str(&text[last..]);
    out
}

fn token_looks_sensitive(token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    if (token.starts_with('/') && token.len() > 1)
        || token.starts_with("~/")
        || token.contains("://")
    {
        return true;
    }
    if contains_uuid(token) || contains_ipv4(token) || contains_ipv6(token) {
        return true;
    }
    if token.len() >= 24
        && token.chars().all(|ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~' | '+' | '/' | '=')
        })
    {
        return true;
    }
    false
}

/// True for allowlisted `key=value` diagnostics such as `code=ice_timeout`.
fn is_safe_diagnostic_pair(token: &str) -> bool {
    let trimmed = token.trim_start_matches('(');
    let trimmed = trimmed.trim_end_matches([',', ';', ':', ')']);
    let Some((key, value)) = trimmed.split_once('=') else {
        return false;
    };
    SAFE_DIAGNOSTIC_KEYS.contains(&key)
        && (1..=48).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte))
        && !contains_uuid(value)
        && !contains_ipv4(value)
        && !contains_ipv6(value)
}

fn redact_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.char_indices().peekable();
    let mut redact_next = false;
    while let Some((start, ch)) = chars.next() {
        if ch.is_whitespace() {
            out.push(ch);
            continue;
        }
        let mut end = start + ch.len_utf8();
        while let Some(&(next_index, next_ch)) = chars.peek() {
            if next_ch.is_whitespace() {
                break;
            }
            end = next_index + next_ch.len_utf8();
            chars.next();
        }
        let token = &text[start..end];
        if token.eq_ignore_ascii_case("bearer") {
            out.push_str("<redacted>");
            redact_next = true;
            continue;
        }
        if redact_next || (!is_safe_diagnostic_pair(token) && token_looks_sensitive(token)) {
            out.push_str("<redacted>");
            redact_next = false;
        } else {
            out.push_str(token);
        }
    }
    out
}

/// Sanitizes a log line by removing credentials, network addresses, identifiers
/// and raw session paths while preserving allowlisted diagnostic tokens.
fn sanitize_log_line(line: &str) -> String {
    let mut normalized = String::with_capacity(line.len());
    for ch in line.chars() {
        if ch == '\n' || ch == '\r' || ch == '\t' || ch.is_control() {
            normalized.push(' ');
        } else {
            normalized.push(ch);
        }
    }
    let pairs_redacted = redact_sensitive_pairs(&normalized);
    redact_tokens(&pairs_redacted)
}

fn create_attempt_log(dir: &Path) -> Option<(PathBuf, File)> {
    let _ = std::fs::create_dir_all(dir);
    let pid = std::process::id();
    for _ in 0..16 {
        let seq = LOG_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("attempt-{pid}-{seq}.log"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        match options.open(&path) {
            Ok(file) => {
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
                return Some((path, file));
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

struct StreamLog {
    start: Instant,
    path: PathBuf,
    file: Mutex<Option<File>>,
    stop_flag: Arc<StopFlag>,
}

impl StreamLog {
    fn new(kind: StreamKind, stop_flag: Arc<StopFlag>) -> Self {
        let dir = stream_log_dir();
        let last = dir.join("last-stream.log");
        let prev = dir.join("prev-stream.log");
        let mut file: Option<File> = None;
        if let Some((attempt_path, handle)) = create_attempt_log(&dir) {
            let _ = std::fs::remove_file(&prev);
            if last.exists() {
                let _ = std::fs::rename(&last, &prev);
            }
            match std::fs::hard_link(&attempt_path, &last) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&attempt_path);
                }
                Err(_) => {
                    let _ = std::fs::rename(&attempt_path, &last);
                }
            }
            file = Some(handle);
        }
        let log = Self {
            start: Instant::now(),
            path: last,
            file: Mutex::new(file),
            stop_flag,
        };
        let kind_name = match kind {
            StreamKind::Cloud => "cloud",
            StreamKind::Home => "home",
        };
        log.write(&format!("session started (kind={kind_name})"));
        log
    }

    fn write(&self, message: &str) {
        if self.stop_flag.is_set() {
            return;
        }
        self.append(message, true);
    }

    /// Like [`StreamLog::write`] but still records once the session is stopping.
    /// Reserved for teardown and the session `DELETE` result.
    fn write_final(&self, message: &str) {
        self.append(message, false);
    }

    fn append(&self, message: &str, honor_stop: bool) {
        let sanitized = sanitize_log_line(message);
        let elapsed_ms = self.start.elapsed().as_millis();
        let mut guard = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        if honor_stop && self.stop_flag.is_set() {
            return;
        }
        if let Some(file) = guard.as_mut() {
            let _ = writeln!(file, "[+{elapsed_ms}ms] {sanitized}");
            let _ = file.flush();
        }
    }

    fn display_path(&self) -> String {
        self.path.display().to_string()
    }
}

/// Probes the local GStreamer runtime for the elements required by the native
/// streaming pipeline.
pub fn check_runtime_plugins() -> PluginDiagnostics {
    if gst::init().is_err() {
        return PluginDiagnostics {
            missing_packages: missing_packages(&PluginDiagnostics::default()),
            ..PluginDiagnostics::default()
        };
    }

    let has = |name: &str| gst::ElementFactory::find(name).is_some();
    let gstreamer_version = gst::version_string().to_string();
    let webrtcbin = has("webrtcbin");
    let ice_ok = has("nicesrc") && has("nicesink");
    let dtls_ok = has("dtlsenc") && has("dtlsdec") && has("dtlssrtpenc") && has("dtlssrtpdec");
    let sctp_ok = has("sctpenc") && has("sctpdec");
    let available_decoders: Vec<&'static str> = VIDEO_DECODER_FACTORIES
        .iter()
        .copied()
        .filter(|name| has(name))
        .collect();
    let video_decoder = available_decoders.first().map(|name| (*name).to_string());
    let vapostproc = has("vapostproc");
    let rtph264depay = has("rtph264depay");
    let h264parse = has("h264parse");
    let rtpopusdepay = has("rtpopusdepay");
    let opusdec = has("opusdec");
    let audio_sink = AUDIO_SINK_FACTORIES
        .iter()
        .copied()
        .find(|name| has(name))
        .map(str::to_string);
    let appsink = has("appsink");

    let mut diagnostics = PluginDiagnostics {
        gstreamer_version,
        webrtcbin,
        ice_ok,
        dtls_ok,
        sctp_ok,
        video_decoder,
        available_decoders,
        vapostproc,
        rtph264depay,
        h264parse,
        rtpopusdepay,
        opusdec,
        audio_sink,
        appsink,
        missing_packages: Vec::new(),
    };

    diagnostics.missing_packages = missing_packages(&diagnostics);

    diagnostics
}

/// Packages, by their Arch name, that provide whatever `diagnostics` reports as missing.
fn missing_packages(d: &PluginDiagnostics) -> Vec<&'static str> {
    let checks: [(bool, &[&'static str]); 6] = [
        (!d.ice_ok, &["libnice"]),
        (!d.opusdec || !d.appsink, &["gst-plugins-base"]),
        (!d.rtph264depay || !d.rtpopusdepay, &["gst-plugins-good"]),
        (d.audio_sink.is_none(), &["gst-plugin-pipewire"]),
        (
            !d.webrtcbin || !d.dtls_ok || !d.sctp_ok || !d.h264parse,
            &["gst-plugins-bad"],
        ),
        (d.video_decoder.is_none(), &["gst-plugin-va", "gst-libav"]),
    ];
    checks
        .into_iter()
        .filter(|(missing, _)| *missing)
        .flat_map(|(_, packages)| packages.iter().copied())
        .collect()
}

/// Resolves the target stream dimensions for a configured resolution preset.
fn resolution_dimensions(resolution: StreamResolution) -> (u32, u32) {
    match resolution {
        StreamResolution::P720 => (1280, 720),
        StreamResolution::P1080 | StreamResolution::P1080Hq | StreamResolution::Auto => {
            (1920, 1080)
        }
    }
}

/// Strips the optional `a=` SDP attribute prefix from an ICE candidate.
fn strip_ice_prefix(candidate: &str) -> &str {
    let trimmed = candidate.trim();
    trimmed.strip_prefix("a=").unwrap_or(trimmed)
}

/// Formats the decoder factory name for the telemetry HUD.
fn decoder_label(factory_name: &str) -> String {
    match factory_name {
        "vah264dec" | "vaapih264dec" => format!("{factory_name} (VA-API)"),
        _ => format!("{factory_name} (SW)"),
    }
}

/// First software H.264 decoder installed on this machine.
fn software_decoder() -> Option<&'static str> {
    SOFTWARE_DECODER_FACTORIES
        .into_iter()
        .find(|name| gst::ElementFactory::find(name).is_some())
}

/// Sets a boolean element property only if this element version has it.
fn set_bool_if_present(element: &gst::Element, name: &str, value: bool) {
    let writable = element.find_property(name).is_some_and(|property| {
        property.value_type() == glib::Type::BOOL
            && property.flags().contains(glib::ParamFlags::WRITABLE)
    });
    if writable {
        element.set_property(name, value);
    }
}

/// Builds the multi-structure H.264 video RTP caps advertised to WebRTC.
fn h264_caps(codec_profile: CodecProfile, decoder_factory: &str) -> gst::Caps {
    let profiles = protocol::h264_profiles(codec_profile, decoder_factory);
    let mut builder = gst::Caps::builder_full();
    for (payload, profile_level_id) in profiles {
        let structure = gst::Structure::builder("application/x-rtp")
            .field("media", "video")
            .field("encoding-name", "H264")
            .field("payload", payload)
            .field("clock-rate", 90000i32)
            .field("packetization-mode", "1")
            .field("level-asymmetry-allowed", "1")
            .field("profile-level-id", profile_level_id)
            .build();
        builder = builder.structure(structure);
    }
    builder.build()
}

/// Extracts ordered `a=mid:` values from an SDP description.
fn extract_sdp_mids(sdp: &str) -> Vec<String> {
    sdp.lines()
        .filter_map(|line| line.trim().strip_prefix("a=mid:"))
        .map(|mid| mid.trim().to_string())
        .filter(|mid| !mid.is_empty())
        .collect()
}

fn non_zero(value: u32) -> Option<u32> {
    if value == 0 {
        None
    } else {
        Some(value)
    }
}

fn make_named_element(factory: &str, element_name: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(factory)
        .name(element_name)
        .build()
        .map_err(|_| format!("Failed to create GStreamer element '{factory}'"))
}

fn make_capsfilter(element_name: &str, caps: gst::Caps) -> Result<gst::Element, String> {
    gst::ElementFactory::make("capsfilter")
        .name(element_name)
        .property("caps", caps)
        .build()
        .map_err(|_| "Failed to create capsfilter".to_string())
}

/// Waits for a `GstPromise` with a hard deadline and cancellation support.
fn wait_promise(
    promise: &gst::Promise,
    stop_flag: &StopFlag,
    timeout: Duration,
) -> Result<(), String> {
    let (tx, rx) = mpsc::sync_channel(1);
    let waiter_promise = promise.clone();
    let waiter = thread::Builder::new()
        .name("gst-promise-wait".to_string())
        .spawn(move || {
            let result = waiter_promise.wait();
            let _ = tx.try_send(result);
        })
        .map_err(|_| "Failed to spawn promise waiter".to_string())?;

    let deadline = Instant::now() + timeout;
    let result = loop {
        if stop_flag.is_set() {
            promise.interrupt();
            break Err("cancelled".to_string());
        }
        let now = Instant::now();
        if now >= deadline {
            promise.interrupt();
            break Err("timed out".to_string());
        }
        let slice = deadline
            .saturating_duration_since(now)
            .min(PROMISE_WAIT_SLICE);
        match rx.recv_timeout(slice) {
            Ok(gst::PromiseResult::Replied) => break Ok(()),
            Ok(other) => break Err(format!("promise resolved with {other:?}")),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break Err("promise waiter disconnected".to_string());
            }
        }
    };
    if result.is_err() {
        promise.interrupt();
    }
    let _ = waiter.join();
    result
}

/// Waits for a promise and verifies it was replied without an error payload.
fn finish_promise(
    promise: &gst::Promise,
    stop_flag: &StopFlag,
    timeout: Duration,
    label: &str,
) -> Result<(), String> {
    wait_promise(promise, stop_flag, timeout).map_err(|err| format!("{label} {err}"))?;
    if let Some(reply) = promise.get_reply() {
        if reply.get::<glib::Error>("error").is_ok() {
            return Err(format!("{label} rejected"));
        }
    }
    Ok(())
}

fn create_data_channel(
    webrtc: &gst::Element,
    label: &str,
    protocol_id: &str,
) -> Result<WebRTCDataChannel, String> {
    let options = gst::Structure::builder("application/data-channel")
        .field("ordered", true)
        .field("protocol", protocol_id.to_string())
        .build();
    let label = label.to_string();
    let channel: Option<WebRTCDataChannel> =
        webrtc.emit_by_name("create-data-channel", &[&label, &options]);
    channel.ok_or_else(|| format!("Failed to create WebRTC data channel '{label}'"))
}

fn send_channel_json(
    shared: &Arc<StreamShared>,
    slot: &Mutex<Option<WebRTCDataChannel>>,
    label: &str,
    text: &str,
) -> Result<(), String> {
    let channel = slot.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let Some(channel) = channel else {
        shared
            .log
            .write(&format!("DataChannel '{label}' missing for send"));
        return Err(format!("DataChannel '{label}' missing"));
    };
    let state = channel.ready_state();
    if state != WebRTCDataChannelState::Open {
        shared.log.write(&format!(
            "DataChannel '{label}' not open (state={state:?}), dropping message"
        ));
        return Err(format!("DataChannel '{label}' not open"));
    }
    let bytes = glib::Bytes::from_owned(text.as_bytes().to_vec());
    channel.send_data_full(Some(&bytes)).map_err(|_| {
        shared
            .log
            .write(&format!("DataChannel '{label}' send failed"));
        format!("DataChannel '{label}' send failed")
    })
}

fn send_channel_bytes(
    slot: &Mutex<Option<WebRTCDataChannel>>,
    data: Vec<u8>,
) -> Result<(), String> {
    let channel = slot.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let Some(channel) = channel else {
        return Err("DataChannel missing".to_string());
    };
    if channel.ready_state() != WebRTCDataChannelState::Open {
        return Err("DataChannel not open".to_string());
    }
    let bytes = glib::Bytes::from_owned(data);
    channel
        .send_data_full(Some(&bytes))
        .map_err(|_| "DataChannel send failed".to_string())
}

fn summarize_sdp_mlines(sdp: &str) -> String {
    let lines: Vec<String> = sdp
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("m="))
        .map(|line| line.chars().take(120).collect())
        .collect();
    format!("m-lines={} [{}]", lines.len(), lines.join(" | "))
}

fn count_ice_credential_pairs(sdp: &str) -> usize {
    let mut pairs: HashSet<(String, String)> = HashSet::new();
    let mut session_ufrag: Option<String> = None;
    let mut session_pwd: Option<String> = None;
    let mut media_ufrag: Option<String> = None;
    let mut media_pwd: Option<String> = None;
    let mut in_media = false;
    let mut media_sections = 0usize;

    let flush_media = |pairs: &mut HashSet<(String, String)>,
                       media_ufrag: &mut Option<String>,
                       media_pwd: &mut Option<String>,
                       session_ufrag: &Option<String>,
                       session_pwd: &Option<String>,
                       media_sections: &mut usize| {
        *media_sections += 1;
        let ufrag = media_ufrag.take().or_else(|| session_ufrag.clone());
        let pwd = media_pwd.take().or_else(|| session_pwd.clone());
        if let (Some(ufrag), Some(pwd)) = (ufrag, pwd) {
            if !ufrag.is_empty() && !pwd.is_empty() {
                pairs.insert((ufrag, pwd));
            }
        }
    };

    for raw_line in sdp.lines() {
        let line = raw_line.trim();
        if line.starts_with("m=") {
            if in_media {
                flush_media(
                    &mut pairs,
                    &mut media_ufrag,
                    &mut media_pwd,
                    &session_ufrag,
                    &session_pwd,
                    &mut media_sections,
                );
            }
            in_media = true;
            media_ufrag = None;
            media_pwd = None;
            continue;
        }
        let parse_attr = |prefix: &str| -> Option<String> {
            if line
                .get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
            {
                let value = line[prefix.len()..].trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
            None
        };
        if let Some(value) = parse_attr("a=ice-ufrag:") {
            if in_media {
                media_ufrag = Some(value);
            } else {
                session_ufrag = Some(value);
            }
        } else if let Some(value) = parse_attr("a=ice-pwd:") {
            if in_media {
                media_pwd = Some(value);
            } else {
                session_pwd = Some(value);
            }
        }
    }
    if in_media {
        flush_media(
            &mut pairs,
            &mut media_ufrag,
            &mut media_pwd,
            &session_ufrag,
            &session_pwd,
            &mut media_sections,
        );
    }
    if media_sections == 0 {
        if let (Some(ufrag), Some(pwd)) = (session_ufrag, session_pwd) {
            if !ufrag.is_empty() && !pwd.is_empty() {
                pairs.insert((ufrag, pwd));
            }
        }
    }
    pairs.len()
}

fn summarize_candidates(candidates: &[IceCandidatePayload]) -> String {
    let mut host = 0usize;
    let mut srflx = 0usize;
    let mut relay = 0usize;
    let mut udp = 0usize;
    let mut tcp = 0usize;
    for item in candidates {
        let lower = item.candidate.to_ascii_lowercase();
        if lower.contains("typ host") {
            host += 1;
        } else if lower.contains("typ srflx") {
            srflx += 1;
        } else if lower.contains("typ relay") {
            relay += 1;
        }
        if lower.contains(" udp ") {
            udp += 1;
        } else if lower.contains(" tcp ") {
            tcp += 1;
        }
    }
    format!(
        "count={} (host={host}, srflx={srflx}, relay={relay}, udp={udp}, tcp={tcp})",
        candidates.len()
    )
}

fn error_http_status(message: &str) -> Option<u16> {
    let marker = "HTTP ";
    let start = message.find(marker)? + marker.len();
    let digits: String = message[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    if digits.len() == 3 {
        digits.parse::<u16>().ok()
    } else {
        None
    }
}

fn is_transient_status(status: Option<u16>) -> bool {
    match status {
        None => true,
        Some(code) => code == 408 || code == 429 || code >= 500,
    }
}

fn safe_error_category(message: &str) -> String {
    if message.starts_with("SDP server error") || message.starts_with("ICE server error") {
        return message.to_string();
    }
    if let Some(status) = error_http_status(message) {
        return format!("http_{status}");
    }
    let lower = message.to_ascii_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") {
        return "timeout".to_string();
    }
    if lower.contains("json") || lower.contains("parse") {
        return "invalid_response".to_string();
    }
    if lower.contains("lookup address") || lower.contains("host not found") {
        return "server_not_found".to_string();
    }
    "network".to_string()
}

fn status_suffix(status: Option<u16>) -> String {
    match status {
        Some(code) => format!(" (HTTP {code})"),
        None => String::new(),
    }
}

/// Explanation Xbox attached to a failed request, after `(HTTP nnn): `.
fn server_error_reason(message: &str) -> Option<&str> {
    let (_, reason) = message.split_once("): ")?;
    Some(reason.trim()).filter(|reason| !reason.is_empty())
}

fn sdp_http_code(status: u16) -> &'static str {
    match status {
        200..=299 => "sdp_server_error",
        401 | 403 => "sdp_auth_rejected",
        404 | 410 => "sdp_not_found",
        429 => "sdp_rate_limited",
        500..=599 => "sdp_server_error",
        _ => "sdp_http_error",
    }
}

fn ice_http_code(status: u16) -> &'static str {
    match status {
        401 | 403 => "ice_auth_rejected",
        404 | 410 => "ice_not_found",
        429 => "ice_rate_limited",
        500..=599 => "ice_server_error",
        _ => "ice_http_error",
    }
}

fn normalize_session_state(state: &str) -> &'static str {
    let compact: String = state
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|ch| !matches!(*ch, '_' | '-' | ' '))
        .collect();
    match compact.as_str() {
        "provisioning" => "provisioning",
        "waitingforresources" => "waitingforresources",
        "readytoconnect" => "readytoconnect",
        "provisioned" => "provisioned",
        "failed" => "failed",
        "disconnected" => "disconnected",
        "closed" => "closed",
        "cancelled" | "canceled" => "cancelled",
        "timedout" | "timeout" => "timedout",
        "queued" | "queue" | "queuedforresources" => "queued",
        "starting" | "created" | "pending" => "pending",
        _ => "unknown",
    }
}

fn is_queue_state(state: &str) -> bool {
    matches!(state, "waitingforresources" | "queued")
}

fn provisioning_limit(kind: StreamKind, queued: bool) -> Duration {
    if queued && kind == StreamKind::Cloud {
        CLOUD_QUEUE_LIMIT
    } else {
        PROVISION_LIMIT
    }
}

/// Times the queue and provisioning phases separately.
struct ProvisioningClock {
    phase_started: Instant,
    queued: bool,
}

impl ProvisioningClock {
    fn elapsed(&mut self, queued: bool, now: Instant) -> Duration {
        if queued != self.queued {
            self.queued = queued;
            self.phase_started = now;
        }
        now.saturating_duration_since(self.phase_started)
    }
}

/// The queue moves in minutes, provisioning in seconds.
fn state_poll_interval(queued: bool) -> Duration {
    Duration::from_millis(if queued { 4_000 } else { 500 })
}

fn state_errors_tolerated(failing_for: Duration, queued: bool) -> bool {
    failing_for
        < if queued {
            QUEUE_ERROR_GRACE
        } else {
            PROVISION_ERROR_GRACE
        }
}

/// Grows to 8 s, and starts high when the server asks for fewer requests.
fn state_error_backoff(status: Option<u16>, consecutive: u32) -> Duration {
    let secs = 1u64 << consecutive.saturating_sub(1).min(3);
    Duration::from_secs(if status == Some(429) {
        secs.max(5)
    } else {
        secs
    })
}

/// User-facing progress text for a normalized session state.
fn provisioning_message(state: &str, kind: StreamKind) -> &'static str {
    let cloud = kind == StreamKind::Cloud;
    match state {
        "readytoconnect" if cloud => tr(
            "Entrando con tu cuenta…",
            "Signing you in…",
            "Entrando com sua conta…",
        ),
        "readytoconnect" => tr(
            "Tu consola está comprobando que eres tú…",
            "Your console is checking that it is you…",
            "Seu console está verificando se é você…",
        ),
        "provisioning" if cloud => tr(
            "Encendiendo tu Xbox en la nube…",
            "Turning on your Xbox in the cloud…",
            "Ligando seu Xbox na nuvem…",
        ),
        "provisioning" => tr(
            "Despertando tu consola…",
            "Waking your console…",
            "Acordando seu console…",
        ),
        "waitingforresources" | "queued" if cloud => tr(
            "Hay cola. Te guardamos el sitio…",
            "There is a queue. We are holding your place…",
            "Há fila. Estamos guardando seu lugar…",
        ),
        "waitingforresources" | "queued" => tr(
            "Esperando a tu consola…",
            "Waiting for your console…",
            "Esperando seu console…",
        ),
        "provisioned" => tr(
            "Hablando con Xbox…",
            "Talking to Xbox…",
            "Falando com o Xbox…",
        ),
        "failed" | "disconnected" | "closed" | "cancelled" | "timedout" => tr(
            "La sesión de Xbox terminó",
            "The Xbox session ended",
            "A sessão do Xbox terminou",
        ),
        _ => tr(
            "Esperando a Xbox…",
            "Waiting for Xbox…",
            "Esperando o Xbox…",
        ),
    }
}

/// Whatever Xbox answers, a game whose picture keeps arriving goes on: the
/// connection itself tells when it is over.
fn keepalive_is_terminal(status: Option<u16>, frames_advancing: bool) -> bool {
    match status {
        Some(408 | 429) | None => false,
        Some(code) => code < 500 && !frames_advancing,
    }
}

fn frozen_needs_keyframe(
    secs_without_frame: u64,
    requests: u32,
    secs_since_request: Option<u64>,
) -> bool {
    secs_without_frame >= FROZEN_KEYFRAME_SECS
        && requests < MAX_FROZEN_REQUESTS
        && secs_since_request.is_none_or(|secs| secs >= FROZEN_KEYFRAME_RETRY_SECS)
}

fn connection_closed_failure() -> StreamFailure {
    StreamFailure {
        stage: ConnectStage::Ice,
        code: "connection_closed",
        detail: "WebRTC connection closed unexpectedly".to_string(),
        retryable: true,
    }
}

fn is_video_branch_source(name: &str) -> bool {
    name.starts_with("video-")
}

/// Releases every button and axis of the controllers that disappeared.
fn neutral_frames(previous: &[u8], current: &[u8]) -> Vec<GamepadState> {
    previous
        .iter()
        .filter(|index| !current.contains(index))
        .map(|&index| GamepadState {
            index,
            ..GamepadState::default()
        })
        .collect()
}

fn stage_rank(stage: ConnectStage) -> u8 {
    match stage {
        ConnectStage::Session => 1,
        ConnectStage::Console => 2,
        ConnectStage::Sdp => 3,
        ConnectStage::Ice => 4,
        ConnectStage::Channels => 5,
        ConnectStage::Video => 6,
    }
}

fn format_failure_summary(failure: &StreamFailure, log_path: &str) -> String {
    format!(
        "{} ({:?} / {}): {}. Log: {log_path}",
        tr(
            "Fallo en la transmisión",
            "Stream failed",
            "Falha na transmissão"
        ),
        failure.stage,
        failure.code,
        failure.detail
    )
}

fn ice_connection_state_name(state: WebRTCICEConnectionState) -> &'static str {
    match state {
        WebRTCICEConnectionState::New => "new",
        WebRTCICEConnectionState::Checking => "checking",
        WebRTCICEConnectionState::Connected => "connected",
        WebRTCICEConnectionState::Completed => "completed",
        WebRTCICEConnectionState::Failed => "failed",
        WebRTCICEConnectionState::Disconnected => "disconnected",
        WebRTCICEConnectionState::Closed => "closed",
        _ => "unknown",
    }
}

fn ice_gathering_state_name(state: WebRTCICEGatheringState) -> &'static str {
    match state {
        WebRTCICEGatheringState::New => "new",
        WebRTCICEGatheringState::Gathering => "gathering",
        WebRTCICEGatheringState::Complete => "complete",
        _ => "unknown",
    }
}

fn peer_connection_state_name(state: WebRTCPeerConnectionState) -> &'static str {
    match state {
        WebRTCPeerConnectionState::New => "new",
        WebRTCPeerConnectionState::Connecting => "connecting",
        WebRTCPeerConnectionState::Connected => "connected",
        WebRTCPeerConnectionState::Disconnected => "disconnected",
        WebRTCPeerConnectionState::Failed => "failed",
        WebRTCPeerConnectionState::Closed => "closed",
        _ => "unknown",
    }
}

fn signaling_state_name(state: WebRTCSignalingState) -> &'static str {
    match state {
        WebRTCSignalingState::Stable => "stable",
        WebRTCSignalingState::Closed => "closed",
        WebRTCSignalingState::HaveLocalOffer => "have-local-offer",
        WebRTCSignalingState::HaveRemoteOffer => "have-remote-offer",
        WebRTCSignalingState::HaveLocalPranswer => "have-local-pranswer",
        WebRTCSignalingState::HaveRemotePranswer => "have-remote-pranswer",
        _ => "unknown",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartupAction {
    SendHandshake,
    SendControlAuth,
    SendControlVideoPreference,
    SendControlResolutionUpdate,
    SendInputMetadata,
    AnnounceConnectedGamepads,
    StartGamepadLoop,
}

#[derive(Debug, Clone, Default)]
struct StartupCoordinator {
    is_home: bool,
    message_open: bool,
    handshake_sent: bool,
    handshake_acked: bool,
    control_open: bool,
    auth_sent: bool,
    input_open: bool,
    input_started: bool,
}

impl StartupCoordinator {
    fn new(is_home: bool) -> Self {
        Self {
            is_home,
            ..Self::default()
        }
    }

    fn advance(&mut self, actions: &mut Vec<StartupAction>) {
        if self.message_open && !self.handshake_sent {
            self.handshake_sent = true;
            actions.push(StartupAction::SendHandshake);
        }
        if self.handshake_sent && self.handshake_acked && self.control_open && !self.auth_sent {
            self.auth_sent = true;
            actions.push(StartupAction::SendControlAuth);
            if self.is_home {
                actions.push(StartupAction::SendControlVideoPreference);
                actions.push(StartupAction::SendControlResolutionUpdate);
            }
        }
        if self.auth_sent && self.input_open && !self.input_started {
            self.input_started = true;
            actions.push(StartupAction::SendInputMetadata);
            actions.push(StartupAction::AnnounceConnectedGamepads);
            actions.push(StartupAction::StartGamepadLoop);
        }
    }

    fn on_message_open(&mut self) -> Vec<StartupAction> {
        if self.message_open {
            return Vec::new();
        }
        self.message_open = true;
        let mut actions = Vec::new();
        self.advance(&mut actions);
        actions
    }

    fn on_handshake_ack(&mut self) -> Vec<StartupAction> {
        if self.handshake_acked {
            return Vec::new();
        }
        self.handshake_acked = true;
        let mut actions = Vec::new();
        self.advance(&mut actions);
        actions
    }

    fn on_control_open(&mut self) -> Vec<StartupAction> {
        if self.control_open {
            return Vec::new();
        }
        self.control_open = true;
        let mut actions = Vec::new();
        self.advance(&mut actions);
        actions
    }

    fn on_input_open(&mut self) -> Vec<StartupAction> {
        if self.input_open {
            return Vec::new();
        }
        self.input_open = true;
        let mut actions = Vec::new();
        self.advance(&mut actions);
        actions
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartupEvent {
    MessageOpen,
    HandshakeAck,
    ControlOpen,
    InputOpen,
}

#[derive(Debug, Default, Clone, PartialEq)]
struct ParsedWebRtcStats {
    video_bytes: Option<u64>,
    rtt_ms: Option<f64>,
    jitter_ms: Option<f64>,
    packet_loss_pct: Option<f64>,
    /// Cumulative `(received, lost)` inbound video packets.
    inbound_packets: Option<(u64, i64)>,
    transport_family: Option<String>,
}

fn describe_transport_family(protocol: Option<&str>, address: Option<&str>) -> Option<String> {
    let protocol = protocol
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_ascii_lowercase());
    let family = address
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|value| {
            if value.contains(':') {
                Some("ipv6")
            } else if value.contains('.')
                && value.chars().all(|ch| ch.is_ascii_digit() || ch == '.')
            {
                Some("ipv4")
            } else {
                None
            }
        });
    match (family, protocol) {
        (Some(family), Some(protocol)) => Some(format!("{family}/{protocol}")),
        (Some(family), None) => Some(family.to_string()),
        (None, Some(protocol)) => Some(protocol),
        (None, None) => None,
    }
}

fn parse_webrtc_stats(reply: &gst::StructureRef) -> ParsedWebRtcStats {
    let mut out = ParsedWebRtcStats::default();
    let mut local_candidates: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    let mut candidate_pairs: HashMap<String, String> = HashMap::new();
    let mut selected_pair_id: Option<String> = None;
    let mut fallback_local: Option<(Option<String>, Option<String>)> = None;
    let mut inbound_received: u64 = 0;
    let mut inbound_lost: i64 = 0;
    let mut inbound_present = false;
    let mut rtt_from_video = false;

    for (key, value) in reply.iter() {
        let Ok(nested) = value.get::<gst::Structure>() else {
            continue;
        };
        let Ok(stats_type) = nested.get::<WebRTCStatsType>("type") else {
            continue;
        };
        let id = key.as_str().to_string();
        match stats_type {
            WebRTCStatsType::InboundRtp => {
                let kind = nested.get::<String>("kind").ok();
                if kind.as_deref() == Some("video") {
                    if let Ok(bytes) = nested.get::<u64>("bytes-received") {
                        out.video_bytes = Some(out.video_bytes.unwrap_or(0).saturating_add(bytes));
                    }
                    if let Ok(jitter) = nested.get::<f64>("jitter") {
                        if out.jitter_ms.is_none() {
                            out.jitter_ms = Some(jitter * 1000.0);
                        }
                    }
                    if let Ok(received) = nested.get::<u64>("packets-received") {
                        inbound_present = true;
                        inbound_received = inbound_received.saturating_add(received);
                    }
                    if let Ok(lost) = nested.get::<i64>("packets-lost") {
                        inbound_lost = inbound_lost.saturating_add(lost);
                    }
                }
            }
            WebRTCStatsType::RemoteInboundRtp => {
                let kind = nested.get::<String>("kind").ok();
                if let Ok(rtt) = nested.get::<f64>("round-trip-time") {
                    if kind.as_deref() == Some("video") {
                        if !rtt_from_video {
                            out.rtt_ms = Some(rtt * 1000.0);
                            rtt_from_video = true;
                        }
                    } else if out.rtt_ms.is_none() {
                        out.rtt_ms = Some(rtt * 1000.0);
                    }
                }
                if kind.as_deref() == Some("video") {
                    if let Ok(fraction) = nested.get::<f64>("fraction-lost") {
                        if out.packet_loss_pct.is_none() {
                            out.packet_loss_pct = Some((fraction * 100.0).clamp(0.0, 100.0));
                        }
                    }
                }
            }
            WebRTCStatsType::CandidatePair => {
                if let Ok(local_id) = nested.get::<String>("local-candidate-id") {
                    candidate_pairs.insert(id, local_id);
                }
            }
            WebRTCStatsType::Transport => {
                if let Ok(pair_id) = nested.get::<String>("selected-candidate-pair-id") {
                    if selected_pair_id.is_none() {
                        selected_pair_id = Some(pair_id);
                    }
                }
            }
            WebRTCStatsType::LocalCandidate => {
                let protocol = nested.get::<String>("protocol").ok();
                let address = nested.get::<String>("address").ok();
                if fallback_local.is_none() {
                    fallback_local = Some((protocol.clone(), address.clone()));
                }
                local_candidates.insert(id, (protocol, address));
            }
            _ => {}
        }
    }

    if inbound_present {
        out.inbound_packets = Some((inbound_received, inbound_lost));
    }

    let selected_local_id = selected_pair_id
        .as_ref()
        .and_then(|pair_id| candidate_pairs.get(pair_id));
    let local_info = selected_local_id
        .and_then(|local_id| local_candidates.get(local_id))
        .or(fallback_local.as_ref());
    if let Some((protocol, address)) = local_info {
        out.transport_family = describe_transport_family(protocol.as_deref(), address.as_deref());
    }

    out
}

/// Packet loss over one interval, from two cumulative `(received, lost)` samples.
fn interval_loss_pct(previous: (u64, i64), current: (u64, i64)) -> Option<f64> {
    let received = current.0.saturating_sub(previous.0) as f64;
    let lost = current.1.saturating_sub(previous.1).max(0) as f64;
    let total = received + lost;
    (total > 0.0).then(|| (lost / total * 100.0).clamp(0.0, 100.0))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IceErrorAction {
    Ignore,
    Retry,
    Fail,
}

fn ice_error_action(
    transient: bool,
    consecutive: u32,
    have_remote: bool,
    connected: bool,
) -> IceErrorAction {
    if connected || have_remote {
        IceErrorAction::Ignore
    } else if transient && consecutive < MAX_TRANSIENT_ERRORS {
        IceErrorAction::Retry
    } else {
        IceErrorAction::Fail
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StallAction {
    None,
    RequestKeyframe,
    Reconnecting,
    Fail,
}

/// Escalation for a video stream that stopped making progress after first frame.
fn stall_action(no_progress_secs: u64, ice_ok: bool) -> StallAction {
    if no_progress_secs >= STALL_FAIL_SECS || (no_progress_secs >= STALL_ICE_FAIL_SECS && !ice_ok) {
        StallAction::Fail
    } else if no_progress_secs >= STALL_RECONNECT_SECS {
        StallAction::Reconnecting
    } else if no_progress_secs >= STALL_KEYFRAME_SECS {
        StallAction::RequestKeyframe
    } else {
        StallAction::None
    }
}

/// Whether a mapped BGRA plane really holds `height` rows of `width` pixels.
fn bgra_layout_is_valid(len: usize, width: u32, height: u32, stride: i32) -> bool {
    let Ok(stride) = usize::try_from(stride) else {
        return false;
    };
    if width == 0 || height == 0 || stride < width as usize * 4 {
        return false;
    }
    stride
        .checked_mul(height as usize - 1)
        .and_then(|rows| rows.checked_add(width as usize * 4))
        .is_some_and(|required| len >= required)
}

/// Keeps a decoded frame mapped for as long as the texture reads from it.
struct MappedPlane(GstVideoFrame<Readable>);

impl AsRef<[u8]> for MappedPlane {
    fn as_ref(&self) -> &[u8] {
        self.0.plane_data(0).unwrap_or(&[])
    }
}

/// Wraps a decoded sample without copying its pixels.
fn frame_from_sample(sample: &gst::Sample) -> Option<VideoFrame> {
    let caps = sample.caps()?;
    let buffer = sample.buffer_owned()?;
    if gstreamer_video::is_dma_drm_caps(caps) {
        return dmabuf_frame(caps, buffer);
    }
    let made = buffer.pts().map(Into::into);
    let info = VideoInfo::from_caps(caps).ok()?;
    let frame = GstVideoFrame::<Readable>::from_buffer_readable(buffer, &info).ok()?;
    let stride = frame.plane_stride()[0];
    let len = frame.plane_data(0).ok()?.len();
    if !bgra_layout_is_valid(len, info.width(), info.height(), stride) {
        return None;
    }
    Some(VideoFrame {
        width: info.width(),
        height: info.height(),
        pixels: FramePixels::Bgrx {
            stride: stride as usize,
            bytes: glib::Bytes::from_owned(MappedPlane(frame)),
        },
        arrived: None,
        made,
        number: 0,
        in_turn: false,
    })
}

fn dmabuf_frame(caps: &gst::CapsRef, buffer: gst::Buffer) -> Option<VideoFrame> {
    let made = buffer.pts().map(Into::into);
    let info = VideoInfoDmaDrm::from_caps(caps).ok()?;
    let colorimetry = caps
        .structure(0)
        .and_then(|structure| structure.get::<String>("colorimetry").ok());
    let (width, height, layout) = {
        let meta = buffer.meta::<VideoMeta>()?;
        let layout: Vec<(usize, i32)> = meta
            .offset()
            .iter()
            .copied()
            .zip(meta.stride().iter().copied())
            .take(meta.n_planes() as usize)
            .collect();
        (meta.width(), meta.height(), layout)
    };
    let mut planes = Vec::with_capacity(layout.len());
    for (offset, stride) in layout {
        let (range, skip) = buffer.find_memory(offset..offset + 1)?;
        let memory = buffer.peek_memory(range.start);
        let fd = memory.downcast_memory_ref::<DmaBufMemory>()?.fd();
        planes.push(DmabufPlane {
            fd,
            offset: u32::try_from(memory.offset() + skip).ok()?,
            stride: u32::try_from(stride).ok()?,
        });
    }
    if width == 0 || height == 0 || planes.is_empty() {
        return None;
    }
    Some(VideoFrame {
        width,
        height,
        pixels: FramePixels::Dmabuf(DmabufFrame {
            fourcc: info.fourcc(),
            modifier: info.modifier(),
            planes,
            bt601: colorimetry
                .as_deref()
                .is_some_and(|value| value.contains("bt601") || value.starts_with("2:4")),
            full_range: colorimetry
                .as_deref()
                .is_some_and(|value| value.starts_with("1:")),
            owner: Owner::new(Arc::new(buffer)),
        }),
        arrived: None,
        made,
        number: 0,
        in_turn: false,
    })
}

/// DRM modifiers the display can import as an NV12 texture. Empty until the UI
/// has a display, and again after an import fails.
static NV12_MODIFIERS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// `DRM_FORMAT_NV12`.
pub const NV12_FOURCC: u32 = u32::from_le_bytes(*b"NV12");

/// `DRM_FORMAT_MOD_INVALID`: "let the driver decide". Displays list it, but it
/// names no layout, and GStreamer aborts when asked to format it.
const DRM_MODIFIER_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

pub fn set_nv12_modifiers(mut modifiers: Vec<u64>) {
    modifiers.retain(|modifier| *modifier != DRM_MODIFIER_INVALID);
    *NV12_MODIFIERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = modifiers;
}

/// Falls back to CPU frames for the rest of the process.
pub fn disable_dmabuf() {
    set_nv12_modifiers(Vec::new());
}

/// Caps that keep decoded frames on the GPU, if decoder and display agree.
fn dmabuf_caps(decoder_factory: &str) -> Option<gst::Caps> {
    let modifiers = NV12_MODIFIERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if modifiers.is_empty() {
        return None;
    }
    let formats = modifiers.into_iter().map(|modifier| {
        gstreamer_video::dma_drm_fourcc_to_string(NV12_FOURCC, modifier).to_string()
    });
    let caps = gst::Caps::builder("video/x-raw")
        .features(["memory:DMABuf"])
        .field("format", "DMA_DRM")
        .field("drm-format", gst::List::new(formats))
        .build();
    let factory = gst::ElementFactory::find(decoder_factory)?;
    factory.can_src_any_caps(&caps).then_some(caps)
}

/// The way out for the voice, reserved when connecting and filled in when the
/// microphone is first turned on.
#[derive(Default)]
struct VoiceLine {
    /// Input of the audio transceiver.
    pad: Option<gst::Pad>,
    /// Offer Xbox accepted for this connection.
    offer: String,
    sender: Option<(AppSrc, u32)>,
    announced: bool,
    /// Where the sound of the game passes, already decoded.
    game: Option<gst::Pad>,
}

struct StreamShared {
    api: XboxApiClient,
    kind: StreamKind,
    target_id: String,
    msal_lpt: Option<String>,
    session_path: Mutex<Option<String>>,
    sdp_mids: Mutex<Vec<String>>,
    log: StreamLog,
    stop_flag: Arc<StopFlag>,
    keepalive_secs: AtomicU64,
    ice_gathering_complete: AtomicBool,
    ice_connected: AtomicBool,
    local_candidate_count: AtomicU32,
    remote_candidate_count: AtomicU32,
    last_ice_state: Mutex<String>,
    last_conn_state: Mutex<String>,
    last_signaling_state: Mutex<String>,
    startup: Mutex<StartupCoordinator>,
    handshake_acked: AtomicBool,
    watchdog_started: AtomicBool,
    channels_watchdog_started: AtomicBool,
    input_loop_started: AtomicBool,
    first_frame_emitted: AtomicBool,
    first_sample_logged: AtomicBool,
    video_pad_seen: AtomicBool,
    video_branch_ready: AtomicBool,
    decoder_failed: AtomicBool,
    dmabuf_active: AtomicBool,
    stats_enabled: AtomicBool,
    metrics: Arc<StreamMetrics>,
    active_decoder_factory: Mutex<String>,
    active_decoder_label: Mutex<String>,
    stage_rank_reached: AtomicU8,
    failure_emitted: AtomicBool,
    connected_at: Mutex<Option<Instant>>,
    pipeline: Mutex<Option<gst::Pipeline>>,
    webrtc: Mutex<Option<gst::Element>>,
    control_channel: Mutex<Option<WebRTCDataChannel>>,
    input_channel: Mutex<Option<WebRTCDataChannel>>,
    message_channel: Mutex<Option<WebRTCDataChannel>>,
    chat_channel: Mutex<Option<WebRTCDataChannel>>,
    voice: Mutex<VoiceLine>,
    voice_options: Mutex<VoiceOptions>,
    /// Odd while the microphone is wanted; every change is a new turn.
    voice_turn: AtomicU64,
    /// Held by the turn that has the microphone open.
    voice_busy: Mutex<()>,
    /// Whether the app asks for the texts of the game, instead of Xbox.
    type_on_computer: bool,
    /// Whether the sound goes to headphones in call mode, to improve it.
    call_sound: Arc<AtomicBool>,
    local_candidates: Mutex<Vec<IceCandidatePayload>>,
    remote_candidates_seen: Mutex<HashSet<String>>,
    signal_handlers: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    on_event: Arc<dyn Fn(StreamEvent) + Send + Sync + 'static>,
    disconnected_emitted: AtomicBool,
    gamepad: Arc<GamepadManager>,
    enable_vibration: AtomicBool,
    announced_gamepads: Mutex<Vec<u8>>,
    decoder_factory: String,
    audio_sink: String,
    prefer_ipv6: bool,
    target_width: u32,
    target_height: u32,
    max_bitrate_kbps: u32,
    codec_profile: CodecProfile,
    start_instant: Instant,
    frame_counter: AtomicU64,
    last_width: AtomicU32,
    last_height: AtomicU32,
    server_width: AtomicU32,
    server_height: AtomicU32,
}

impl StreamShared {
    fn emit(&self, event: StreamEvent) {
        (self.on_event)(event);
    }

    fn is_stopped(&self) -> bool {
        self.stop_flag.is_set()
    }

    fn emit_disconnected_once(&self) {
        if !self.disconnected_emitted.swap(true, Ordering::AcqRel) {
            self.emit(StreamEvent::Disconnected);
        }
    }

    fn advance_stage(&self, stage: ConnectStage) {
        let rank = stage_rank(stage);
        let previous = self.stage_rank_reached.fetch_max(rank, Ordering::AcqRel);
        if rank > previous {
            self.log.write(&format!("stage -> {stage:?}"));
            self.emit(StreamEvent::Progress(stage));
        }
    }

    fn fail(&self, failure: StreamFailure) {
        if self.stop_flag.is_set() {
            return;
        }
        if self.failure_emitted.swap(true, Ordering::AcqRel) {
            return;
        }
        self.log.write(&format!(
            "stream failure stage={:?} code={} retryable={}",
            failure.stage, failure.code, failure.retryable
        ));
        self.log
            .write(&format!("failure detail: {}", failure.detail));
        self.emit(StreamEvent::Failed(failure.clone()));
        let summary = format_failure_summary(&failure, &self.log.display_path());
        self.emit(StreamEvent::Error(summary));
        self.stop_flag.stop();
    }

    /// Remembers a runtime VA-API crash so the next session decodes in software.
    fn note_decoder_failure(&self) {
        // The GPU path has its own fallback before giving up on VA-API.
        if self.dmabuf_active.load(Ordering::Acquire) {
            disable_dmabuf();
            self.log.write("dmabuf frames marked as failed");
            return;
        }
        let factory = self
            .active_decoder_factory
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if factory == "vah264dec" {
            VAAPI_RUNTIME_FAILED.store(true, Ordering::Release);
            self.log.write("va-api marked as failed decoder=vah264dec");
        }
    }

    fn fail_connection_closed(&self) {
        self.fail(connection_closed_failure());
    }

    fn fail_host_disconnected(&self) {
        self.fail(StreamFailure {
            stage: ConnectStage::Session,
            code: "host_disconnected",
            detail: "The Xbox host ended the stream".to_string(),
            retryable: true,
        });
    }

    fn active_decoder_label(&self) -> String {
        self.active_decoder_label
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn reset_for_attempt(&self) {
        self.metrics.reset();
        *self.sdp_mids.lock().unwrap_or_else(PoisonError::into_inner) = Vec::new();
        self.ice_gathering_complete.store(false, Ordering::Release);
        self.ice_connected.store(false, Ordering::Release);
        self.local_candidate_count.store(0, Ordering::Relaxed);
        self.remote_candidate_count.store(0, Ordering::Relaxed);
        *self
            .last_ice_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = "new".to_string();
        *self
            .last_conn_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = "new".to_string();
        *self
            .last_signaling_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = "new".to_string();
        *self.startup.lock().unwrap_or_else(PoisonError::into_inner) =
            StartupCoordinator::new(self.kind == StreamKind::Home);
        self.handshake_acked.store(false, Ordering::Release);
        self.watchdog_started.store(false, Ordering::Release);
        self.channels_watchdog_started
            .store(false, Ordering::Release);
        self.input_loop_started.store(false, Ordering::Release);
        self.first_frame_emitted.store(false, Ordering::Release);
        self.first_sample_logged.store(false, Ordering::Release);
        self.video_pad_seen.store(false, Ordering::Release);
        self.video_branch_ready.store(false, Ordering::Release);
        self.decoder_failed.store(false, Ordering::Release);
        *self
            .active_decoder_factory
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = self.decoder_factory.clone();
        *self
            .active_decoder_label
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = decoder_label(&self.decoder_factory);
        *self
            .connected_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        self.local_candidates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.remote_candidates_seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.announced_gamepads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.frame_counter.store(0, Ordering::Relaxed);
        self.last_width.store(0, Ordering::Relaxed);
        self.last_height.store(0, Ordering::Relaxed);
        self.server_width.store(0, Ordering::Relaxed);
        self.server_height.store(0, Ordering::Relaxed);
    }
}

fn track_disconnect(shared: &Arc<StreamShared>, disconnect: Box<dyn FnOnce() + Send>) {
    shared
        .signal_handlers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(disconnect);
}

fn track_webrtc_handler(
    shared: &Arc<StreamShared>,
    webrtc: &gst::Element,
    handler_id: glib::SignalHandlerId,
) {
    let webrtc = webrtc.clone();
    track_disconnect(
        shared,
        Box::new(move || {
            webrtc.disconnect(handler_id);
        }),
    );
}

fn track_channel_handler(
    shared: &Arc<StreamShared>,
    channel: &WebRTCDataChannel,
    handler_id: glib::SignalHandlerId,
) {
    let channel = channel.clone();
    track_disconnect(
        shared,
        Box::new(move || {
            channel.disconnect(handler_id);
        }),
    );
}

fn disconnect_tracked_handlers(shared: &Arc<StreamShared>) {
    let handlers: Vec<Box<dyn FnOnce() + Send>> = {
        let mut guard = shared
            .signal_handlers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *guard)
    };
    let count = handlers.len();
    for handler in handlers {
        handler();
    }
    shared
        .log
        .write_final(&format!("disconnected {count} signal handler(s)"));
}

fn close_channels(shared: &Arc<StreamShared>) {
    let mut channels: Vec<WebRTCDataChannel> = Vec::new();
    for slot in [
        &shared.chat_channel,
        &shared.control_channel,
        &shared.input_channel,
        &shared.message_channel,
    ] {
        let taken = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(channel) = taken {
            channels.push(channel);
        }
    }
    let count = channels.len();
    for channel in channels {
        channel.close();
    }
    if count > 0 {
        shared
            .log
            .write_final(&format!("closed {count} data channel(s)"));
    }
}

fn delete_session_once(shared: &Arc<StreamShared>) {
    let path = shared
        .session_path
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    let Some(path) = path else {
        return;
    };
    match shared.api.stop_session(&path) {
        Ok(()) => shared.log.write_final("session deleted"),
        Err(err) => shared.log.write_final(&format!(
            "session delete failed: {}",
            safe_error_category(&err)
        )),
    }
}

fn teardown_current_attempt(shared: &Arc<StreamShared>) {
    let pipeline = shared
        .pipeline
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    // Handlers go first so state changes during shutdown cannot call back.
    disconnect_tracked_handlers(shared);
    if let Some(pipeline) = pipeline {
        match pipeline.set_state(gst::State::Null) {
            Ok(_) => shared.log.write_final("pipeline -> State::Null"),
            Err(_) => shared.log.write_final("pipeline -> State::Null failed"),
        }
        let _ = pipeline.state(Some(gst::ClockTime::from_seconds(1)));
    }
    let _ = shared
        .webrtc
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    *shared.voice.lock().unwrap_or_else(PoisonError::into_inner) = VoiceLine::default();
    close_channels(shared);
    *shared
        .sdp_mids
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Vec::new();
    shared
        .local_candidates
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    shared
        .remote_candidates_seen
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    shared
        .ice_gathering_complete
        .store(false, Ordering::Release);
    shared.ice_connected.store(false, Ordering::Release);
    shared.local_candidate_count.store(0, Ordering::Relaxed);
    shared.remote_candidate_count.store(0, Ordering::Relaxed);
    *shared
        .last_ice_state
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = "new".to_string();
    *shared
        .last_conn_state
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = "new".to_string();
    *shared
        .last_signaling_state
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = "new".to_string();
    delete_session_once(shared);
}

fn join_threads(shared: &Arc<StreamShared>) {
    let current_id = thread::current().id();
    loop {
        let batch: Vec<JoinHandle<()>> = {
            let mut handles = shared
                .threads
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *handles)
        };
        if batch.is_empty() {
            break;
        }
        for handle in batch {
            if handle.thread().id() != current_id {
                let _ = handle.join();
            }
        }
    }
}

fn spawn_tracked(
    shared: &Arc<StreamShared>,
    name: &str,
    body: impl FnOnce(Arc<StreamShared>) + Send + 'static,
) {
    if shared.is_stopped() {
        return;
    }
    let child_shared = Arc::clone(shared);
    let result = thread::Builder::new()
        .name(name.to_string())
        .spawn(move || body(child_shared));
    match result {
        Ok(handle) => {
            let mut handles = shared
                .threads
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if shared.is_stopped() {
                drop(handles);
                let _ = handle.join();
            } else {
                handles.push(handle);
            }
        }
        Err(_) => {
            shared
                .log
                .write(&format!("Failed to spawn worker thread '{name}'"));
            shared.fail(StreamFailure {
                stage: ConnectStage::Session,
                code: "stream_error",
                detail: tr(
                    "No se pudo iniciar un hilo de streaming",
                    "Could not start a streaming thread",
                    "Não foi possível iniciar uma thread de streaming",
                )
                .to_string(),
                retryable: true,
            });
        }
    }
}

/// Owns a running native streaming session and its GStreamer worker threads.
pub struct StreamController {
    shared: Arc<StreamShared>,
    session_handle: Option<JoinHandle<()>>,
    stopped: bool,
}

impl StreamController {
    /// Starts a cloud or remote-play session and begins streaming media events
    /// through `on_event`.
    pub fn start(
        api: XboxApiClient,
        kind: StreamKind,
        target_id: String,
        msal_lpt: Option<String>,
        config: AppConfig,
        gamepad: Arc<GamepadManager>,
        on_event: Arc<dyn Fn(StreamEvent) + Send + Sync + 'static>,
    ) -> Result<StreamController, String> {
        if let Err(err) = gst::init() {
            return Err(format!(
                "Failed to initialize GStreamer: {err}. Install required plugins with: {}",
                install_command(&packages::ALL)
            ));
        }

        let diagnostics = check_runtime_plugins();
        let mut missing: Vec<&str> = Vec::new();
        if !diagnostics.webrtcbin {
            missing.push("webrtcbin");
        }
        if !diagnostics.ice_ok {
            missing.push("ICE (nicesrc/nicesink)");
        }
        if !diagnostics.dtls_ok {
            missing.push("DTLS/SRTP (dtlsenc/dtlsdec/dtlssrtpenc/dtlssrtpdec)");
        }
        if !diagnostics.sctp_ok {
            missing.push("SCTP (sctpenc/sctpdec)");
        }
        if diagnostics.video_decoder.is_none() {
            missing.push("H.264 video decoder (vah264dec/vaapih264dec/avdec_h264/openh264dec)");
        }
        if !diagnostics.rtph264depay {
            missing.push("rtph264depay");
        }
        if !diagnostics.h264parse {
            missing.push("h264parse");
        }
        if !diagnostics.rtpopusdepay {
            missing.push("rtpopusdepay");
        }
        if !diagnostics.opusdec {
            missing.push("opusdec");
        }
        if diagnostics.audio_sink.is_none() {
            missing.push("audio sink (pipewiresink/pulsesink/autoaudiosink)");
        }
        if !diagnostics.appsink {
            missing.push("appsink");
        }
        if !missing.is_empty() {
            return Err(format!(
                "Missing required GStreamer plugin(s): {}. Install with: {}",
                missing.join(", "),
                install_command(&packages::ALL)
            ));
        }

        let decoder_factory = diagnostics.video_decoder.ok_or_else(|| {
            format!(
                "Missing H.264 video decoder. Install with: {}",
                install_command(&packages::ALL)
            )
        })?;
        let audio_sink_factory = diagnostics.audio_sink.ok_or_else(|| {
            format!(
                "Missing audio sink plugin. Install with: {}",
                install_command(&packages::ALL)
            )
        })?;

        let decoder_factory = if VAAPI_RUNTIME_FAILED.load(Ordering::Acquire) {
            software_decoder().map_or(decoder_factory, str::to_string)
        } else {
            decoder_factory
        };

        let (resolution, max_bitrate_kbps, codec_profile) = match kind {
            StreamKind::Cloud => (
                config.stream_resolution,
                config.max_video_bitrate_kbps,
                config.codec_profile,
            ),
            StreamKind::Home => (
                config.remote_play_resolution,
                config
                    .remote_play_max_video_bitrate_kbps
                    .unwrap_or(config.max_video_bitrate_kbps),
                config
                    .remote_play_codec_profile
                    .unwrap_or(config.codec_profile),
            ),
        };
        let prefer_ipv6 = match kind {
            StreamKind::Cloud => config.prefer_ipv6,
            StreamKind::Home => config.remote_play_prefer_ipv6,
        };
        let (target_width, target_height) = resolution_dimensions(resolution);
        let decoder_name = decoder_label(&decoder_factory);
        let stop_flag = Arc::new(StopFlag::new());

        let shared = Arc::new(StreamShared {
            api,
            kind,
            target_id,
            msal_lpt,
            session_path: Mutex::new(None),
            sdp_mids: Mutex::new(Vec::new()),
            log: StreamLog::new(kind, Arc::clone(&stop_flag)),
            stop_flag,
            keepalive_secs: AtomicU64::new(30),
            ice_gathering_complete: AtomicBool::new(false),
            ice_connected: AtomicBool::new(false),
            local_candidate_count: AtomicU32::new(0),
            remote_candidate_count: AtomicU32::new(0),
            last_ice_state: Mutex::new("new".to_string()),
            last_conn_state: Mutex::new("new".to_string()),
            last_signaling_state: Mutex::new("new".to_string()),
            startup: Mutex::new(StartupCoordinator::new(kind == StreamKind::Home)),
            handshake_acked: AtomicBool::new(false),
            watchdog_started: AtomicBool::new(false),
            channels_watchdog_started: AtomicBool::new(false),
            input_loop_started: AtomicBool::new(false),
            first_frame_emitted: AtomicBool::new(false),
            first_sample_logged: AtomicBool::new(false),
            video_pad_seen: AtomicBool::new(false),
            video_branch_ready: AtomicBool::new(false),
            decoder_failed: AtomicBool::new(false),
            dmabuf_active: AtomicBool::new(false),
            stats_enabled: AtomicBool::new(config.show_stats_hud),
            metrics: Arc::default(),
            active_decoder_factory: Mutex::new(decoder_factory.clone()),
            active_decoder_label: Mutex::new(decoder_name),
            stage_rank_reached: AtomicU8::new(0),
            failure_emitted: AtomicBool::new(false),
            connected_at: Mutex::new(None),
            pipeline: Mutex::new(None),
            webrtc: Mutex::new(None),
            control_channel: Mutex::new(None),
            input_channel: Mutex::new(None),
            message_channel: Mutex::new(None),
            chat_channel: Mutex::new(None),
            voice: Mutex::default(),
            voice_options: Mutex::new(voice_options(&config)),
            voice_turn: AtomicU64::new(0),
            voice_busy: Mutex::new(()),
            type_on_computer: config.type_on_computer,
            call_sound: Arc::default(),
            local_candidates: Mutex::new(Vec::new()),
            remote_candidates_seen: Mutex::new(HashSet::new()),
            signal_handlers: Mutex::new(Vec::new()),
            threads: Mutex::new(Vec::new()),
            on_event,
            disconnected_emitted: AtomicBool::new(false),
            gamepad,
            enable_vibration: AtomicBool::new(config.enable_vibration),
            announced_gamepads: Mutex::new(Vec::new()),
            decoder_factory,
            audio_sink: audio_sink_factory,
            prefer_ipv6,
            target_width,
            target_height,
            max_bitrate_kbps,
            codec_profile,
            start_instant: Instant::now(),
            frame_counter: AtomicU64::new(0),
            last_width: AtomicU32::new(0),
            last_height: AtomicU32::new(0),
            server_width: AtomicU32::new(0),
            server_height: AtomicU32::new(0),
        });

        let session_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("stream-session".to_string())
            .spawn(move || {
                #[cfg(feature = "preview")]
                if let Some(path) = session_shared.target_id.strip_prefix("file:") {
                    return run_file_session(&session_shared, path);
                }
                run_session(session_shared)
            })
            .map_err(|err| format!("Failed to spawn stream session thread: {err}"))?;

        Ok(StreamController {
            shared,
            session_handle: Some(handle),
            stopped: false,
        })
    }

    /// Requests cancellation without blocking; bounded waits and workers wake up.
    pub fn request_stop(&self) {
        self.shared.stop_flag.stop();
    }

    /// Requests a fresh keyframe from the host over the control DataChannel.
    pub fn request_keyframe(&self) {
        if self.shared.is_stopped() {
            return;
        }
        let message = protocol::control_keyframe_request_json(true);
        let _ = send_channel_json(
            &self.shared,
            &self.shared.control_channel,
            "control",
            &message,
        );
    }

    /// Telemetry is only collected while something displays it.
    pub fn set_stats_enabled(&self, enabled: bool) {
        self.shared.stats_enabled.store(enabled, Ordering::Relaxed);
    }

    /// Applies the vibration preference to the running session.
    pub fn set_vibration_enabled(&self, enabled: bool) {
        self.shared
            .enable_vibration
            .store(enabled, Ordering::Relaxed);
        if !enabled {
            self.shared.gamepad.stop_all_rumble();
        }
    }

    /// Leaves a line in the log of the game.
    pub fn note(&self, message: &str) {
        self.shared.log.write(message);
    }

    /// Answers a text the game asked for, or tells it that there is none.
    pub fn answer_text(&self, id: &str, text: Option<&str>) {
        let shared = &self.shared;
        let answer = protocol::text_answer_json(id, text);
        let sent = send_channel_json(shared, &shared.message_channel, "message", &answer);
        shared.log.write(&format!(
            "text answer: given={} sent={}",
            text.is_some(),
            sent.is_ok()
        ));
    }

    /// Turns the microphone on or off. What happens arrives as `Voice` events.
    pub fn set_microphone(&self, on: bool) {
        let shared = &self.shared;
        let turn = shared.voice_turn.load(Ordering::Acquire);
        if (turn % 2 == 1) == on {
            return;
        }
        // It only fails when the microphone has just closed by itself.
        let changed = shared
            .voice_turn
            .compare_exchange(turn, turn + 1, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if changed && on {
            spawn_tracked(shared, "voice", move |shared| run_voice(&shared, turn + 1));
        }
    }

    pub fn microphone_wanted(&self) -> bool {
        self.shared.voice_turn.load(Ordering::Acquire) % 2 == 1
    }

    /// Applies the voice settings, reopening the microphone if it was open.
    pub fn set_voice_options(&self, config: &AppConfig) {
        let new = voice_options(config);
        let old = std::mem::replace(
            &mut *self
                .shared
                .voice_options
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
            new.clone(),
        );
        if old != new && self.microphone_wanted() {
            self.set_microphone(false);
            self.set_microphone(true);
        }
    }

    /// Stops the stream, waits for the single session owner to tear down, and
    /// guarantees a single `Disconnected` event.
    pub fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        self.shared.stop_flag.stop();
        if let Some(handle) = self.session_handle.take() {
            if handle.thread().id() != thread::current().id() {
                let _ = handle.join();
            }
        }
        self.shared.emit_disconnected_once();
    }
}

impl Drop for StreamController {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_session(shared: Arc<StreamShared>) {
    let result = run_session_inner(&shared);
    if let Err(failure) = result {
        if !shared.is_stopped() || shared.failure_emitted.load(Ordering::Acquire) {
            shared.fail(failure);
        }
    }
    cleanup_stream(&shared);
}

fn cleanup_stream(shared: &Arc<StreamShared>) {
    shared.stop_flag.stop();
    teardown_current_attempt(shared);
    join_threads(shared);
    shared.gamepad.stop_all_rumble();
    shared.emit_disconnected_once();
}

enum AttemptOutcome {
    Completed,
    RetryFallback,
    Stopped,
    Failed(StreamFailure),
}

enum AttemptError {
    Stopped,
    PendingTimeout,
    Failed(StreamFailure),
}

type AttemptResult<T> = Result<T, AttemptError>;

fn attempt_failure(
    stage: ConnectStage,
    code: &'static str,
    detail: &str,
    retryable: bool,
) -> AttemptError {
    AttemptError::Failed(StreamFailure {
        stage,
        code,
        detail: detail.to_string(),
        retryable,
    })
}

fn run_session_inner(shared: &Arc<StreamShared>) -> Result<(), StreamFailure> {
    shared.advance_stage(ConnectStage::Session);
    shared.emit(StreamEvent::Connecting(
        tr(
            "Hablando con Xbox…",
            "Talking to Xbox…",
            "Falando com o Xbox…",
        )
        .to_string(),
    ));
    for attempt in 0..2u8 {
        let mode = if attempt == 0 {
            OfferMode::Compatible
        } else {
            OfferMode::SingleTransport
        };
        if attempt > 0 {
            shared
                .log
                .write("starting SDP fallback attempt 2 (SingleTransport) on fresh session");
            shared.emit(StreamEvent::Connecting(
                tr(
                    "Ese camino no funcionó; probamos otro…",
                    "That route did not work; trying another…",
                    "Esse caminho não funcionou; tentando outro…",
                )
                .to_string(),
            ));
        }
        match run_attempt(shared, mode, attempt) {
            AttemptOutcome::Completed | AttemptOutcome::Stopped => return Ok(()),
            AttemptOutcome::Failed(failure) => return Err(failure),
            AttemptOutcome::RetryFallback => {
                shared
                    .log
                    .write("SDP pending timeout on attempt 1; tearing down for fallback");
                teardown_current_attempt(shared);
                if shared.is_stopped() {
                    return Ok(());
                }
                shared.reset_for_attempt();
            }
        }
    }
    Err(StreamFailure {
        stage: ConnectStage::Sdp,
        code: "sdp_timeout",
        detail: "SDP negotiation failed after fallback".to_string(),
        retryable: true,
    })
}

fn run_attempt(shared: &Arc<StreamShared>, mode: OfferMode, attempt: u8) -> AttemptOutcome {
    match run_attempt_inner(shared, mode, attempt) {
        Ok(()) => AttemptOutcome::Completed,
        Err(AttemptError::Stopped) => AttemptOutcome::Stopped,
        Err(AttemptError::PendingTimeout) => {
            if attempt == 0 {
                AttemptOutcome::RetryFallback
            } else {
                AttemptOutcome::Failed(StreamFailure {
                    stage: ConnectStage::Sdp,
                    code: "sdp_timeout",
                    detail: "Timed out waiting for the SDP answer after fallback".to_string(),
                    retryable: true,
                })
            }
        }
        Err(AttemptError::Failed(failure)) => AttemptOutcome::Failed(failure),
    }
}

fn run_attempt_inner(
    shared: &Arc<StreamShared>,
    mode: OfferMode,
    _attempt: u8,
) -> AttemptResult<()> {
    if shared.is_stopped() {
        return Err(AttemptError::Stopped);
    }
    let response = match shared.api.start_session(shared.kind, &shared.target_id) {
        Ok(response) => response,
        Err(err) => {
            if shared.is_stopped() {
                return Err(AttemptError::Stopped);
            }
            let status = error_http_status(&err);
            let reason = server_error_reason(&err);
            shared.log.write(&format!(
                "start_session failed: {} server={}{}",
                safe_error_category(&err),
                shared.api.server_name().unwrap_or_default(),
                reason
                    .map(|text| format!(" reason: {text}"))
                    .unwrap_or_default()
            ));
            return Err(attempt_failure(
                ConnectStage::Session,
                "start_session_failed",
                &format!(
                    "Failed to start Xbox session{}{}",
                    status_suffix(status),
                    reason
                        .map(|text| format!(": {}", sanitize_log_line(text)))
                        .unwrap_or_default()
                ),
                // An accepted request without a session may do better next time.
                is_transient_status(status) || status.is_some_and(|code| code < 300),
            ));
        }
    };
    let session_state = normalize_session_state(&response.state);
    shared
        .log
        .write(&format!("start_session ok: state={session_state}"));
    let session_path = response.session_path;
    {
        let mut slot = shared
            .session_path
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = Some(session_path.clone());
    }
    if shared.is_stopped() {
        return Err(AttemptError::Stopped);
    }
    shared.advance_stage(ConnectStage::Console);
    shared.emit(StreamEvent::Connecting(
        tr(
            "Hablando con Xbox…",
            "Talking to Xbox…",
            "Falando com o Xbox…",
        )
        .to_string(),
    ));
    poll_session_provisioned(shared, &session_path)?;

    shared.log.write("session provisioned");
    shared.emit(StreamEvent::Connecting(
        tr(
            "Hablando con Xbox…",
            "Talking to Xbox…",
            "Falando com o Xbox…",
        )
        .to_string(),
    ));
    match shared.api.get_session_configuration(&session_path) {
        Ok(Some(pulse)) => {
            let keepalive = pulse.max(5);
            shared.keepalive_secs.store(keepalive, Ordering::Relaxed);
            shared
                .log
                .write(&format!("configuration ok: keepalive={keepalive}s"));
        }
        Ok(None) => {
            shared.keepalive_secs.store(30, Ordering::Relaxed);
            shared.log.write("configuration ok: keepalive default 30s");
        }
        Err(err) => {
            shared.log.write(&format!(
                "configuration warning: {}",
                safe_error_category(&err)
            ));
        }
    }
    if shared.is_stopped() {
        return Err(AttemptError::Stopped);
    }

    shared.advance_stage(ConnectStage::Sdp);
    shared.emit(StreamEvent::Connecting(
        tr(
            "Buscando el mejor camino por la red…",
            "Finding the best way through the network…",
            "Procurando o melhor caminho pela rede…",
        )
        .to_string(),
    ));
    let pipeline = start_pipeline(shared, mode)?;
    let webrtc = shared
        .webrtc
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .ok_or_else(|| {
            attempt_failure(
                ConnectStage::Sdp,
                "pipeline_missing",
                "WebRTC element missing after pipeline setup",
                true,
            )
        })?;
    negotiate_sdp(shared, &webrtc, &session_path, mode)?;

    let webrtc_weak = webrtc.downgrade();
    let path_keepalive = session_path.clone();
    spawn_tracked(shared, "session-keepalive", move |worker| {
        run_keepalive_loop(worker, path_keepalive);
    });
    let stats_weak = webrtc_weak;
    spawn_tracked(shared, "stream-stats", move |worker| {
        run_stats_loop(worker, stats_weak);
    });

    monitor_pipeline(shared, &pipeline);
    Ok(())
}

/// Retries transient failures only, waiting 500 ms and then 1000 ms.
fn send_msal_connect_with_retry(
    shared: &Arc<StreamShared>,
    session_path: &str,
    lpt: &str,
) -> Result<(), String> {
    let mut attempt = 1u64;
    loop {
        let result = shared.api.send_msal_connect(session_path, lpt);
        let Err(err) = &result else {
            return result;
        };
        if attempt >= 3 || !is_transient_status(error_http_status(err)) {
            return result;
        }
        shared.log.write(&format!(
            "msal connect retry after {} (attempt {attempt}/3)",
            safe_error_category(err)
        ));
        if shared.stop_flag.wait(Duration::from_millis(500 * attempt)) {
            return result;
        }
        attempt += 1;
    }
}

fn poll_session_provisioned(shared: &Arc<StreamShared>, session_path: &str) -> AttemptResult<()> {
    let mut clock = ProvisioningClock {
        phase_started: Instant::now(),
        queued: false,
    };
    let mut msal_sent = false;
    let mut last_state = "";
    let mut last_message = "";
    let mut consecutive_errors = 0u32;
    let mut failing_since: Option<Instant> = None;
    loop {
        if shared.is_stopped() {
            return Err(AttemptError::Stopped);
        }
        let state_response = match shared.api.get_session_state(session_path) {
            Ok(response) => {
                consecutive_errors = 0;
                failing_since = None;
                response
            }
            Err(err) => {
                if shared.is_stopped() {
                    return Err(AttemptError::Stopped);
                }
                let status = error_http_status(&err);
                let transient = is_transient_status(status);
                consecutive_errors += 1;
                shared.log.write(&format!(
                    "session state error: {} (consecutive={consecutive_errors})",
                    safe_error_category(&err)
                ));
                let failing_for = failing_since.get_or_insert_with(Instant::now).elapsed();
                // A short outage must not cost the place in the queue.
                if !transient || !state_errors_tolerated(failing_for, clock.queued) {
                    return Err(attempt_failure(
                        ConnectStage::Console,
                        "session_state_failed",
                        &format!("Session state request failed{}", status_suffix(status)),
                        transient,
                    ));
                }
                if shared
                    .stop_flag
                    .wait(state_error_backoff(status, consecutive_errors))
                {
                    return Err(AttemptError::Stopped);
                }
                continue;
            }
        };
        let raw_state = state_response.state.as_deref().unwrap_or_default();
        let state = normalize_session_state(raw_state);
        if state != last_state {
            let moved = if state_response.transfer_uri.is_some() {
                " (moved to another server)"
            } else {
                ""
            };
            let named = if state == "unknown" && is_safe_error_code(raw_state) {
                format!(" ({raw_state})")
            } else {
                String::new()
            };
            shared
                .log
                .write(&format!("session state -> {state}{named}{moved}"));
            last_state = state;
        }
        let message = provisioning_message(state, shared.kind);
        if message != last_message {
            last_message = message;
            shared.emit(StreamEvent::Connecting(message.to_string()));
        }
        match state {
            "provisioned" => return Ok(()),
            "readytoconnect" => {
                if !msal_sent {
                    let Some(lpt) = shared.msal_lpt.as_deref() else {
                        shared.log.write("missing MSAL LPT at ReadyToConnect");
                        return Err(attempt_failure(
                            ConnectStage::Console,
                            "missing_msal_lpt",
                            "Xbox session requires an MSAL token but none is available",
                            true,
                        ));
                    };
                    shared.log.write("sending MSAL connect request");
                    if let Err(err) = send_msal_connect_with_retry(shared, session_path, lpt) {
                        if shared.is_stopped() {
                            return Err(AttemptError::Stopped);
                        }
                        let status = error_http_status(&err);
                        shared.log.write(&format!(
                            "msal connect error: {}",
                            safe_error_category(&err)
                        ));
                        return Err(attempt_failure(
                            ConnectStage::Console,
                            "msal_connect_failed",
                            &format!(
                                "Failed to authenticate console session{}",
                                status_suffix(status)
                            ),
                            is_transient_status(status),
                        ));
                    }
                    msal_sent = true;
                    shared.log.write("msal connect ok");
                }
            }
            "failed" | "disconnected" | "closed" | "cancelled" | "timedout" => {
                let (code, detail) = match state {
                    "failed" => ("session_failed", "Xbox session reported failure"),
                    "disconnected" => ("session_disconnected", "Xbox session disconnected"),
                    "closed" => ("session_closed", "Xbox session closed"),
                    "cancelled" => ("session_cancelled", "Xbox session was cancelled"),
                    _ => ("session_timed_out", "Xbox session timed out"),
                };
                let detail = match session_error_code(&state_response) {
                    Some(server_code) => {
                        shared
                            .log
                            .write(&format!("session error code={server_code}"));
                        format!("{detail} (code={server_code})")
                    }
                    None => detail.to_string(),
                };
                return Err(attempt_failure(ConnectStage::Console, code, &detail, false));
            }
            _ => {}
        }
        let queued = is_queue_state(state);
        let limit = provisioning_limit(shared.kind, queued);
        if clock.elapsed(queued, Instant::now()) >= limit {
            let code = if queued {
                "queue_timeout"
            } else {
                "console_timeout"
            };
            return Err(attempt_failure(
                ConnectStage::Console,
                code,
                &format!(
                    "Timed out waiting for Xbox session provisioning after {}s",
                    limit.as_secs()
                ),
                true,
            ));
        }
        if shared.stop_flag.wait(state_poll_interval(queued)) {
            return Err(AttemptError::Stopped);
        }
    }
}

fn start_pipeline(shared: &Arc<StreamShared>, mode: OfferMode) -> AttemptResult<gst::Pipeline> {
    let pipeline = gst::Pipeline::new();
    let bundle_policy = match mode {
        OfferMode::Compatible => WebRTCBundlePolicy::MaxCompat,
        OfferMode::SingleTransport => WebRTCBundlePolicy::MaxBundle,
    };
    let latency_ms = match shared.kind {
        StreamKind::Home => 40u32,
        StreamKind::Cloud => 75u32,
    };
    let webrtc = gst::ElementFactory::make("webrtcbin")
        .name("webrtcbin")
        .property("bundle-policy", bundle_policy)
        .property("stun-server", STUN_SERVER_URI)
        .property("latency", latency_ms)
        .build()
        .map_err(|_| {
            attempt_failure(
                ConnectStage::Sdp,
                "webrtcbin_failed",
                "Failed to create webrtcbin",
                false,
            )
        })?;
    pipeline.add(&webrtc).map_err(|_| {
        attempt_failure(
            ConnectStage::Sdp,
            "pipeline_failed",
            "Failed to add webrtcbin to pipeline",
            false,
        )
    })?;
    {
        *shared
            .pipeline
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(pipeline.clone());
        *shared.webrtc.lock().unwrap_or_else(PoisonError::into_inner) = Some(webrtc.clone());
    }

    let audio_caps = gst::Caps::builder("application/x-rtp")
        .field("media", "audio")
        .field("encoding-name", "OPUS")
        .field("payload", 111i32)
        .field("clock-rate", 48000i32)
        .field("encoding-params", "2")
        .build();
    let voice_pad = add_audio_transceiver(&webrtc, &audio_caps);
    if voice_pad.is_none() {
        shared.log.write("voice line not available");
    }
    *shared.voice.lock().unwrap_or_else(PoisonError::into_inner) = VoiceLine {
        pad: voice_pad,
        ..VoiceLine::default()
    };
    let video_caps = h264_caps(shared.codec_profile, &shared.decoder_factory);
    let video_direction = WebRTCRTPTransceiverDirection::Recvonly;
    let _video_transceiver: WebRTCRTPTransceiver =
        webrtc.emit_by_name("add-transceiver", &[&video_direction, &video_caps]);
    shared.log.write(&format!(
        "local webrtc caps video structures: {}",
        video_caps.size()
    ));

    shared.metrics.watch_connection(&webrtc);
    connect_webrtc_signals(shared, &webrtc, &pipeline);
    if shared.is_stopped() {
        return Err(AttemptError::Stopped);
    }
    pipeline.set_state(gst::State::Ready).map_err(|_| {
        attempt_failure(
            ConnectStage::Sdp,
            "pipeline_ready_failed",
            "GStreamer pipeline failed to reach Ready",
            true,
        )
    })?;
    let (ready_result, ready_state, _) = pipeline.state(Some(gst::ClockTime::from_seconds(2)));
    if ready_result.is_err() || ready_state < gst::State::Ready {
        return Err(attempt_failure(
            ConnectStage::Sdp,
            "pipeline_ready_failed",
            "GStreamer pipeline failed to reach Ready state",
            true,
        ));
    }
    create_and_wire_data_channels(shared, &webrtc)?;
    if shared.is_stopped() {
        return Err(AttemptError::Stopped);
    }
    pipeline.set_state(gst::State::Playing).map_err(|_| {
        attempt_failure(
            ConnectStage::Sdp,
            "pipeline_playing_failed",
            "GStreamer pipeline failed to start",
            true,
        )
    })?;
    let (play_result, _play_state, _) = pipeline.state(Some(gst::ClockTime::from_seconds(2)));
    if play_result.is_err() {
        return Err(attempt_failure(
            ConnectStage::Sdp,
            "pipeline_playing_failed",
            "GStreamer pipeline failed to start Playing",
            true,
        ));
    }
    Ok(pipeline)
}

fn ensure_channels_watchdog(shared: &Arc<StreamShared>) {
    if shared
        .channels_watchdog_started
        .swap(true, Ordering::AcqRel)
    {
        return;
    }
    spawn_tracked(shared, "channels-watchdog", move |worker| {
        let started = Instant::now();
        loop {
            if worker.stop_flag.wait(Duration::from_millis(200)) {
                return;
            }
            if worker.input_loop_started.load(Ordering::Acquire) {
                return;
            }
            if started.elapsed() >= CHANNELS_TIMEOUT {
                worker.log.write("channels watchdog timed out");
                worker.fail(StreamFailure {
                    stage: ConnectStage::Channels,
                    code: "channels_timeout",
                    detail: "Timed out opening Xbox data channels".to_string(),
                    retryable: true,
                });
                return;
            }
        }
    });
}

fn ensure_first_frame_watchdog(shared: &Arc<StreamShared>) {
    if shared.watchdog_started.swap(true, Ordering::AcqRel) {
        return;
    }
    spawn_tracked(shared, "first-frame-watchdog", move |worker| {
        let started = Instant::now();
        let mut keyframes_requested = 0u32;
        let mut last_keyframe: Option<Instant> = None;
        loop {
            if worker.is_stopped() || worker.first_frame_emitted.load(Ordering::Acquire) {
                return;
            }
            if worker.decoder_failed.load(Ordering::Acquire) {
                worker.log.write("watchdog detected decoder failure");
                worker.note_decoder_failure();
                worker.fail(StreamFailure {
                    stage: ConnectStage::Video,
                    code: "decoder_failed",
                    detail: "H.264 video decoder failed".to_string(),
                    retryable: true,
                });
                return;
            }
            let now = Instant::now();
            if now.duration_since(started) >= FIRST_FRAME_TIMEOUT {
                let code = if !worker.video_pad_seen.load(Ordering::Acquire) {
                    "no_video_pad"
                } else {
                    "no_video_frame"
                };
                let detail = if code == "no_video_pad" {
                    "No video pad was negotiated by the host"
                } else {
                    "Video pad arrived but no frame was decoded"
                };
                worker
                    .log
                    .write(&format!("first-frame watchdog failed code={code}"));
                worker.fail(StreamFailure {
                    stage: ConnectStage::Video,
                    code,
                    detail: detail.to_string(),
                    retryable: true,
                });
                return;
            }
            let due = last_keyframe
                .is_none_or(|previous| now.duration_since(previous) >= KEYFRAME_REQUEST_INTERVAL);
            if due && keyframes_requested < MAX_KEYFRAME_REQUESTS {
                let message = protocol::control_keyframe_request_json(true);
                let _ = send_channel_json(&worker, &worker.control_channel, "control", &message);
                keyframes_requested += 1;
                last_keyframe = Some(now);
                worker.log.write(&format!(
                    "first-frame watchdog requested keyframe {keyframes_requested}/4"
                ));
            }
            if worker.stop_flag.wait(Duration::from_millis(100)) {
                return;
            }
        }
    });
}

fn connect_webrtc_signals(
    shared: &Arc<StreamShared>,
    webrtc: &gst::Element,
    pipeline: &gst::Pipeline,
) {
    {
        let shared_state = Arc::clone(shared);
        let handler = webrtc.connect_notify(Some("ice-connection-state"), move |el, _| {
            let state = el.property::<WebRTCICEConnectionState>("ice-connection-state");
            let name = ice_connection_state_name(state);
            *shared_state
                .last_ice_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = name.to_string();
            shared_state
                .log
                .write(&format!("webrtc ice-connection-state -> {name}"));
            match state {
                WebRTCICEConnectionState::Connected | WebRTCICEConnectionState::Completed => {
                    shared_state.ice_connected.store(true, Ordering::Release);
                    if !shared_state.is_stopped()
                        && !shared_state.first_frame_emitted.load(Ordering::Acquire)
                    {
                        shared_state.emit(StreamEvent::Connecting(
                            tr(
                                "Conectando el mando…",
                                "Connecting the controller…",
                                "Conectando o controle…",
                            )
                            .to_string(),
                        ));
                    }
                    ensure_channels_watchdog(&shared_state);
                }
                WebRTCICEConnectionState::Failed => {
                    shared_state.fail(StreamFailure {
                        stage: ConnectStage::Ice,
                        code: "ice_failed",
                        detail: "ICE connection failed".to_string(),
                        retryable: true,
                    });
                }
                WebRTCICEConnectionState::Closed => {
                    shared_state.fail_connection_closed();
                }
                WebRTCICEConnectionState::Disconnected => {
                    if !shared_state.is_stopped() {
                        shared_state.emit(StreamEvent::Connecting(
                            tr(
                                "La red se cortó un momento; reconectando…",
                                "The network dropped for a moment; reconnecting…",
                                "A rede caiu por um momento; reconectando…",
                            )
                            .to_string(),
                        ));
                    }
                }
                _ => {
                    if !shared_state.is_stopped() {
                        shared_state.emit(StreamEvent::Connecting(
                            tr(
                                "Buscando el mejor camino por la red…",
                                "Finding the best way through the network…",
                                "Procurando o melhor caminho pela rede…",
                            )
                            .to_string(),
                        ));
                    }
                }
            }
        });
        track_webrtc_handler(shared, webrtc, handler);
    }
    {
        let shared_state = Arc::clone(shared);
        let handler = webrtc.connect_notify(Some("connection-state"), move |el, _| {
            let state = el.property::<WebRTCPeerConnectionState>("connection-state");
            let name = peer_connection_state_name(state);
            *shared_state
                .last_conn_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = name.to_string();
            shared_state
                .log
                .write(&format!("webrtc connection-state -> {name}"));
            match state {
                WebRTCPeerConnectionState::Failed => {
                    shared_state.fail(StreamFailure {
                        stage: ConnectStage::Ice,
                        code: "peer_connection_failed",
                        detail: "WebRTC peer connection failed".to_string(),
                        retryable: true,
                    });
                }
                WebRTCPeerConnectionState::Closed => {
                    shared_state.fail_connection_closed();
                }
                WebRTCPeerConnectionState::Disconnected if !shared_state.is_stopped() => {
                    shared_state.emit(StreamEvent::Connecting(
                        tr(
                            "Reconectando la conexión…",
                            "Reconnecting…",
                            "Reconectando a conexão…",
                        )
                        .to_string(),
                    ));
                }
                _ => {}
            }
        });
        track_webrtc_handler(shared, webrtc, handler);
    }
    {
        let shared_state = Arc::clone(shared);
        let handler = webrtc.connect_notify(Some("ice-gathering-state"), move |el, _| {
            let state = el.property::<WebRTCICEGatheringState>("ice-gathering-state");
            let name = ice_gathering_state_name(state);
            shared_state
                .log
                .write(&format!("webrtc ice-gathering-state -> {name}"));
            if state == WebRTCICEGatheringState::Complete {
                shared_state
                    .ice_gathering_complete
                    .store(true, Ordering::Release);
            }
        });
        track_webrtc_handler(shared, webrtc, handler);
    }
    {
        let shared_state = Arc::clone(shared);
        let handler = webrtc.connect_notify(Some("signaling-state"), move |el, _| {
            let state = el.property::<WebRTCSignalingState>("signaling-state");
            let name = signaling_state_name(state);
            *shared_state
                .last_signaling_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = name.to_string();
            shared_state
                .log
                .write(&format!("webrtc signaling-state -> {name}"));
        });
        track_webrtc_handler(shared, webrtc, handler);
    }
    {
        let shared_ice = Arc::clone(shared);
        let handler = webrtc.connect(
            "on-ice-candidate",
            false,
            move |values: &[glib::Value]| -> Option<glib::Value> {
                let mline = values
                    .get(1)
                    .and_then(|value| value.get::<u32>().ok())
                    .unwrap_or(0);
                let candidate = values.get(2).and_then(|value| value.get::<String>().ok())?;
                if candidate.is_empty() {
                    shared_ice
                        .ice_gathering_complete
                        .store(true, Ordering::Release);
                    return None;
                }
                let sdp_mid = shared_ice
                    .sdp_mids
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(mline as usize)
                    .cloned()
                    .or_else(|| Some(mline.to_string()));
                shared_ice
                    .local_candidate_count
                    .fetch_add(1, Ordering::Relaxed);
                shared_ice
                    .local_candidates
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(IceCandidatePayload {
                        candidate,
                        sdp_mid,
                        sdp_m_line_index: Some(mline),
                    });
                None
            },
        );
        track_webrtc_handler(shared, webrtc, handler);
    }
    {
        let shared_pad = Arc::clone(shared);
        let pipeline_weak = pipeline.downgrade();
        let handler = webrtc.connect_pad_added(move |_webrtc, pad| {
            if pad.direction() != gst::PadDirection::Src {
                return;
            }
            let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
            let media = caps
                .structure(0)
                .and_then(|structure| structure.get::<String>("media").ok())
                .unwrap_or_default();
            let media_label = if media.eq_ignore_ascii_case("video") {
                "video"
            } else if media.eq_ignore_ascii_case("audio") {
                "audio"
            } else {
                "other"
            };
            shared_pad
                .log
                .write(&format!("pad-added: media={media_label}"));
            let Some(pipeline) = pipeline_weak.upgrade() else {
                return;
            };
            if media.eq_ignore_ascii_case("video") {
                shared_pad.video_pad_seen.store(true, Ordering::Release);
                match attach_video_branch(&shared_pad, &pipeline, pad) {
                    Ok(tier) => {
                        shared_pad.video_branch_ready.store(true, Ordering::Release);
                        shared_pad
                            .log
                            .write(&format!("attached video branch tier={tier}"));
                    }
                    Err(err) => {
                        shared_pad.decoder_failed.store(true, Ordering::Release);
                        shared_pad.log.write(&format!("video branch failed: {err}"));
                    }
                }
            } else if media.eq_ignore_ascii_case("audio") {
                match attach_audio_branch(&shared_pad, &pipeline, pad) {
                    Ok(()) => shared_pad.log.write("attached audio branch"),
                    Err(err) => shared_pad
                        .log
                        .write(&format!("audio branch warning: {err}")),
                }
            }
        });
        track_webrtc_handler(shared, webrtc, handler);
    }
}

fn wire_channel_close_and_error(
    shared: &Arc<StreamShared>,
    channel: &WebRTCDataChannel,
    label: &'static str,
) {
    let shared_close = Arc::clone(shared);
    let close_handler = channel.connect_on_close(move |_channel| {
        shared_close
            .log
            .write(&format!("DataChannel '{label}' closed"));
    });
    track_channel_handler(shared, channel, close_handler);
    let shared_error = Arc::clone(shared);
    let error_handler = channel.connect_on_error(move |_channel, _error| {
        shared_error
            .log
            .write(&format!("DataChannel '{label}' error"));
    });
    track_channel_handler(shared, channel, error_handler);
}

fn wire_channel_open(
    shared: &Arc<StreamShared>,
    channel: &WebRTCDataChannel,
    label: &'static str,
    event: Option<StartupEvent>,
) {
    let shared_open = Arc::clone(shared);
    let open_handler = channel.connect_on_open(move |_channel| {
        shared_open
            .log
            .write(&format!("DataChannel '{label}' opened"));
        if let Some(event) = event {
            startup_event(&shared_open, event);
        }
    });
    track_channel_handler(shared, channel, open_handler);
}

fn create_and_wire_data_channels(
    shared: &Arc<StreamShared>,
    webrtc: &gst::Element,
) -> AttemptResult<()> {
    let chat = create_data_channel(webrtc, "chat", "chatV1").map_err(|_| {
        attempt_failure(
            ConnectStage::Channels,
            "data_channel_create_failed",
            "Failed to create chat data channel",
            true,
        )
    })?;
    let control = create_data_channel(webrtc, "control", "controlV1").map_err(|_| {
        attempt_failure(
            ConnectStage::Channels,
            "data_channel_create_failed",
            "Failed to create control data channel",
            true,
        )
    })?;
    let input = create_data_channel(webrtc, "input", "1.0").map_err(|_| {
        attempt_failure(
            ConnectStage::Channels,
            "data_channel_create_failed",
            "Failed to create input data channel",
            true,
        )
    })?;
    let message = create_data_channel(webrtc, "message", "messageV1").map_err(|_| {
        attempt_failure(
            ConnectStage::Channels,
            "data_channel_create_failed",
            "Failed to create message data channel",
            true,
        )
    })?;
    shared
        .log
        .write("Created 4 DataChannels (chat, control, input, message)");

    {
        *shared
            .chat_channel
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(chat.clone());
        *shared
            .control_channel
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(control.clone());
        *shared
            .input_channel
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(input.clone());
        *shared
            .message_channel
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(message.clone());
    }

    wire_channel_open(shared, &chat, "chat", None);
    wire_channel_close_and_error(shared, &chat, "chat");

    wire_channel_open(shared, &control, "control", Some(StartupEvent::ControlOpen));
    wire_channel_close_and_error(shared, &control, "control");

    wire_channel_open(shared, &input, "input", Some(StartupEvent::InputOpen));
    wire_channel_close_and_error(shared, &input, "input");

    wire_channel_open(shared, &message, "message", Some(StartupEvent::MessageOpen));
    wire_channel_close_and_error(shared, &message, "message");

    let shared_message_string = Arc::clone(shared);
    let message_string_handler = message.connect_on_message_string(move |_channel, text| {
        if let Some(text) = text {
            handle_message_payload(&shared_message_string, text);
        }
    });
    track_channel_handler(shared, &message, message_string_handler);
    let shared_message_data = Arc::clone(shared);
    let message_data_handler = message.connect_on_message_data(move |_channel, bytes| {
        if let Some(bytes) = bytes {
            if let Ok(text) = std::str::from_utf8(bytes.as_ref()) {
                handle_message_payload(&shared_message_data, text);
            }
        }
    });
    track_channel_handler(shared, &message, message_data_handler);

    let shared_input = Arc::clone(shared);
    let input_handler = input.connect_on_message_data(move |_channel, bytes| {
        let Some(bytes) = bytes else {
            return;
        };
        match protocol::parse_server_input_packet(bytes.as_ref()) {
            Some(ServerInputEvent::Vibration(frame)) => {
                shared_input.gamepad.apply_rumble(
                    &frame,
                    shared_input.enable_vibration.load(Ordering::Relaxed),
                );
                // Vibration may have been turned off while the effect was uploading.
                if !shared_input.enable_vibration.load(Ordering::Acquire) {
                    shared_input.gamepad.stop_all_rumble();
                }
                shared_input.emit(StreamEvent::Vibration(frame));
            }
            Some(ServerInputEvent::ServerMetadata { width, height }) if width > 0 && height > 0 => {
                shared_input.server_width.store(width, Ordering::Relaxed);
                shared_input.server_height.store(height, Ordering::Relaxed);
            }
            _ => {}
        }
    });
    track_channel_handler(shared, &input, input_handler);

    Ok(())
}

fn startup_event(shared: &Arc<StreamShared>, event: StartupEvent) {
    let actions = {
        let mut coordinator = shared
            .startup
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match event {
            StartupEvent::MessageOpen => coordinator.on_message_open(),
            StartupEvent::HandshakeAck => coordinator.on_handshake_ack(),
            StartupEvent::ControlOpen => coordinator.on_control_open(),
            StartupEvent::InputOpen => coordinator.on_input_open(),
        }
    };
    if !actions.is_empty() {
        run_startup_actions(shared, actions);
    }
}

fn run_startup_actions(shared: &Arc<StreamShared>, actions: Vec<StartupAction>) {
    for action in actions {
        if shared.is_stopped() {
            break;
        }
        match action {
            StartupAction::SendHandshake => {
                let handshake = protocol::message_handshake_json();
                let _ = send_channel_json(shared, &shared.message_channel, "message", &handshake);
                shared.log.write("messageV1 Handshake sent");
            }
            StartupAction::SendControlAuth => {
                let auth = protocol::control_auth_json();
                if send_channel_json(shared, &shared.control_channel, "control", &auth).is_err() {
                    shared.fail(StreamFailure {
                        stage: ConnectStage::Channels,
                        code: "control_auth_failed",
                        detail: "Failed to authorize Xbox control channel".to_string(),
                        retryable: true,
                    });
                    break;
                }
                shared.log.write("controlV1 authorizationRequest sent");
            }
            StartupAction::SendControlVideoPreference => {
                let preference = protocol::control_video_preference_json(
                    shared.target_width,
                    shared.target_height,
                    60,
                );
                let _ = send_channel_json(shared, &shared.control_channel, "control", &preference);
            }
            StartupAction::SendControlResolutionUpdate => {
                let update = protocol::control_resolution_update_json(shared.target_height);
                let _ = send_channel_json(shared, &shared.control_channel, "control", &update);
            }
            StartupAction::SendInputMetadata => {
                let elapsed_ms = shared.start_instant.elapsed().as_secs_f64() * 1000.0;
                let metadata =
                    protocol::encode_client_metadata(CLIENT_METADATA_SEQUENCE, elapsed_ms, 1);
                if send_channel_bytes(&shared.input_channel, metadata).is_ok() {
                    shared.log.write("sent input ClientMetadata");
                } else {
                    shared
                        .log
                        .write("warning: could not send input ClientMetadata");
                }
            }
            StartupAction::AnnounceConnectedGamepads => {
                let frames = shared.gamepad.snapshot();
                *shared
                    .announced_gamepads
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) =
                    frames.iter().map(|frame| frame.index).collect();
                for frame in &frames {
                    let message = protocol::control_gamepad_changed_json(frame.index, true);
                    let _ = send_channel_json(shared, &shared.control_channel, "control", &message);
                }
                shared
                    .log
                    .write(&format!("announced {} connected gamepad(s)", frames.len()));
            }
            StartupAction::StartGamepadLoop => {
                shared.log.write("input gamepad loop starting");
                spawn_gamepad_loop(shared);
            }
        }
    }
}

fn transaction_target_category(value: &serde_json::Value) -> &'static str {
    if let Some(target) = value.get("target").and_then(serde_json::Value::as_str) {
        return classify_transaction_target(Some(target));
    }
    if let Some(content) = value.get("content") {
        if let Some(target) = content.get("target").and_then(serde_json::Value::as_str) {
            return classify_transaction_target(Some(target));
        }
        if let Some(text) = content.as_str() {
            if let Ok(inner) = serde_json::from_str::<serde_json::Value>(text) {
                if let Some(target) = inner.get("target").and_then(serde_json::Value::as_str) {
                    return classify_transaction_target(Some(target));
                }
            }
        }
    }
    classify_transaction_target(None)
}

/// Why Xbox says it ends the game, such as `KickForBeingIdle`.
fn disconnect_reason(value: &serde_json::Value) -> Option<String> {
    let content = value.get("content")?;
    let inner = content
        .as_str()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok());
    let reason = inner.as_ref().unwrap_or(content).get("reason")?.as_str()?;
    is_safe_error_code(reason).then(|| reason.to_string())
}

/// Xbox also uses its disconnect message to warn of what is still to come.
fn handle_disconnect_message(shared: &Arc<StreamShared>, value: &serde_json::Value) {
    let reason = disconnect_reason(value);
    let name = reason.as_deref().unwrap_or("none");
    if !name.starts_with("Warning") {
        shared
            .log
            .write(&format!("messageV1 disconnect requested by host: {name}"));
        shared.fail_host_disconnected();
        return;
    }
    shared
        .log
        .write(&format!("messageV1 warning from host: {name}"));
    let session_path = shared
        .session_path
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    // On the player's own console, saying they are still there is enough.
    if let (StreamKind::Home, Some(path)) = (shared.kind, session_path) {
        spawn_tracked(shared, "idle-keepalive", move |worker| {
            let result = match worker.api.send_keepalive(&path) {
                Ok(()) => "ok".to_string(),
                Err(err) => safe_error_category(&err),
            };
            worker
                .log
                .write(&format!("keepalive after warning: {result}"));
        });
    }
}

fn classify_transaction_target(target: Option<&str>) -> &'static str {
    let Some(target) = target else {
        return "missing";
    };
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return "missing";
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with("disconnect") {
        return "disconnect";
    }
    if lower.starts_with("/streaming/systemui") {
        return "system-ui";
    }
    if lower.starts_with("/streaming/characteristics") {
        return "characteristics";
    }
    if lower.starts_with("/streaming/properties") {
        return "properties";
    }
    if lower.starts_with("/streaming/session") {
        return "session";
    }
    "unsupported"
}

fn handle_message_payload(shared: &Arc<StreamShared>, text: &str) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        shared.log.write("messageV1 rx invalid json");
        return;
    };
    let msg_type = value.get("type").and_then(serde_json::Value::as_str);
    match msg_type {
        Some("HandshakeAck") => {
            if shared.handshake_acked.swap(true, Ordering::AcqRel) {
                return;
            }
            shared.log.write("messageV1 HandshakeAck received");
            let startup_configs = protocol::message_startup_configs(
                shared.target_width,
                shared.target_height,
                shared.type_on_computer,
            );
            shared.log.write(&format!(
                "sending {} startup config message(s) type_on_computer={}",
                startup_configs.len(),
                shared.type_on_computer
            ));
            for startup_message in startup_configs {
                let _ =
                    send_channel_json(shared, &shared.message_channel, "message", &startup_message);
            }
            *shared
                .connected_at
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
            shared.advance_stage(ConnectStage::Channels);
            shared.advance_stage(ConnectStage::Video);
            if !shared.first_frame_emitted.load(Ordering::Acquire) {
                ensure_first_frame_watchdog(shared);
            }
            startup_event(shared, StartupEvent::HandshakeAck);
        }
        Some("TransactionStart") => {
            let request = protocol::text_request(&value).filter(|_| shared.type_on_computer);
            if let Some(request) = request {
                // The texts themselves never reach the log.
                shared
                    .log
                    .write(&format!("text request: max={}", request.max_length));
                shared.emit(StreamEvent::AskText(request));
                return;
            }
            if let Some(id) = value
                .get("id")
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.is_empty())
            {
                let reply = protocol::message_transaction_complete_json(id, 0);
                let _ = send_channel_json(shared, &shared.message_channel, "message", &reply);
            }
            let category = transaction_target_category(&value);
            shared
                .log
                .write(&format!("messageV1 TransactionStart target={category}"));
            if category == "disconnect" {
                handle_disconnect_message(shared, &value);
            }
        }
        Some("Message") => {
            if transaction_target_category(&value) == "disconnect" {
                handle_disconnect_message(shared, &value);
            } else {
                shared.log.write("messageV1 rx message");
            }
        }
        Some("TransactionComplete") | Some("Handshake") => {
            shared.log.write("messageV1 rx known control message");
        }
        Some(kind) => {
            let known = is_safe_error_code(kind);
            let name = if known { kind } else { "unknown" };
            shared.log.write(&format!("messageV1 rx type={name}"));
            let id = value.get("id").and_then(serde_json::Value::as_str);
            if let Some(id) = id.filter(|_| kind.ends_with("Cancel")) {
                shared.emit(StreamEvent::ForgetText(id.to_string()));
            }
        }
        None => {}
    }
}

fn request_sdp_answer(
    shared: &Arc<StreamShared>,
    session_path: &str,
    offer_sdp: &str,
) -> AttemptResult<String> {
    shared.emit(StreamEvent::Connecting(
        tr(
            "Buscando el mejor camino por la red…",
            "Finding the best way through the network…",
            "Procurando o melhor caminho pela rede…",
        )
        .to_string(),
    ));
    let (exchange, diagnostic) = match shared.api.post_sdp_diagnostic(session_path, offer_sdp) {
        Ok(result) => result,
        Err(err) => {
            if shared.is_stopped() {
                return Err(AttemptError::Stopped);
            }
            let status = error_http_status(&err);
            shared
                .log
                .write(&format!("sdp post error: {}", safe_error_category(&err)));
            let code = match status {
                Some(code) => sdp_http_code(code),
                None => "sdp_network_error",
            };
            return Err(attempt_failure(
                ConnectStage::Sdp,
                code,
                &format!("SDP offer request failed{}", status_suffix(status)),
                is_transient_status(status) || matches!(status, Some(200..=299)),
            ));
        }
    };
    shared.log.write(&format!(
        "sdp post: status={} body_bytes={} shape={}",
        diagnostic.status, diagnostic.body_bytes, diagnostic.shape
    ));
    if diagnostic.status >= 400 {
        return Err(attempt_failure(
            ConnectStage::Sdp,
            sdp_http_code(diagnostic.status),
            &format!("SDP offer rejected (HTTP {})", diagnostic.status),
            is_transient_status(Some(diagnostic.status)),
        ));
    }
    let post_unknown = diagnostic.shape == "unknown-nonempty";
    if let Exchange::Ready(answer) = exchange {
        shared.log.write("sdp answer received inline");
        return Ok(answer);
    }

    shared.emit(StreamEvent::Connecting(
        tr(
            "Buscando el mejor camino por la red…",
            "Finding the best way through the network…",
            "Procurando o melhor caminho pela rede…",
        )
        .to_string(),
    ));
    let deadline = Instant::now() + SDP_PENDING_TIMEOUT;
    let mut poll_count = 0u32;
    let mut consecutive_unknown = u32::from(post_unknown);
    let mut consecutive_errors = 0u32;
    loop {
        if shared.is_stopped() {
            return Err(AttemptError::Stopped);
        }
        if Instant::now() >= deadline {
            shared
                .log
                .write(&format!("sdp poll timeout after {poll_count} poll(s)"));
            return Err(AttemptError::PendingTimeout);
        }
        let (exchange, diagnostic) = match shared.api.poll_sdp_diagnostic(session_path) {
            Ok(result) => result,
            Err(err) => {
                if shared.is_stopped() {
                    return Err(AttemptError::Stopped);
                }
                let status = error_http_status(&err);
                shared
                    .log
                    .write(&format!("sdp poll error: {}", safe_error_category(&err)));
                consecutive_errors += 1;
                if is_transient_status(status) && consecutive_errors <= MAX_TRANSIENT_ERRORS {
                    if shared.stop_flag.wait(Duration::from_secs(1)) {
                        return Err(AttemptError::Stopped);
                    }
                    continue;
                }
                let code = match status {
                    Some(code) => sdp_http_code(code),
                    None => "sdp_network_error",
                };
                return Err(attempt_failure(
                    ConnectStage::Sdp,
                    code,
                    &format!("SDP answer poll failed{}", status_suffix(status)),
                    is_transient_status(status) || matches!(status, Some(200..=299)),
                ));
            }
        };
        consecutive_errors = 0;
        poll_count += 1;
        shared.log.write(&format!(
            "sdp poll #{}: status={} body_bytes={} shape={}",
            poll_count, diagnostic.status, diagnostic.body_bytes, diagnostic.shape
        ));
        if diagnostic.status >= 400 {
            return Err(attempt_failure(
                ConnectStage::Sdp,
                sdp_http_code(diagnostic.status),
                &format!("SDP answer poll rejected (HTTP {})", diagnostic.status),
                is_transient_status(Some(diagnostic.status)),
            ));
        }
        match exchange {
            Exchange::Ready(answer) => {
                shared
                    .log
                    .write(&format!("sdp answer received after {poll_count} poll(s)"));
                return Ok(answer);
            }
            Exchange::Pending => {
                if diagnostic.shape == "unknown-nonempty" {
                    consecutive_unknown += 1;
                    if consecutive_unknown >= 3 {
                        shared
                            .log
                            .write("sdp poll aborted after 3 unknown responses");
                        return Err(attempt_failure(
                            ConnectStage::Sdp,
                            "sdp_unknown_response",
                            "Unexpected response while waiting for SDP answer",
                            true,
                        ));
                    }
                } else {
                    consecutive_unknown = 0;
                }
            }
        }
        if shared.stop_flag.wait(Duration::from_millis(500)) {
            return Err(AttemptError::Stopped);
        }
    }
}

fn build_remote_mid_map(mids: &[Option<String>]) -> (HashMap<String, u32>, u32) {
    let mut map = HashMap::new();
    for (index, mid) in mids.iter().enumerate() {
        if let Some(mid) = mid {
            if !mid.is_empty() {
                map.insert(mid.clone(), index as u32);
            }
        }
    }
    (map, mids.len() as u32)
}

fn bundle_is_unambiguous(sdp: &str, mids: &[Option<String>]) -> bool {
    let mut group_mids: Vec<String> = Vec::new();
    let mut group_lines = 0usize;
    for raw_line in sdp.lines() {
        let line = raw_line.trim();
        if line
            .get(..14)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("a=group:BUNDLE"))
        {
            group_lines += 1;
            if group_lines > 1 {
                return false;
            }
            group_mids.extend(line.split_whitespace().skip(1).map(str::to_string));
        }
    }
    if group_lines != 1 || group_mids.is_empty() {
        return false;
    }
    let all_mids: Vec<&str> = mids.iter().filter_map(|mid| mid.as_deref()).collect();
    if all_mids.is_empty() {
        return false;
    }
    all_mids
        .iter()
        .all(|mid| group_mids.iter().any(|group_mid| group_mid == mid))
        && group_mids.len() == all_mids.len()
}

fn resolve_remote_mline(
    candidate: &IceCandidatePayload,
    remote_mid_map: &HashMap<String, u32>,
    remote_mline_count: u32,
    bundle_unambiguous: bool,
) -> Option<u32> {
    // With one BUNDLE group every candidate belongs to the transport owner.
    if bundle_unambiguous {
        return Some(0);
    }
    candidate
        .sdp_mid
        .as_deref()
        .filter(|mid| !mid.is_empty())
        .and_then(|mid| remote_mid_map.get(mid).copied())
        .or_else(|| {
            candidate
                .sdp_m_line_index
                .filter(|index| *index < remote_mline_count)
        })
}

fn negotiate_sdp(
    shared: &Arc<StreamShared>,
    webrtc: &gst::Element,
    session_path: &str,
    mode: OfferMode,
) -> AttemptResult<()> {
    let offer_promise = gst::Promise::new();
    webrtc.emit_by_name::<()>(
        "create-offer",
        &[&None::<gst::Structure>, &Some(offer_promise.clone())],
    );
    if finish_promise(
        &offer_promise,
        shared.stop_flag.as_ref(),
        Duration::from_secs(5),
        "create-offer",
    )
    .is_err()
    {
        if shared.is_stopped() {
            return Err(AttemptError::Stopped);
        }
        shared.log.write("create-offer failed");
        return Err(attempt_failure(
            ConnectStage::Sdp,
            "create_offer_failed",
            "WebRTC failed to create an SDP offer",
            true,
        ));
    }
    let Some(reply) = offer_promise.get_reply() else {
        return Err(attempt_failure(
            ConnectStage::Sdp,
            "create_offer_failed",
            "WebRTC create-offer returned no reply",
            true,
        ));
    };
    if reply.get::<glib::Error>("error").is_ok() {
        return Err(attempt_failure(
            ConnectStage::Sdp,
            "create_offer_failed",
            "WebRTC create-offer rejected",
            true,
        ));
    }
    let Ok(offer) = reply.get::<WebRTCSessionDescription>("offer") else {
        return Err(attempt_failure(
            ConnectStage::Sdp,
            "create_offer_failed",
            "WebRTC offer reply did not contain an SDP offer",
            true,
        ));
    };
    let sdp_text = match offer.sdp().as_text() {
        Ok(text) => text.to_string(),
        Err(_) => {
            return Err(attempt_failure(
                ConnectStage::Sdp,
                "create_offer_failed",
                "Failed to serialize the local SDP offer",
                true,
            ));
        }
    };
    let rewritten = match protocol::rewrite_offer(
        &sdp_text,
        shared.max_bitrate_kbps,
        shared.codec_profile,
        mode,
    ) {
        Ok(rewritten) => rewritten,
        Err(_) => {
            shared.log.write("rewrite_offer failed");
            return Err(attempt_failure(
                ConnectStage::Sdp,
                "sdp_rewrite_failed",
                "Failed to rewrite the local SDP offer",
                false,
            ));
        }
    };
    shared.log.write(&format!(
        "local offer summary: {}",
        summarize_sdp_mlines(&rewritten)
    ));
    shared.log.write(&format!(
        "local offer ice credential pairs: {}",
        count_ice_credential_pairs(&rewritten)
    ));
    let Ok(sdp_message) = SDPMessage::parse_buffer(rewritten.as_bytes()) else {
        return Err(attempt_failure(
            ConnectStage::Sdp,
            "sdp_parse_failed",
            "Failed to parse the rewritten local SDP offer",
            false,
        ));
    };
    *shared
        .sdp_mids
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = extract_sdp_mids(&rewritten);
    let local_description = WebRTCSessionDescription::new(WebRTCSDPType::Offer, sdp_message);
    let local_promise = gst::Promise::new();
    webrtc.emit_by_name::<()>(
        "set-local-description",
        &[&local_description, &Some(local_promise.clone())],
    );
    if finish_promise(
        &local_promise,
        shared.stop_flag.as_ref(),
        Duration::from_secs(5),
        "set-local-description",
    )
    .is_err()
    {
        if shared.is_stopped() {
            return Err(AttemptError::Stopped);
        }
        shared.log.write("set-local-description failed");
        return Err(attempt_failure(
            ConnectStage::Sdp,
            "set_local_description_failed",
            "Failed to apply the local SDP description",
            true,
        ));
    }
    shared.log.write("set-local-description ok");
    shared
        .voice
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .offer = rewritten.clone();

    let answer_sdp = request_sdp_answer(shared, session_path, &rewritten)?;
    shared.log.write(&format!(
        "remote answer summary: {}",
        summarize_sdp_mlines(&answer_sdp)
    ));
    shared.log.write(&format!(
        "remote answer ice credential pairs: {}",
        count_ice_credential_pairs(&answer_sdp)
    ));
    let remote_mids = match protocol::extract_media_mids(&answer_sdp) {
        Ok(mids) => mids,
        Err(_) => {
            shared.log.write("failed to extract remote SDP media mids");
            return Err(attempt_failure(
                ConnectStage::Sdp,
                "sdp_mids_failed",
                "Failed to parse remote SDP media identifiers",
                false,
            ));
        }
    };
    let bundle_unambiguous = bundle_is_unambiguous(&answer_sdp, &remote_mids);
    let (remote_mid_map, remote_mline_count) = build_remote_mid_map(&remote_mids);
    let Ok(answer_message) = SDPMessage::parse_buffer(answer_sdp.as_bytes()) else {
        shared.log.write("failed to parse remote SDP answer");
        return Err(attempt_failure(
            ConnectStage::Sdp,
            "sdp_parse_failed",
            "Failed to parse the remote SDP answer",
            false,
        ));
    };
    let answer_description = WebRTCSessionDescription::new(WebRTCSDPType::Answer, answer_message);
    shared.emit(StreamEvent::Connecting(
        tr(
            "Buscando el mejor camino por la red…",
            "Finding the best way through the network…",
            "Procurando o melhor caminho pela rede…",
        )
        .to_string(),
    ));
    let remote_promise = gst::Promise::new();
    webrtc.emit_by_name::<()>(
        "set-remote-description",
        &[&answer_description, &Some(remote_promise.clone())],
    );
    if finish_promise(
        &remote_promise,
        shared.stop_flag.as_ref(),
        Duration::from_secs(5),
        "set-remote-description",
    )
    .is_err()
    {
        if shared.is_stopped() {
            return Err(AttemptError::Stopped);
        }
        shared.log.write("set-remote-description failed");
        return Err(attempt_failure(
            ConnectStage::Sdp,
            "set_remote_description_failed",
            "Failed to apply the remote SDP answer",
            true,
        ));
    }
    shared.log.write("set-remote-description ok");

    if shared.is_stopped() {
        return Err(AttemptError::Stopped);
    }
    shared.advance_stage(ConnectStage::Ice);
    shared.emit(StreamEvent::Connecting(
        tr(
            "Buscando el mejor camino por la red…",
            "Finding the best way through the network…",
            "Procurando o melhor caminho pela rede…",
        )
        .to_string(),
    ));
    let webrtc_weak = webrtc.downgrade();
    let session_owned = session_path.to_string();
    spawn_tracked(shared, "ice-exchange", move |worker| {
        run_ice_exchange(
            worker,
            webrtc_weak,
            session_owned,
            remote_mid_map,
            remote_mline_count,
            bundle_unambiguous,
        );
    });
    Ok(())
}

fn process_remote_candidates(
    shared: &Arc<StreamShared>,
    webrtc_weak: &glib::WeakRef<gst::Element>,
    candidates: &[IceCandidatePayload],
    remote_mid_map: &HashMap<String, u32>,
    remote_mline_count: u32,
    bundle_unambiguous: bool,
) {
    let mut accepted = 0u32;
    let mut rejected = 0u32;
    let mut skipped = 0u32;
    for remote_candidate in candidates {
        if shared.is_stopped() {
            return;
        }
        let candidate = strip_ice_prefix(&remote_candidate.candidate).to_string();
        if candidate.is_empty() || candidate.to_ascii_lowercase().contains("end-of-candidates") {
            skipped += 1;
            continue;
        }
        let lower = candidate.to_ascii_lowercase();
        if lower.contains("tcptype") {
            skipped += 1;
            continue;
        }
        let Some(mline) = resolve_remote_mline(
            remote_candidate,
            remote_mid_map,
            remote_mline_count,
            bundle_unambiguous,
        ) else {
            skipped += 1;
            continue;
        };
        let key = format!("{mline} {}", candidate.trim());
        if shared
            .remote_candidates_seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&key)
        {
            skipped += 1;
            continue;
        }
        let Some(webrtc) = webrtc_weak.upgrade() else {
            return;
        };
        let promise = gst::Promise::new();
        webrtc.emit_by_name::<()>(
            "add-ice-candidate-full",
            &[&mline, &candidate, &Some(promise.clone())],
        );
        let ok = finish_promise(
            &promise,
            shared.stop_flag.as_ref(),
            Duration::from_secs(2),
            "add-ice-candidate-full",
        )
        .is_ok();
        if ok {
            shared
                .remote_candidates_seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key);
            accepted += 1;
        } else if shared.is_stopped() {
            return;
        } else {
            rejected += 1;
        }
    }
    shared
        .remote_candidate_count
        .fetch_add(accepted, Ordering::Relaxed);
    shared.log.write(&format!(
        "remote ICE candidates: accepted={accepted} rejected={rejected} skipped={skipped}"
    ));
}

fn run_ice_exchange(
    shared: Arc<StreamShared>,
    webrtc_weak: glib::WeakRef<gst::Element>,
    session_path: String,
    remote_mid_map: HashMap<String, u32>,
    remote_mline_count: u32,
    bundle_unambiguous: bool,
) {
    let started = Instant::now();
    let poll_until = started + ICE_POLL_WINDOW;
    let deadline = started + ICE_DEADLINE;
    let mut sent_local = false;
    let mut last_poll: Option<Instant> = None;
    let mut poll_count = 0u32;
    let mut post_errors = 0u32;
    let mut get_errors = 0u32;
    let error_action = |transient: bool, consecutive: u32| {
        ice_error_action(
            transient,
            consecutive,
            shared.remote_candidate_count.load(Ordering::Relaxed) > 0,
            shared.ice_connected.load(Ordering::Acquire),
        )
    };

    while !shared.is_stopped() {
        let mut post_failed = false;
        let outgoing = {
            let mut queue = shared
                .local_candidates
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if queue.is_empty() {
                None
            } else {
                Some(std::mem::take(&mut *queue))
            }
        };
        if let Some(batch) = outgoing {
            let ordered = crate::xbox_api::order_local_candidates(batch, shared.prefer_ipv6);
            shared.log.write(&format!(
                "posting local ICE candidates: {}",
                summarize_candidates(&ordered)
            ));
            match shared.api.post_ice_candidates(&session_path, &ordered) {
                Ok(()) => {
                    post_errors = 0;
                    sent_local = true;
                    shared
                        .log
                        .write(&format!("posted {} local ICE candidates", ordered.len()));
                }
                Err(err) => {
                    if shared.is_stopped() {
                        return;
                    }
                    let status = error_http_status(&err);
                    shared.log.write(&format!(
                        "post ice candidates error: {}",
                        safe_error_category(&err)
                    ));
                    post_errors += 1;
                    if error_action(is_transient_status(status), post_errors)
                        == IceErrorAction::Fail
                    {
                        shared.fail(StreamFailure {
                            stage: ConnectStage::Ice,
                            code: "ice_post_failed",
                            detail: format!(
                                "Failed to post ICE candidates{}",
                                status_suffix(status)
                            ),
                            retryable: is_transient_status(status),
                        });
                        return;
                    }
                    post_failed = true;
                    {
                        let mut queue = shared
                            .local_candidates
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        let newer = std::mem::replace(&mut *queue, ordered);
                        queue.extend(newer);
                    }
                    if !shared.ice_connected.load(Ordering::Acquire)
                        && shared.stop_flag.wait(Duration::from_secs(1))
                    {
                        return;
                    }
                }
            }
        }

        let ready_to_poll = sent_local || started.elapsed() >= Duration::from_millis(1500);
        let poll_due = ready_to_poll
            && Instant::now() < poll_until
            && last_poll.is_none_or(|previous| previous.elapsed() >= Duration::from_secs(1));
        if poll_due {
            last_poll = Some(Instant::now());
            match shared.api.poll_ice_candidates_diagnostic(
                &session_path,
                shared.kind,
                shared.prefer_ipv6,
            ) {
                Ok((exchange, diagnostic)) => {
                    poll_count += 1;
                    shared.log.write(&format!(
                        "ice poll #{}: status={} body_bytes={} shape={}",
                        poll_count, diagnostic.status, diagnostic.body_bytes, diagnostic.shape
                    ));
                    if diagnostic.status >= 400 {
                        get_errors += 1;
                        let transient = is_transient_status(Some(diagnostic.status));
                        if error_action(transient, get_errors) == IceErrorAction::Fail {
                            shared.fail(StreamFailure {
                                stage: ConnectStage::Ice,
                                code: ice_http_code(diagnostic.status),
                                detail: format!(
                                    "ICE candidate poll rejected (HTTP {})",
                                    diagnostic.status
                                ),
                                retryable: transient,
                            });
                            return;
                        }
                    } else {
                        get_errors = 0;
                    }
                    if let Exchange::Ready(candidates) = exchange {
                        shared.log.write(&format!(
                            "received remote ICE candidates: {}",
                            summarize_candidates(&candidates)
                        ));
                        process_remote_candidates(
                            &shared,
                            &webrtc_weak,
                            &candidates,
                            &remote_mid_map,
                            remote_mline_count,
                            bundle_unambiguous,
                        );
                    }
                }
                Err(err) => {
                    if shared.is_stopped() {
                        return;
                    }
                    let status = error_http_status(&err);
                    shared.log.write(&format!(
                        "poll ice candidates error: {}",
                        safe_error_category(&err)
                    ));
                    get_errors += 1;
                    if error_action(is_transient_status(status), get_errors) == IceErrorAction::Fail
                    {
                        shared.fail(StreamFailure {
                            stage: ConnectStage::Ice,
                            code: "ice_poll_failed",
                            detail: format!(
                                "Failed to poll ICE candidates{}",
                                status_suffix(status)
                            ),
                            retryable: is_transient_status(status),
                        });
                        return;
                    }
                }
            }
        }

        let queue_empty = shared
            .local_candidates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty();
        if shared.ice_connected.load(Ordering::Acquire) && (queue_empty || post_failed) {
            shared.log.write(if queue_empty {
                "ICE exchange complete: connected and local queue drained"
            } else {
                "ICE exchange complete: connected, pending local candidates dropped"
            });
            ensure_channels_watchdog(&shared);
            break;
        }
        if Instant::now() >= deadline {
            if !shared.ice_connected.load(Ordering::Acquire) {
                shared.log.write("ICE exchange timed out before connected");
                shared.fail(StreamFailure {
                    stage: ConnectStage::Ice,
                    code: "ice_timeout",
                    detail: "Timed out waiting for ICE connection".to_string(),
                    retryable: true,
                });
            } else {
                shared
                    .log
                    .write("ICE exchange deadline reached after connected");
            }
            break;
        }
        if shared.stop_flag.wait(Duration::from_millis(250)) {
            break;
        }
    }
}

fn run_keepalive_loop(shared: Arc<StreamShared>, session_path: String) {
    let mut consecutive_failures = 0u32;
    let mut next_wait_secs = shared.keepalive_secs.load(Ordering::Relaxed).max(5);
    let mut last_frames = shared.frame_counter.load(Ordering::Relaxed);
    while !shared.is_stopped() {
        if shared.stop_flag.wait(Duration::from_secs(next_wait_secs)) {
            break;
        }
        if shared.is_stopped() {
            break;
        }
        let response = shared.api.send_keepalive(&session_path);
        // Read after the request: frames that arrived while it was in flight count.
        let current_frames = shared.frame_counter.load(Ordering::Relaxed);
        let frames_advancing = current_frames > last_frames;
        last_frames = current_frames;
        match response {
            Ok(()) => {
                if consecutive_failures > 0 {
                    shared.log.write("keepalive recovered");
                }
                consecutive_failures = 0;
                next_wait_secs = shared.keepalive_secs.load(Ordering::Relaxed).max(5);
            }
            Err(err) => {
                if shared.is_stopped() {
                    break;
                }
                let status = error_http_status(&err);
                consecutive_failures += 1;
                shared.log.write(&format!(
                    "keepalive warning: {} (consecutive={consecutive_failures}){}",
                    safe_error_category(&err),
                    server_error_reason(&err)
                        .map(|text| format!(" reason: {text}"))
                        .unwrap_or_default()
                ));
                if keepalive_is_terminal(status, frames_advancing) {
                    shared.log.write("keepalive rejected with terminal status");
                    shared.fail(StreamFailure {
                        stage: ConnectStage::Session,
                        code: "keepalive_rejected",
                        detail: "Session keepalive was rejected".to_string(),
                        retryable: false,
                    });
                    break;
                }
                if frames_advancing {
                    next_wait_secs = shared
                        .keepalive_secs
                        .load(Ordering::Relaxed)
                        .clamp(5, KEEPALIVE_RETRY_SECS);
                    continue;
                }
                if consecutive_failures >= 3 {
                    shared.log.write("keepalive failed repeatedly");
                    shared.fail(StreamFailure {
                        stage: ConnectStage::Session,
                        code: "keepalive_failed",
                        detail: "Session keepalive failed repeatedly".to_string(),
                        retryable: true,
                    });
                    break;
                }
                let backoff = 1u64 << consecutive_failures.min(3);
                next_wait_secs = backoff.max(1);
            }
        }
    }
}

/// Asks webrtcbin for its counters, parsing them on the thread that replies.
fn request_webrtc_stats(webrtc: &gst::Element, stop_flag: &StopFlag) -> Option<ParsedWebRtcStats> {
    let (tx, rx) = mpsc::sync_channel(1);
    let promise = gst::Promise::with_change_func(move |reply| {
        let stats = reply
            .ok()
            .flatten()
            .filter(|reply| reply.get::<glib::Error>("error").is_err())
            .map(parse_webrtc_stats);
        let _ = tx.try_send(stats);
    });
    webrtc.emit_by_name::<()>("get-stats", &[&None::<gst::Pad>, &Some(promise)]);
    let deadline = Instant::now() + Duration::from_millis(800);
    while !stop_flag.is_set() && Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(stats) => return stats,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
    None
}

fn run_stats_loop(shared: Arc<StreamShared>, webrtc_weak: glib::WeakRef<gst::Element>) {
    let mut last_frames: u64 = 0;
    let mut last_instant = Instant::now();
    let mut previous_video_bytes: Option<(u64, Instant)> = None;
    // The last few seconds, as a loss rarely shows in a single one.
    let mut packets: VecDeque<(u64, i64)> = VecDeque::new();
    let mut stall = StallWatch::default();
    let mut decoder_reported = false;
    while !shared.stop_flag.wait(Duration::from_secs(1)) {
        let now = Instant::now();
        let elapsed = now.duration_since(last_instant).as_secs_f64();
        last_instant = now;
        let frames = shared.frame_counter.load(Ordering::Relaxed);
        let frame_delta = frames.saturating_sub(last_frames);
        last_frames = frames;
        let fps = if elapsed > 0.0 {
            (frame_delta as f64 / elapsed) as f32
        } else {
            0.0
        };
        let width = non_zero(shared.last_width.load(Ordering::Relaxed))
            .or_else(|| non_zero(shared.server_width.load(Ordering::Relaxed)))
            .unwrap_or(shared.target_width);
        let height = non_zero(shared.last_height.load(Ordering::Relaxed))
            .or_else(|| non_zero(shared.server_height.load(Ordering::Relaxed)))
            .unwrap_or(shared.target_height);

        let pictures = shared.metrics.take_frames();
        // Frames that keep coming already prove the video is alive.
        let show = shared.stats_enabled.load(Ordering::Relaxed);
        let mut sample = ParsedWebRtcStats::default();
        if show || frame_delta == 0 {
            if let Some(webrtc) = webrtc_weak.upgrade() {
                sample = request_webrtc_stats(&webrtc, &shared.stop_flag).unwrap_or_default();
            }
        }

        let mut bitrate_kbps = None;
        if let Some(total_bytes) = sample.video_bytes {
            if let Some((previous_bytes, previous_instant)) = previous_video_bytes {
                let delta_secs = now.duration_since(previous_instant).as_secs_f64();
                if delta_secs > 0.0 && total_bytes >= previous_bytes {
                    bitrate_kbps =
                        Some((total_bytes - previous_bytes) as f64 * 8.0 / 1000.0 / delta_secs);
                }
            }
            previous_video_bytes = Some((total_bytes, now));
        } else {
            previous_video_bytes = None;
        }

        if let Some(current) = sample.inbound_packets {
            if sample.packet_loss_pct.is_none() {
                sample.packet_loss_pct = packets
                    .front()
                    .and_then(|first| interval_loss_pct(*first, current));
            }
            packets.push_back(current);
            if packets.len() > LOSS_WINDOW {
                packets.pop_front();
            }
        } else {
            packets.clear();
        }

        if shared.is_stopped() {
            break;
        }
        if shared.first_frame_emitted.load(Ordering::Acquire) {
            stall.tick(&shared, frames, sample.video_bytes);
            // Settings names the decoder in use even with the HUD hidden.
            if !show && std::mem::replace(&mut decoder_reported, true) {
                continue;
            }
        } else if !show {
            continue;
        }
        shared.emit(StreamEvent::Stats(StreamStats {
            fps,
            width,
            height,
            decoder: shared.active_decoder_label(),
            bitrate_kbps,
            rtt_ms: shared.metrics.round_trip_ms().or(sample.rtt_ms),
            jitter_ms: sample.jitter_ms,
            packet_loss_pct: sample.packet_loss_pct,
            transport_family: sample.transport_family,
            decode_ms: pictures.decode_ms,
            frames: (pictures.decoded + pictures.skipped, pictures.skipped),
            downloaded: shared.metrics.downloaded(),
            uploaded: shared.metrics.uploaded(),
            playing: shared
                .connected_at
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .map(|since| since.elapsed())
                .unwrap_or_default(),
        }));
    }
}

/// Post-first-frame progress tracking, driven by the stats loop.
#[derive(Default)]
struct StallWatch {
    frames: u64,
    bytes: u64,
    last_progress: Option<Instant>,
    last_keyframe: Option<Instant>,
    announced: bool,
    last_frame_progress: Option<Instant>,
    frozen_requests: u32,
}

impl StallWatch {
    /// Data may keep arriving while the decoder has lost its references. No
    /// notice or failure here: static scenes also decode few frames.
    fn request_keyframe_if_frozen(&mut self, shared: &Arc<StreamShared>, now: Instant) {
        let Some(last_frame) = self.last_frame_progress else {
            return;
        };
        let since_request = self
            .last_keyframe
            .map(|previous| now.duration_since(previous).as_secs());
        if !frozen_needs_keyframe(
            now.duration_since(last_frame).as_secs(),
            self.frozen_requests,
            since_request,
        ) {
            return;
        }
        self.frozen_requests += 1;
        self.last_keyframe = Some(now);
        let message = protocol::control_keyframe_request_json(true);
        let _ = send_channel_json(shared, &shared.control_channel, "control", &message);
        shared.log.write("frozen video requested keyframe");
    }

    fn tick(&mut self, shared: &Arc<StreamShared>, frames: u64, bytes: Option<u64>) {
        let now = Instant::now();
        // Arriving bytes count as progress: static scenes decode few frames.
        let progressed = frames != self.frames || bytes.is_some_and(|value| value != self.bytes);
        if frames != self.frames || self.last_frame_progress.is_none() {
            self.last_frame_progress = Some(now);
            self.frozen_requests = 0;
        }
        self.frames = frames;
        if let Some(value) = bytes {
            self.bytes = value;
        }
        let last = match self.last_progress {
            Some(last) if !progressed => last,
            _ => {
                self.last_progress = Some(now);
                self.announced = false;
                self.request_keyframe_if_frozen(shared, now);
                return;
            }
        };
        let ice_ok = matches!(
            shared
                .last_ice_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_str(),
            "connected" | "completed"
        );
        let action = stall_action(now.duration_since(last).as_secs(), ice_ok);
        match action {
            StallAction::None => {}
            StallAction::RequestKeyframe | StallAction::Reconnecting => {
                if self
                    .last_keyframe
                    .is_none_or(|previous| previous.elapsed() >= KEYFRAME_REQUEST_INTERVAL)
                {
                    self.last_keyframe = Some(now);
                    let message = protocol::control_keyframe_request_json(true);
                    let _ = send_channel_json(shared, &shared.control_channel, "control", &message);
                    shared.log.write("stall watchdog requested keyframe");
                }
                if action == StallAction::Reconnecting && !self.announced {
                    self.announced = true;
                    shared.emit(StreamEvent::Connecting(
                        tr(
                            "Reconectando vídeo…",
                            "Reconnecting video…",
                            "Reconectando vídeo…",
                        )
                        .to_string(),
                    ));
                }
            }
            StallAction::Fail => shared.fail(StreamFailure {
                stage: ConnectStage::Video,
                code: "video_stalled",
                detail: "Video stopped arriving from the Xbox host".to_string(),
                retryable: true,
            }),
        }
    }
}

fn cleanup_added_elements(pipeline: &gst::Pipeline, elements: &[gst::Element]) {
    for element in elements.iter().rev() {
        let _ = element.set_state(gst::State::Null);
        let _ = pipeline.remove(element);
    }
}

struct VideoTierSpec<'a> {
    tier_label: &'static str,
    decoder_factory: &'a str,
    use_vapostproc: bool,
    nv12_convert: bool,
    /// Set when frames stay on the GPU all the way to the display.
    dmabuf_caps: Option<gst::Caps>,
}

fn attach_video_branch(
    shared: &Arc<StreamShared>,
    pipeline: &gst::Pipeline,
    pad: &gst::Pad,
) -> Result<&'static str, String> {
    let vaapi_broken = VAAPI_RUNTIME_FAILED.load(Ordering::Acquire) && software_decoder().is_some();
    let has_vah264 = !vaapi_broken && gst::ElementFactory::find("vah264dec").is_some();
    let has_vapostproc = gst::ElementFactory::find("vapostproc").is_some();

    if has_vah264 {
        if let Some(caps) = dmabuf_caps("vah264dec") {
            let spec = VideoTierSpec {
                tier_label: "vaapi_dmabuf",
                decoder_factory: "vah264dec",
                use_vapostproc: false,
                nv12_convert: false,
                dmabuf_caps: Some(caps),
            };
            match try_attach_video_tier(shared, pipeline, pad, &spec) {
                Ok(()) => {
                    shared.dmabuf_active.store(true, Ordering::Release);
                    return Ok(spec.tier_label);
                }
                Err(err) => shared
                    .log
                    .write(&format!("video tier {} failed: {err}", spec.tier_label)),
            }
        }
    }
    if has_vah264 && has_vapostproc {
        let spec = VideoTierSpec {
            tier_label: "vaapi_vapostproc",
            decoder_factory: "vah264dec",
            use_vapostproc: true,
            nv12_convert: false,
            dmabuf_caps: None,
        };
        match try_attach_video_tier(shared, pipeline, pad, &spec) {
            Ok(()) => return Ok(spec.tier_label),
            Err(err) => shared
                .log
                .write(&format!("video tier {} failed: {err}", spec.tier_label)),
        }
    }
    if has_vah264 {
        let spec = VideoTierSpec {
            tier_label: "vaapi_nv12_convert",
            decoder_factory: "vah264dec",
            use_vapostproc: false,
            nv12_convert: true,
            dmabuf_caps: None,
        };
        match try_attach_video_tier(shared, pipeline, pad, &spec) {
            Ok(()) => return Ok(spec.tier_label),
            Err(err) => shared
                .log
                .write(&format!("video tier {} failed: {err}", spec.tier_label)),
        }
    }

    let software_factory = software_decoder()
        .map(str::to_string)
        .unwrap_or_else(|| shared.decoder_factory.clone());
    let spec = VideoTierSpec {
        tier_label: "software",
        decoder_factory: &software_factory,
        use_vapostproc: false,
        nv12_convert: false,
        dmabuf_caps: None,
    };
    try_attach_video_tier(shared, pipeline, pad, &spec)?;
    Ok(spec.tier_label)
}

/// Plays a local H.264 file through the same decoding path as a stream, to look
/// at it and measure it without an account.
#[cfg(feature = "preview")]
fn run_file_session(shared: &Arc<StreamShared>, path: &str) {
    spawn_gamepad_loop(shared);
    spawn_tracked(shared, "stats", |shared| {
        run_stats_loop(shared, glib::WeakRef::new());
    });
    let description = "filesrc name=file ! qtdemux ! h264parse ! clocksync \
        ! rtph264pay config-interval=-1 pt=96 name=pay";
    let played = gst::parse::launch(description)
        .map_err(|err| err.to_string())
        .and_then(|element| {
            element
                .downcast::<gst::Pipeline>()
                .map_err(|_| "not a pipeline".to_string())
        })
        .and_then(|pipeline| {
            let file = pipeline.by_name("file").ok_or("no source")?;
            file.set_property("location", path);
            let pay = pipeline.by_name("pay").ok_or("no payloader")?;
            let pad = pay.static_pad("src").ok_or("no pad")?;
            let tier = attach_video_branch(shared, &pipeline, &pad)?;
            eprintln!("preview tier: {tier}");
            *shared
                .pipeline
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(pipeline.clone());
            pipeline
                .set_state(gst::State::Playing)
                .map_err(|err| err.to_string())
        });
    if let Err(err) = played {
        eprintln!("preview failed: {err}");
    }
    while !shared.stop_flag.wait(Duration::from_secs(1)) {}
    teardown_current_attempt(shared);
}

fn try_attach_video_tier(
    shared: &Arc<StreamShared>,
    pipeline: &gst::Pipeline,
    pad: &gst::Pad,
    spec: &VideoTierSpec<'_>,
) -> Result<(), String> {
    let depay = make_named_element("rtph264depay", "video-depay")?;
    let parse = make_named_element("h264parse", "video-parse")?;
    let decoder = gst::ElementFactory::make(spec.decoder_factory)
        .name("video-decoder")
        .build()
        .map_err(|_| format!("Failed to create decoder '{}'", spec.decoder_factory))?;
    for element in [&depay, &decoder] {
        for property in [
            "request-keyframe",
            "wait-for-keyframe",
            "automatic-request-sync-points",
        ] {
            set_bool_if_present(element, property, true);
        }
    }
    let appsink_element = gst::ElementFactory::make("appsink")
        .name("video-sink")
        .property("max-buffers", 1u32)
        .property("drop", true)
        .property("sync", false)
        .property("emit-signals", false)
        .property("enable-last-sample", false)
        .build()
        .map_err(|_| "Failed to create appsink".to_string())?;
    let appsink = appsink_element
        .clone()
        .downcast::<AppSink>()
        .map_err(|_| "appsink factory did not create an AppSink".to_string())?;

    let shared_frames = Arc::clone(shared);
    let decoder_for_log = spec.decoder_factory.to_string();
    let callbacks = AppSinkCallbacks::builder()
        .new_sample(move |sink| {
            if shared_frames.is_stopped() {
                return Ok(gst::FlowSuccess::Ok);
            }
            let Ok(sample) = sink.pull_sample() else {
                return Err(gst::FlowError::Eos);
            };
            let Some(mut frame) = frame_from_sample(&sample) else {
                return Ok(gst::FlowSuccess::Ok);
            };
            let pts = sample.buffer().and_then(|buffer| buffer.pts());
            frame.arrived = shared_frames.metrics.frame_decoded(pts);
            let (width, height) = (frame.width, frame.height);
            if shared_frames
                .first_sample_logged
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                let features = sample
                    .caps()
                    .and_then(|caps| caps.features(0))
                    .map(|feature| feature.to_string())
                    .unwrap_or_else(|| "none".to_string());
                shared_frames.log.write(&format!(
                    "video first sample: decoder={decoder_for_log} memory={features}"
                ));
            }
            shared_frames.last_width.store(width, Ordering::Relaxed);
            shared_frames.last_height.store(height, Ordering::Relaxed);
            frame.number = shared_frames.frame_counter.fetch_add(1, Ordering::Relaxed);
            if shared_frames
                .first_frame_emitted
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                shared_frames.advance_stage(ConnectStage::Channels);
                shared_frames.advance_stage(ConnectStage::Video);
                shared_frames
                    .log
                    .write("first decoded video frame received");
                *shared_frames
                    .connected_at
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
                shared_frames.emit(StreamEvent::Connected);
            }
            shared_frames.emit(StreamEvent::Frame(frame));
            Ok(gst::FlowSuccess::Ok)
        })
        .propose_allocation(|_, query| {
            // Without this the decoder copies frames whose stride has padding.
            query.add_allocation_meta::<VideoMeta>(None);
            true
        })
        .build();
    appsink.set_callbacks(callbacks);

    // The headers can only be completed when they travel with the pictures.
    let whole_pictures = gst::Caps::builder("video/x-h264")
        .field("stream-format", "byte-stream")
        .field("alignment", "au")
        .build();
    let mut elements: Vec<gst::Element> = vec![
        depay.clone(),
        make_capsfilter("video-h264-caps", whole_pictures)?,
        parse.clone(),
        decoder.clone(),
    ];
    show_pictures_at_once(shared, &depay);
    if let Some(caps) = &spec.dmabuf_caps {
        elements.push(make_capsfilter("video-dmabuf-caps", caps.clone())?);
    } else if spec.use_vapostproc {
        let vapostproc = make_named_element("vapostproc", "video-postproc")?;
        elements.push(vapostproc);
    } else if spec.nv12_convert {
        let nv12_caps = gst::Caps::builder("video/x-raw")
            .field("format", "NV12")
            .build();
        elements.push(make_capsfilter("video-nv12-caps", nv12_caps)?);
        elements.push(make_named_element("videoconvert", "video-convert")?);
    } else {
        elements.push(make_named_element("videoconvert", "video-convert")?);
    }
    if spec.dmabuf_caps.is_none() {
        let bgra_caps = gst::Caps::builder("video/x-raw")
            .field("format", "BGRA")
            .build();
        elements.push(make_capsfilter("video-bgra-caps", bgra_caps)?);
    }
    elements.push(appsink_element);

    let mut added: Vec<gst::Element> = Vec::new();
    let result = (|| -> Result<(), String> {
        for element in &elements {
            pipeline
                .add(element)
                .map_err(|_| "Failed to add video element to pipeline".to_string())?;
            added.push(element.clone());
        }
        for pair in elements.windows(2) {
            pair[0]
                .link(&pair[1])
                .map_err(|_| "Failed to link video elements".to_string())?;
        }
        for element in &elements {
            element
                .sync_state_with_parent()
                .map_err(|_| "Failed to start video element".to_string())?;
        }
        *shared
            .active_decoder_factory
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = spec.decoder_factory.to_string();
        *shared
            .active_decoder_label
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = decoder_label(spec.decoder_factory);
        let Some(sink_pad) = depay.static_pad("sink") else {
            return Err("rtph264depay has no sink pad".to_string());
        };
        pad.link(&sink_pad)
            .map_err(|_| "Failed to link video pad".to_string())?;
        Ok(())
    })();
    if let Err(err) = result {
        cleanup_added_elements(pipeline, &added);
        return Err(err);
    }
    shared.metrics.watch_video(&depay);
    shared.log.write(&format!(
        "video branch active tier={} decoder={}",
        spec.tier_label, spec.decoder_factory
    ));
    Ok(())
}

/// Keeps the decoder from holding every picture until the next one arrives.
fn show_pictures_at_once(shared: &Arc<StreamShared>, depay: &gst::Element) {
    let Some(pad) = depay.static_pad("src") else {
        return;
    };
    let shared = Arc::downgrade(shared);
    let reported = AtomicBool::new(false);
    pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        let Some(gst::PadProbeData::Buffer(buffer)) = &mut info.data else {
            return gst::PadProbeReturn::Ok;
        };
        let rewritten = buffer
            .map_readable()
            .ok()
            .and_then(|picture| h264::promise_ordered_pictures(&picture));
        let Some((picture, before)) = rewritten else {
            return gst::PadProbeReturn::Ok;
        };
        let mut new = gst::Buffer::from_mut_slice(picture);
        let details = gst::BufferCopyFlags::FLAGS
            | gst::BufferCopyFlags::TIMESTAMPS
            | gst::BufferCopyFlags::META;
        let copied = new
            .get_mut()
            .is_some_and(|new| buffer.copy_into(new, details, ..).is_ok());
        if copied {
            *buffer = new;
        }
        if !reported.swap(true, Ordering::Relaxed) {
            if let Some(shared) = shared.upgrade() {
                shared.log.write(&format!("video header: {before:?}"));
            }
        }
        gst::PadProbeReturn::Ok
    });
}

fn attach_audio_branch(
    shared: &Arc<StreamShared>,
    pipeline: &gst::Pipeline,
    pad: &gst::Pad,
) -> Result<(), String> {
    // Preferred sink first, then the remaining fallbacks further down the list.
    let fallbacks = AUDIO_SINK_FACTORIES
        .iter()
        .copied()
        .skip_while(|name| *name != shared.audio_sink)
        .skip(1);
    let mut last_error = String::new();
    for sink_factory in std::iter::once(shared.audio_sink.as_str()).chain(fallbacks) {
        match try_attach_audio_sink(pipeline, pad, sink_factory) {
            Ok(game) => {
                if let Some(game) = &game {
                    call_sound::install(game, Arc::clone(&shared.call_sound));
                }
                shared
                    .voice
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .game = game;
                return Ok(());
            }
            Err(err) => {
                shared
                    .log
                    .write(&format!("audio sink failed source={sink_factory}"));
                last_error = err;
            }
        }
    }
    Err(last_error)
}

/// Swallows downstream flow errors so audio can never stop the video transport.
fn make_audio_error_guard(branch: u32) -> Option<gst::Element> {
    gst::ElementFactory::find("errorignore")?;
    let guard = make_named_element("errorignore", &format!("audio-errorignore-{branch}")).ok()?;
    if guard.find_property("convert-to").is_some() {
        guard.set_property_from_str("convert-to", "ok");
    }
    set_bool_if_present(&guard, "ignore-error", true);
    set_bool_if_present(&guard, "ignore-notlinked", true);
    set_bool_if_present(&guard, "ignore-notnegotiated", true);
    Some(guard)
}

fn try_attach_audio_sink(
    pipeline: &gst::Pipeline,
    pad: &gst::Pad,
    sink_factory: &str,
) -> Result<Option<gst::Pad>, String> {
    // Xbox may start a second audio stream, next to the one already playing.
    static NEXT_BRANCH: AtomicU32 = AtomicU32::new(0);
    let branch = NEXT_BRANCH.fetch_add(1, Ordering::Relaxed);
    let make =
        |factory: &str, name: &str| make_named_element(factory, &format!("audio-{name}-{branch}"));
    let depay = make("rtpopusdepay", "depay")?;
    let decoder = make("opusdec", "decoder")?;
    let convert = make("audioconvert", "convert")?;
    let resample = make("audioresample", "resample")?;
    let queue = make("queue", "queue")?;
    queue.set_property("max-size-time", QUEUE_MAX_SIZE_TIME_NS);
    queue.set_property_from_str("leaky", "downstream");
    let sink = make(sink_factory, "sink")?;
    set_bool_if_present(&sink, "sync", false);
    set_bool_if_present(&sink, "async", false);

    let game = queue.static_pad("sink");
    let mut elements: Vec<gst::Element> = make_audio_error_guard(branch).into_iter().collect();
    elements.extend([depay, decoder, convert, resample, queue, sink]);
    let mut added: Vec<gst::Element> = Vec::new();
    let result = (|| -> Result<(), String> {
        for element in &elements {
            pipeline
                .add(element)
                .map_err(|_| "Failed to add audio element to pipeline".to_string())?;
            added.push(element.clone());
        }
        for pair in elements.windows(2) {
            pair[0]
                .link(&pair[1])
                .map_err(|_| "Failed to link audio elements".to_string())?;
        }
        // Sink first, so it is ready before anything can push into it.
        for element in elements.iter().rev() {
            element
                .sync_state_with_parent()
                .map_err(|_| "Failed to start audio element".to_string())?;
        }
        let Some(sink_pad) = elements[0].static_pad("sink") else {
            return Err("audio chain has no sink pad".to_string());
        };
        pad.link(&sink_pad)
            .map_err(|_| "Failed to link audio pad".to_string())?;
        Ok(())
    })();
    if let Err(err) = result {
        cleanup_added_elements(pipeline, &added);
        return Err(err);
    }
    Ok(game)
}

fn voice_options(config: &AppConfig) -> VoiceOptions {
    VoiceOptions {
        device: config.microphone_device.clone(),
        cleanup: config.microphone_cleanup,
        enhance_calls: config.enhance_call_audio,
    }
}

/// Adds the audio transceiver and returns its input. It has to exist before the
/// first offer: webrtcbin never connects an input that shows up later.
fn add_audio_transceiver(webrtc: &gst::Element, caps: &gst::Caps) -> Option<gst::Pad> {
    let pad = webrtc.request_pad_simple("sink_%u");
    match &pad {
        Some(pad) => pad
            .property::<WebRTCRTPTransceiver>("transceiver")
            .set_property("codec-preferences", caps),
        None => {
            let direction = WebRTCRTPTransceiverDirection::Sendrecv;
            let _: WebRTCRTPTransceiver =
                webrtc.emit_by_name("add-transceiver", &[&direction, caps]);
        }
    }
    pad
}

/// Links what sends the voice to the connection.
fn make_voice_sender(pipeline: &gst::Pipeline, pad: &gst::Pad) -> Result<(AppSrc, u32), String> {
    let caps = gst::Caps::builder("audio/x-opus")
        .field("rate", 48_000i32)
        .field("channels", 1i32)
        .field("channel-mapping-family", 0i32)
        .build();
    let source = AppSrc::builder()
        .name("voice-source")
        .caps(&caps)
        .format(gst::Format::Time)
        .is_live(true)
        .max_buffers(25)
        .leaky_type(gstreamer_app::AppLeakyType::Downstream)
        .build();
    // Never zero, which some receivers take as "unknown".
    let ssrc = (uuid::Uuid::new_v4().as_u128() as u32).max(1);
    let pay = make_named_element("rtpopuspay", "voice-pay")?;
    pay.set_property("pt", 111u32);
    pay.set_property("ssrc", ssrc);
    let elements = [source.clone().upcast::<gst::Element>(), pay.clone()];
    let result = (|| {
        for element in &elements {
            pipeline.add(element).map_err(|_| "add")?;
        }
        source.link(&pay).map_err(|_| "link")?;
        let output = pay.static_pad("src").ok_or("no output")?;
        output.link(pad).map_err(|_| "link")?;
        for element in elements.iter().rev() {
            element.sync_state_with_parent().map_err(|_| "start")?;
        }
        Ok::<(), &str>(())
    })();
    if let Err(step) = result {
        cleanup_added_elements(pipeline, &elements);
        return Err(format!("voice sender: {step}"));
    }
    Ok((source, ssrc))
}

/// Sends the game's sound to the echo removal for as long as it lives.
struct GameTap(gst::Pad, Option<gst::PadProbeId>);

impl GameTap {
    fn new(pad: gst::Pad, target: &AppSrc) -> Option<Self> {
        target.set_caps(Some(&pad.current_caps()?));
        let target = target.clone();
        let id = pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
            if let Some(buffer) = info.buffer() {
                let mut copy = buffer.copy();
                if let Some(segment) = pad.sticky_event::<gst::event::Segment>(0) {
                    if let Some(segment) = segment.segment().downcast_ref::<gst::ClockTime>() {
                        let played = segment.to_running_time(buffer.pts());
                        copy.make_mut().set_pts(played);
                    }
                }
                let _ = target.push_buffer(copy);
            }
            gst::PadProbeReturn::Ok
        })?;
        Some(Self(pad, Some(id)))
    }
}

impl Drop for GameTap {
    fn drop(&mut self) {
        // The id is only taken here, once.
        if let Some(id) = self.1.take() {
            self.0.remove_probe(id);
        }
    }
}

/// Keeps the microphone open during one turn.
fn run_voice(shared: &Arc<StreamShared>, turn: u64) {
    let _busy = shared
        .voice_busy
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let wanted = || !shared.is_stopped() && shared.voice_turn.load(Ordering::Acquire) == turn;
    if !wanted() {
        return;
    }
    shared.emit(StreamEvent::Voice(VoiceState::Opening));
    let result = hold_microphone(shared, turn, &wanted);
    shared.call_sound.store(false, Ordering::Relaxed);
    // A turn that ends by itself leaves the microphone off.
    let ended_alone = shared
        .voice_turn
        .compare_exchange(turn, turn + 1, Ordering::AcqRel, Ordering::Acquire)
        .is_ok();
    if shared.is_stopped() {
        return;
    }
    shared.log.write("microphone closed");
    shared.emit(StreamEvent::Voice(match result {
        Err(failure) if ended_alone => VoiceState::Failed(failure),
        _ => VoiceState::Off,
    }));
}

fn hold_microphone(
    shared: &Arc<StreamShared>,
    turn: u64,
    wanted: &dyn Fn() -> bool,
) -> Result<(), VoiceFailure> {
    let pipeline = shared
        .pipeline
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .ok_or(VoiceFailure::Refused)?;
    // A local video has nobody to talk to, but shows the same controls.
    let rehearsal = cfg!(feature = "preview") && shared.target_id.starts_with("file:");
    let sender = if rehearsal {
        None
    } else {
        Some(voice_sender(shared, &pipeline).map_err(|err| {
            shared.log.write(&format!("voice not sent: {err}"));
            VoiceFailure::Refused
        })?)
    };
    let options = shared
        .voice_options
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    // Nothing leaves before Xbox knows about it, nor after turning it off.
    let open = Arc::new(AtomicBool::new(false));
    let on_packet = {
        let shared = Arc::downgrade(shared);
        let open = Arc::clone(&open);
        let source = sender.as_ref().map(|(source, _)| source.clone());
        move |buffer: gst::Buffer| {
            let on = open.load(Ordering::Acquire)
                && shared
                    .upgrade()
                    .is_some_and(|shared| shared.voice_turn.load(Ordering::Acquire) == turn);
            if let (true, Some(source)) = (on, &source) {
                let _ = source.push_buffer(buffer);
            }
        }
    };
    let microphone = Microphone::open(&options, &pipeline, Arc::new(on_packet)).map_err(|err| {
        shared.log.write(&format!("microphone failed: {err}"));
        VoiceFailure::NoMicrophone
    })?;
    let game = shared
        .voice
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .game
        .clone();
    let tap = microphone
        .game_sound()
        .and_then(|target| GameTap::new(game?, target));
    shared.log.write(&format!(
        "microphone open: cleanup={} echo={}",
        microphone.game_sound().is_some(),
        tap.is_some()
    ));
    if let Some((_, ssrc)) = &sender {
        announce_voice(shared, *ssrc, wanted)?;
    }
    open.store(true, Ordering::Release);
    let mut speaking = false;
    if wanted() {
        shared.emit(StreamEvent::Voice(VoiceState::On { speaking }));
    }
    // Headphones enter this mode because of the microphone, and take a moment.
    let calls = options.enhance_calls.then(CallModeWatch::start).flatten();
    let mut checked = Instant::now();
    let mut receipt_checked = Instant::now();
    let mut heard = false;
    while wanted() {
        if let Some((_, ssrc)) = sender
            .as_ref()
            .filter(|_| receipt_checked.elapsed() >= VOICE_RECEIPT_INTERVAL)
        {
            receipt_checked = Instant::now();
            let receipt = voice_receipt(&pipeline, *ssrc);
            shared
                .log
                .write(&format!("voice receipt: heard={heard} {receipt}"));
            heard = speaking;
        }
        if let Some(calls) = calls
            .as_ref()
            .filter(|_| checked.elapsed().as_millis() > 300)
        {
            checked = Instant::now();
            let on = calls.is_on();
            if shared.call_sound.swap(on, Ordering::Relaxed) != on {
                shared.log.write(&format!("call mode sound={on}"));
            }
        }
        match microphone.wait_for_news(Duration::from_millis(100)) {
            Some(MicrophoneNews::Speaking(now)) if now != speaking => {
                speaking = now;
                heard |= now;
                shared.emit(StreamEvent::Voice(VoiceState::On { speaking }));
            }
            Some(MicrophoneNews::Lost) => {
                shared.log.write("microphone lost");
                return Err(VoiceFailure::Unplugged);
            }
            _ => {}
        }
    }
    Ok(())
}

/// How much of the voice leaves, and how much of it Xbox says it got.
#[derive(Debug, Default, PartialEq, Eq)]
struct VoiceReceipt {
    sent: Option<u64>,
    /// Last packet, and how many never arrived.
    acknowledged: Option<(u32, i32)>,
}

impl VoiceReceipt {
    /// Adds what one source of the RTP session knows about the voice.
    fn add(&mut self, source: &gst::StructureRef, voice: u32) {
        let is = |name: &str| source.get::<bool>(name) == Ok(true);
        if is("internal") {
            if source.get::<u32>("ssrc") == Ok(voice) {
                self.sent = source.get::<u64>("packets-sent").ok();
            }
        } else if is("have-rb") && source.get::<u32>("rb-ssrc") == Ok(voice) {
            let last = source.get::<u32>("rb-exthighestseq");
            let lost = source.get::<i32>("rb-packetslost");
            self.acknowledged = last.ok().zip(lost.ok());
        }
    }
}

impl std::fmt::Display for VoiceReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.sent {
            Some(sent) => write!(f, "sent={sent}")?,
            None => write!(f, "sent=none")?,
        }
        match self.acknowledged {
            Some((last, lost)) => write!(f, " xbox: last={last} lost={lost}"),
            None => write!(f, " xbox: nothing"),
        }
    }
}

fn voice_receipt(pipeline: &gst::Pipeline, voice: u32) -> VoiceReceipt {
    let mut receipt = VoiceReceipt::default();
    let sessions = pipeline
        .iterate_recurse()
        .into_iter()
        .flatten()
        .filter(|element| {
            let factory = element.factory();
            factory.is_some_and(|factory| factory.name() == "rtpsession")
        });
    for session in sessions {
        let session = session.property::<Option<glib::Object>>("internal-session");
        let Some(stats) = session.map(|session| session.property::<gst::Structure>("stats")) else {
            continue;
        };
        let Ok(sources) = stats.get::<glib::ValueArray>("source-stats") else {
            continue;
        };
        for source in sources.iter() {
            if let Ok(source) = source.get::<gst::Structure>() {
                receipt.add(&source, voice);
            }
        }
    }
    receipt
}

fn voice_sender(
    shared: &Arc<StreamShared>,
    pipeline: &gst::Pipeline,
) -> Result<(AppSrc, u32), String> {
    let mut line = shared.voice.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(sender) = &line.sender {
        return Ok(sender.clone());
    }
    let pad = line.pad.as_ref().ok_or("no line")?;
    let sender = make_voice_sender(pipeline, pad)?;
    line.sender = Some(sender.clone());
    Ok(sender)
}

/// Tells Xbox once per connection that the audio now carries a voice. The
/// connection itself does not change, so the answer is not applied to it.
fn announce_voice(
    shared: &Arc<StreamShared>,
    ssrc: u32,
    wanted: &dyn Fn() -> bool,
) -> Result<(), VoiceFailure> {
    let offer = {
        let line = shared.voice.lock().unwrap_or_else(PoisonError::into_inner);
        if line.announced {
            return Ok(());
        }
        let track = uuid::Uuid::new_v4().to_string();
        protocol::voice_offer(&line.offer, ssrc, &track)
    };
    let path = shared
        .session_path
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let (Some(offer), Some(path)) = (offer, path) else {
        shared.log.write("voice offer not available");
        return Err(VoiceFailure::Refused);
    };
    let refused = |err: String| {
        shared.log.write(&format!(
            "voice offer failed: {}{}",
            safe_error_category(&err),
            server_error_reason(&err)
                .map(|text| format!(" reason: {text}"))
                .unwrap_or_default()
        ));
        VoiceFailure::Refused
    };
    let (mut exchange, diagnostic) = shared
        .api
        .post_voice_offer(&path, &offer)
        .map_err(refused)?;
    shared.log.write(&format!(
        "voice offer: status={} shape={}",
        diagnostic.status, diagnostic.shape
    ));
    let deadline = Instant::now() + VOICE_ANSWER_LIMIT;
    while exchange == Exchange::Pending && Instant::now() < deadline {
        if !wanted() || shared.stop_flag.wait(Duration::from_millis(250)) {
            return Ok(());
        }
        match shared.api.poll_sdp_diagnostic(&path) {
            Ok((answer, _)) => exchange = answer,
            // Xbox already took the offer; a lost answer changes nothing.
            Err(err) => {
                shared
                    .log
                    .write(&format!("voice answer: {}", safe_error_category(&err)));
                break;
            }
        }
    }
    if let Exchange::Ready(answer) = &exchange {
        shared.log.write(&format!(
            "voice answer summary: {}",
            summarize_sdp_mlines(answer)
        ));
        if protocol::refuses_audio(answer) {
            shared.log.write("voice refused by the answer");
            return Err(VoiceFailure::Refused);
        }
    } else {
        shared.log.write("voice answer pending");
    }
    shared
        .voice
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .announced = true;
    Ok(())
}

fn gamepad_buttons_mask(state: &GamepadState) -> u32 {
    let buttons = [
        state.nexus,
        state.menu,
        state.view,
        state.a,
        state.b,
        state.x,
        state.y,
        state.dpad_up,
        state.dpad_down,
        state.dpad_left,
        state.dpad_right,
        state.lb,
        state.rb,
        state.ls,
        state.rs,
    ];
    let mut mask = 0u32;
    for (index, pressed) in buttons.iter().enumerate() {
        if *pressed {
            mask |= 1u32 << index;
        }
    }
    mask
}

fn send_gamepad_packet(
    shared: &StreamShared,
    channel: &WebRTCDataChannel,
    sequence: u32,
    frames: &[GamepadState],
) -> bool {
    if channel.ready_state() != WebRTCDataChannelState::Open {
        return false;
    }
    let elapsed_ms = shared.start_instant.elapsed().as_secs_f64() * 1000.0;
    let packet = protocol::encode_gamepad_packet(sequence, elapsed_ms, frames);
    channel
        .send_data_full(Some(&glib::Bytes::from_owned(packet)))
        .is_ok()
}

const INPUT_CHANNELS_LOST_AFTER: Duration = Duration::from_secs(2);

/// Whether the input or control channel has stayed closed for too long.
fn input_channels_lost(
    input_open: bool,
    control_open: bool,
    closed_since: &mut Option<Instant>,
    now: Instant,
) -> bool {
    if input_open && control_open {
        *closed_since = None;
        return false;
    }
    let since = *closed_since.get_or_insert(now);
    now.saturating_duration_since(since) >= INPUT_CHANNELS_LOST_AFTER
}

fn channel_is_open(slot: &Mutex<Option<WebRTCDataChannel>>) -> bool {
    slot.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_some_and(|channel| channel.ready_state() == WebRTCDataChannelState::Open)
}

fn spawn_gamepad_loop(shared: &Arc<StreamShared>) {
    shared.input_loop_started.store(true, Ordering::Release);
    // Probing /dev/input is slow enough to delay the input loop.
    spawn_tracked(shared, "gamepad-rescan", move |worker| {
        worker.gamepad.watch_devices(&worker.stop_flag);
    });
    spawn_tracked(shared, "gamepad-input", move |shared_worker| {
        // Start from what was announced, so a pad plugged in since is announced too.
        let mut connected: Vec<u8> = shared_worker
            .announced_gamepads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut last_sent: Option<Vec<GamepadState>> = None;
        let mut sequence: u32 = FIRST_GAMEPAD_SEQUENCE;
        let mut last_packet: Option<Instant> = None;
        let mut send_error_logged = false;
        let mut closed_since: Option<Instant> = None;
        let mut app_menu = AppMenuCombo::default();

        while !shared_worker.is_stopped() {
            let lost = input_channels_lost(
                channel_is_open(&shared_worker.input_channel),
                channel_is_open(&shared_worker.control_channel),
                &mut closed_since,
                Instant::now(),
            );
            // A preview plays a file and has no channels to lose.
            if lost && !cfg!(feature = "preview") && !shared_worker.is_stopped() {
                shared_worker.gamepad.stop_all_rumble();
                shared_worker.fail(StreamFailure {
                    stage: ConnectStage::Channels,
                    code: "channels_closed",
                    detail: "Xbox input/control channel closed unexpectedly".to_string(),
                    retryable: true,
                });
                break;
            }
            let frames = shared_worker.gamepad.game_snapshot();
            if app_menu.step(&frames, Instant::now()) {
                shared_worker.emit(StreamEvent::AppMenu);
            }
            let current_indices: Vec<u8> = frames.iter().map(|frame| frame.index).collect();
            for &index in &current_indices {
                if !connected.contains(&index) {
                    let message = protocol::control_gamepad_changed_json(index, true);
                    let _ = send_channel_json(
                        &shared_worker,
                        &shared_worker.control_channel,
                        "control",
                        &message,
                    );
                }
            }
            for neutral in neutral_frames(&connected, &current_indices) {
                // Release everything before the host forgets the controller.
                let channel = shared_worker
                    .input_channel
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                if channel.is_some_and(|channel| {
                    send_gamepad_packet(&shared_worker, &channel, sequence, &[neutral])
                }) {
                    sequence = sequence.wrapping_add(1);
                }
                let message = protocol::control_gamepad_changed_json(neutral.index, false);
                let _ = send_channel_json(
                    &shared_worker,
                    &shared_worker.control_channel,
                    "control",
                    &message,
                );
            }
            if frames.is_empty() {
                last_sent = None;
            }
            connected = current_indices;

            let changed = last_sent.as_ref() != Some(&frames);
            let new_mask = frames
                .iter()
                .fold(0u32, |acc, frame| acc | gamepad_buttons_mask(frame));
            let last_mask = last_sent
                .as_ref()
                .map(|states| {
                    states
                        .iter()
                        .fold(0u32, |acc, frame| acc | gamepad_buttons_mask(frame))
                })
                .unwrap_or(0);
            let release_transition = (last_mask & !new_mask) != 0;
            let heartbeat_due = last_packet.is_none_or(|sent| sent.elapsed() >= GAMEPAD_HEARTBEAT);
            let mut pending = false;
            if !frames.is_empty() && (changed || heartbeat_due) {
                pending = true;
                let channel = shared_worker
                    .input_channel
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                if let Some(channel) = channel {
                    if channel.ready_state() == WebRTCDataChannelState::Open {
                        let backed_up = channel.buffered_amount() > GAMEPAD_MAX_BUFFERED_BYTES;
                        if backed_up && !release_transition {
                            // Coalesce superseded snapshots until the channel drains.
                        } else if send_gamepad_packet(&shared_worker, &channel, sequence, &frames) {
                            sequence = sequence.wrapping_add(1);
                            // The other end only confirms at once every second
                            // message, which is what the ping is timed with.
                            if !changed
                                && shared_worker.stats_enabled.load(Ordering::Relaxed)
                                && send_gamepad_packet(&shared_worker, &channel, sequence, &frames)
                            {
                                sequence = sequence.wrapping_add(1);
                            }
                            last_sent = Some(frames);
                            last_packet = Some(Instant::now());
                            pending = false;
                            send_error_logged = false;
                        } else if !send_error_logged {
                            shared_worker.log.write("gamepad input send error");
                            send_error_logged = true;
                        }
                    }
                }
            }
            // Sticks report far faster than the host needs, so movement is paced;
            // pressing a button cuts the pause short.
            if new_mask == last_mask && changed && shared_worker.stop_flag.wait(GAMEPAD_PACE) {
                break;
            }
            let timeout = if pending {
                GAMEPAD_PACE
            } else if app_menu.is_pending() {
                GAMEPAD_COMBO_CHECK
            } else {
                GAMEPAD_HEARTBEAT
            };
            shared_worker
                .gamepad
                .wait_for_game_input(&shared_worker.stop_flag, timeout);
        }
    });
}

fn monitor_pipeline(shared: &Arc<StreamShared>, pipeline: &gst::Pipeline) {
    let Some(bus) = pipeline.bus() else {
        return;
    };
    while !shared.is_stopped() {
        let Some(message) = bus.timed_pop(Some(gst::ClockTime::from_mseconds(250))) else {
            continue;
        };
        match message.view() {
            gst::MessageView::Error(_) => {
                let source_name = message
                    .src()
                    .map(|source| source.name().as_str().to_string())
                    .unwrap_or_default();
                if source_name.starts_with("audio-") || source_name.starts_with("voice-") {
                    shared.log.write(&format!(
                        "audio pipeline error isolated (source={source_name})"
                    ));
                    continue;
                }
                let source_is_video = is_video_branch_source(&source_name);
                shared
                    .log
                    .write(&format!("pipeline bus error: source={source_name}"));
                if source_is_video || shared.decoder_failed.load(Ordering::Acquire) {
                    shared.decoder_failed.store(true, Ordering::Release);
                    if source_is_video {
                        shared.note_decoder_failure();
                    }
                    shared.fail(StreamFailure {
                        stage: ConnectStage::Video,
                        code: "decoder_failed",
                        detail: "H.264 video decoder failed".to_string(),
                        retryable: true,
                    });
                } else {
                    shared.fail(StreamFailure {
                        stage: ConnectStage::Video,
                        code: "pipeline_error",
                        detail: "GStreamer pipeline error".to_string(),
                        retryable: true,
                    });
                }
                break;
            }
            gst::MessageView::Eos(_) => {
                shared.log.write("pipeline EOS");
                // A no-op when we are the ones stopping.
                shared.fail_host_disconnected();
                break;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn implicit_modifiers_never_reach_gstreamer() {
        set_nv12_modifiers(vec![DRM_MODIFIER_INVALID, 0]);
        let kept = NV12_MODIFIERS.lock().expect("modifiers").clone();
        assert_eq!(kept, [0]);
        disable_dmabuf();
    }

    #[test]
    fn input_channels_are_lost_only_after_staying_closed() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut since = None;
        assert!(!input_channels_lost(true, true, &mut since, at(0)));
        assert!(since.is_none());
        assert!(!input_channels_lost(false, true, &mut since, at(100)));
        assert!(!input_channels_lost(true, false, &mut since, at(2099)));
        assert!(input_channels_lost(true, false, &mut since, at(2100)));
        assert!(!input_channels_lost(true, true, &mut since, at(2200)));
        assert!(since.is_none());
        assert!(!input_channels_lost(false, false, &mut since, at(2300)));
        assert!(!input_channels_lost(false, false, &mut since, at(4299)));
        assert!(input_channels_lost(false, false, &mut since, at(4300)));
    }

    fn init_gst() -> bool {
        gst::init().is_ok()
    }

    #[test]
    fn check_runtime_plugins_runs_without_panic() {
        let first = check_runtime_plugins();
        let second = check_runtime_plugins();
        assert_eq!(first.webrtcbin, second.webrtcbin);
        assert_eq!(first.ice_ok, second.ice_ok);
        assert_eq!(first.dtls_ok, second.dtls_ok);
        assert_eq!(first.sctp_ok, second.sctp_ok);
        if !first.rtph264depay || !first.rtpopusdepay {
            assert!(first.missing_packages.contains(&"gst-plugins-good"));
        }
        if !first.webrtcbin {
            assert!(first.missing_packages.contains(&"gst-plugins-bad"));
        }
        if first.video_decoder.is_none() {
            assert!(first.missing_packages.contains(&"gst-plugin-va"));
        }
        assert_eq!(
            first.video_decoder.is_some(),
            !first.available_decoders.is_empty()
        );
    }

    fn complete_diagnostics() -> PluginDiagnostics {
        PluginDiagnostics {
            webrtcbin: true,
            ice_ok: true,
            dtls_ok: true,
            sctp_ok: true,
            video_decoder: Some("vah264dec".to_string()),
            rtph264depay: true,
            h264parse: true,
            rtpopusdepay: true,
            opusdec: true,
            audio_sink: Some("pipewiresink".to_string()),
            appsink: true,
            ..PluginDiagnostics::default()
        }
    }

    #[test]
    fn missing_packages_maps_each_gap_without_duplicates() {
        assert!(missing_packages(&complete_diagnostics()).is_empty());
        type Break = fn(&mut PluginDiagnostics);
        let cases: [(Break, &[&str]); 11] = [
            (|d| d.ice_ok = false, &["libnice"]),
            (|d| d.opusdec = false, &["gst-plugins-base"]),
            (|d| d.appsink = false, &["gst-plugins-base"]),
            (|d| d.rtph264depay = false, &["gst-plugins-good"]),
            (|d| d.rtpopusdepay = false, &["gst-plugins-good"]),
            (|d| d.audio_sink = None, &["gst-plugin-pipewire"]),
            (|d| d.webrtcbin = false, &["gst-plugins-bad"]),
            (|d| d.dtls_ok = false, &["gst-plugins-bad"]),
            (|d| d.sctp_ok = false, &["gst-plugins-bad"]),
            (|d| d.h264parse = false, &["gst-plugins-bad"]),
            (|d| d.video_decoder = None, &["gst-plugin-va", "gst-libav"]),
        ];
        for (apply, expected) in cases {
            let mut diagnostics = complete_diagnostics();
            apply(&mut diagnostics);
            assert_eq!(missing_packages(&diagnostics), expected);
        }
        let mut several = complete_diagnostics();
        several.opusdec = false;
        several.appsink = false;
        several.webrtcbin = false;
        several.sctp_ok = false;
        assert_eq!(
            missing_packages(&several),
            ["gst-plugins-base", "gst-plugins-bad"]
        );
    }

    #[test]
    fn connection_closed_is_a_retryable_ice_failure() {
        let failure = connection_closed_failure();
        assert_eq!(failure.code, "connection_closed");
        assert_eq!(failure.stage, ConnectStage::Ice);
        assert!(failure.retryable);
    }

    #[test]
    fn provisioning_clock_restarts_only_between_queue_and_provisioning() {
        let start = Instant::now();
        let mut clock = ProvisioningClock {
            phase_started: start,
            queued: false,
        };
        let minute = Duration::from_secs(60);
        assert_eq!(clock.elapsed(true, start), Duration::ZERO);
        assert!(is_queue_state("queued") && is_queue_state("waitingforresources"));
        assert!(!is_queue_state("provisioning"));
        // queued -> waitingforresources is the same phase.
        assert_eq!(clock.elapsed(true, start + 5 * minute), 5 * minute);
        assert_eq!(clock.elapsed(true, start + 10 * minute), 10 * minute);
        assert_eq!(clock.elapsed(false, start + 10 * minute), Duration::ZERO);
    }

    #[test]
    fn provisioning_limits_differ_for_cloud_queue_only() {
        assert_eq!(
            provisioning_limit(StreamKind::Cloud, true),
            CLOUD_QUEUE_LIMIT
        );
        assert_eq!(
            provisioning_limit(StreamKind::Cloud, false),
            PROVISION_LIMIT
        );
        assert_eq!(provisioning_limit(StreamKind::Home, true), PROVISION_LIMIT);
        assert_eq!(provisioning_limit(StreamKind::Home, false), PROVISION_LIMIT);
    }

    #[test]
    fn provisioning_message_depends_on_stream_kind() {
        assert_ne!(
            provisioning_message("readytoconnect", StreamKind::Cloud),
            provisioning_message("readytoconnect", StreamKind::Home)
        );
    }

    #[test]
    fn a_warning_is_told_apart_from_the_end_of_the_game() {
        let target = "/streaming/sessionLifetimeManagement/serverInitiatedDisconnect";
        let text = serde_json::json!({
            "type": "Message", "target": target,
            "content": "{\"reason\":\"WarningForBeingIdle\"}",
        });
        assert_eq!(transaction_target_category(&text), "disconnect");
        assert_eq!(
            disconnect_reason(&text).as_deref(),
            Some("WarningForBeingIdle")
        );
        let object = serde_json::json!({ "content": { "reason": "KickForBeingIdle" } });
        assert_eq!(
            disconnect_reason(&object).as_deref(),
            Some("KickForBeingIdle")
        );
        let odd = serde_json::json!({ "content": { "reason": "some private text" } });
        assert_eq!(disconnect_reason(&odd), None);
        assert_eq!(disconnect_reason(&serde_json::json!({})), None);
    }

    #[test]
    fn keepalive_terminal_statuses() {
        assert!(!keepalive_is_terminal(Some(401), true));
        assert!(keepalive_is_terminal(Some(401), false));
        assert!(!keepalive_is_terminal(Some(400), true));
        assert!(keepalive_is_terminal(Some(400), false));
        assert!(!keepalive_is_terminal(Some(404), true));
        assert!(keepalive_is_terminal(Some(410), false));
        assert!(!keepalive_is_terminal(Some(429), false));
        assert!(!keepalive_is_terminal(Some(503), false));
        assert!(!keepalive_is_terminal(None, false));
    }

    #[test]
    fn frozen_video_keyframe_schedule() {
        assert!(!frozen_needs_keyframe(4, 0, None));
        assert!(frozen_needs_keyframe(5, 0, None));
        assert!(!frozen_needs_keyframe(14, 1, Some(9)));
        assert!(frozen_needs_keyframe(15, 1, Some(10)));
        assert!(!frozen_needs_keyframe(60, 3, Some(30)));
    }

    #[test]
    fn video_branch_sources_are_recognized() {
        assert!(is_video_branch_source("video-postproc"));
        assert!(is_video_branch_source("video-decoder"));
        assert!(!is_video_branch_source("audio-sink"));
        assert!(!is_video_branch_source("webrtcbin0"));
        assert!(!is_video_branch_source(""));
    }

    #[test]
    fn neutral_frames_cover_removed_controllers() {
        let frames = neutral_frames(&[0, 1], &[1]);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0], GamepadState::default());
        assert_eq!(neutral_frames(&[0], &[]).len(), 1);
        assert!(neutral_frames(&[0], &[0]).is_empty());
    }

    #[test]
    fn write_final_records_after_stop() {
        let path = std::env::temp_dir().join(format!("the-box-log-test-{}", std::process::id()));
        let file = File::create(&path).expect("temp log");
        let stop_flag = Arc::new(StopFlag::new());
        stop_flag.stop();
        let log = StreamLog {
            start: Instant::now(),
            path: path.clone(),
            file: Mutex::new(Some(file)),
            stop_flag,
        };
        log.write("dropped");
        log.write_final("session deleted 10.1.2.3");
        let text = std::fs::read_to_string(&path).expect("read temp log");
        let _ = std::fs::remove_file(&path);
        assert!(!text.contains("dropped"));
        assert!(text.contains("session deleted"));
        assert!(!text.contains("10.1.2.3"));
    }

    #[test]
    fn resolution_dimensions_match_variants() {
        assert_eq!(resolution_dimensions(StreamResolution::P720), (1280, 720));
        assert_eq!(resolution_dimensions(StreamResolution::P1080), (1920, 1080));
        assert_eq!(
            resolution_dimensions(StreamResolution::P1080Hq),
            (1920, 1080)
        );
        assert_eq!(resolution_dimensions(StreamResolution::Auto), (1920, 1080));
    }

    #[test]
    fn strip_ice_prefix_handles_attribute_and_raw() {
        assert_eq!(
            strip_ice_prefix("a=candidate:1 1 udp 1 127.0.0.1 9000 typ host"),
            "candidate:1 1 udp 1 127.0.0.1 9000 typ host"
        );
        assert_eq!(
            strip_ice_prefix("candidate:1 1 udp 1 127.0.0.1 9000 typ host"),
            "candidate:1 1 udp 1 127.0.0.1 9000 typ host"
        );
        assert_eq!(
            strip_ice_prefix("  a=end-of-candidates  "),
            "end-of-candidates"
        );
        assert_eq!(strip_ice_prefix(""), "");
    }

    #[test]
    fn decoder_label_distinguishes_vaapi_and_software() {
        assert_eq!(decoder_label("vah264dec"), "vah264dec (VA-API)");
        assert_eq!(decoder_label("vaapih264dec"), "vaapih264dec (VA-API)");
        assert_eq!(decoder_label("avdec_h264"), "avdec_h264 (SW)");
        assert_eq!(decoder_label("openh264dec"), "openh264dec (SW)");
    }

    #[test]
    fn h264_caps_has_expected_payload_count_per_decoder() {
        if !init_gst() {
            return;
        }
        let vaapi_caps = h264_caps(CodecProfile::High, "vah264dec");
        assert_eq!(vaapi_caps.size(), 4);
        for index in 0..vaapi_caps.size() {
            let structure = vaapi_caps.structure(index).expect("caps structure");
            assert_eq!(
                structure.get::<String>("media").expect("media field"),
                "video"
            );
            assert_eq!(
                structure
                    .get::<String>("encoding-name")
                    .expect("encoding-name field"),
                "H264"
            );
            assert_eq!(
                structure
                    .get::<i32>("clock-rate")
                    .expect("clock-rate field"),
                90000
            );
            assert_eq!(
                structure
                    .get::<String>("packetization-mode")
                    .expect("packetization-mode field"),
                "1"
            );
            assert_eq!(
                structure
                    .get::<String>("level-asymmetry-allowed")
                    .expect("level-asymmetry-allowed field"),
                "1"
            );
            assert!(structure.get::<i32>("payload").is_ok());
            assert!(structure.get::<String>("profile-level-id").is_ok());
        }
        let openh264_caps = h264_caps(CodecProfile::High, "openh264dec");
        assert_eq!(openh264_caps.size(), 2);
    }

    #[test]
    fn extract_sdp_mids_reads_mid_order() {
        let sdp = "v=0\r\nm=video 9\r\na=mid:video0\r\nm=audio 0\r\na=mid:audio1\r\na=mid:application2\r\n";
        assert_eq!(
            extract_sdp_mids(sdp),
            vec!["video0", "audio1", "application2"]
        );
    }

    #[test]
    fn startup_coordinator_handles_all_open_order_permutations() {
        let permutations = [
            [
                StartupEvent::MessageOpen,
                StartupEvent::ControlOpen,
                StartupEvent::InputOpen,
            ],
            [
                StartupEvent::ControlOpen,
                StartupEvent::InputOpen,
                StartupEvent::MessageOpen,
            ],
            [
                StartupEvent::InputOpen,
                StartupEvent::MessageOpen,
                StartupEvent::ControlOpen,
            ],
            [
                StartupEvent::MessageOpen,
                StartupEvent::InputOpen,
                StartupEvent::ControlOpen,
            ],
            [
                StartupEvent::ControlOpen,
                StartupEvent::MessageOpen,
                StartupEvent::InputOpen,
            ],
            [
                StartupEvent::InputOpen,
                StartupEvent::ControlOpen,
                StartupEvent::MessageOpen,
            ],
        ];

        for permutation in permutations {
            for is_home in [false, true] {
                let mut coordinator = StartupCoordinator::new(is_home);
                let mut actions = Vec::new();
                for event in permutation {
                    match event {
                        StartupEvent::MessageOpen => actions.extend(coordinator.on_message_open()),
                        StartupEvent::ControlOpen => actions.extend(coordinator.on_control_open()),
                        StartupEvent::InputOpen => actions.extend(coordinator.on_input_open()),
                        StartupEvent::HandshakeAck => {
                            actions.extend(coordinator.on_handshake_ack())
                        }
                    }
                }
                assert!(!actions.contains(&StartupAction::SendControlAuth));
                assert!(!actions.contains(&StartupAction::SendInputMetadata));
                actions.extend(coordinator.on_handshake_ack());
                assert!(actions.contains(&StartupAction::SendControlAuth));
                assert!(actions.contains(&StartupAction::SendInputMetadata));
                assert!(actions.contains(&StartupAction::StartGamepadLoop));

                let expected_handshake_position = actions
                    .iter()
                    .position(|action| *action == StartupAction::SendHandshake);
                assert!(expected_handshake_position.is_some());
                let auth_position = actions
                    .iter()
                    .position(|action| *action == StartupAction::SendControlAuth);
                assert!(auth_position.is_some());
                let metadata_position = actions
                    .iter()
                    .position(|action| *action == StartupAction::SendInputMetadata);
                assert!(metadata_position.is_some());
                if let Some(handshake) = expected_handshake_position {
                    assert!(handshake < auth_position.unwrap());
                    assert!(auth_position.unwrap() < metadata_position.unwrap());
                }
                if is_home {
                    let preference_position = actions
                        .iter()
                        .position(|action| *action == StartupAction::SendControlVideoPreference);
                    let resolution_position = actions
                        .iter()
                        .position(|action| *action == StartupAction::SendControlResolutionUpdate);
                    assert!(preference_position.is_some());
                    assert!(resolution_position.is_some());
                    assert!(auth_position.unwrap() < preference_position.unwrap());
                    assert!(preference_position.unwrap() < resolution_position.unwrap());
                    assert!(resolution_position.unwrap() < metadata_position.unwrap());
                } else {
                    assert!(!actions.contains(&StartupAction::SendControlVideoPreference));
                    assert!(!actions.contains(&StartupAction::SendControlResolutionUpdate));
                }
            }
        }
    }

    #[test]
    fn startup_coordinator_waits_for_each_step() {
        let mut coordinator = StartupCoordinator::new(false);
        assert!(coordinator.on_control_open().is_empty());
        assert!(coordinator.on_input_open().is_empty());
        assert_eq!(
            coordinator.on_message_open(),
            vec![StartupAction::SendHandshake]
        );
        assert!(coordinator.on_input_open().is_empty());
        assert!(coordinator.on_control_open().is_empty());
        let actions = coordinator.on_handshake_ack();
        assert_eq!(
            actions,
            vec![
                StartupAction::SendControlAuth,
                StartupAction::SendInputMetadata,
                StartupAction::AnnounceConnectedGamepads,
                StartupAction::StartGamepadLoop,
            ]
        );
        assert!(coordinator.on_handshake_ack().is_empty());
    }

    #[test]
    fn wait_promise_expires_cleanly_and_respects_stop_flag() {
        if !init_gst() {
            return;
        }
        let stop_flag = StopFlag::new();
        let promise = gst::Promise::new();
        let started = Instant::now();
        let timed_out = wait_promise(&promise, &stop_flag, Duration::from_millis(80));
        assert!(timed_out.is_err());
        assert!(started.elapsed() < Duration::from_secs(2));

        let stop_flag = StopFlag::new();
        stop_flag.stop();
        let stopped_promise = gst::Promise::new();
        let started = Instant::now();
        let cancelled = wait_promise(&stopped_promise, &stop_flag, Duration::from_secs(5));
        assert!(cancelled.is_err());
        assert!(started.elapsed() < Duration::from_secs(1));

        let replied_promise = gst::Promise::new();
        replied_promise.reply(None);
        let stop_flag = StopFlag::new();
        assert!(wait_promise(&replied_promise, &stop_flag, Duration::from_secs(1)).is_ok());
    }

    #[test]
    fn bgra_layout_rejects_short_or_inconsistent_planes() {
        assert!(bgra_layout_is_valid(16, 2, 2, 8));
        // Padded rows; the last one may omit its padding.
        assert!(bgra_layout_is_valid(20, 2, 2, 12));
        assert!(!bgra_layout_is_valid(19, 2, 2, 12));
        assert!(!bgra_layout_is_valid(15, 2, 2, 8));
        assert!(!bgra_layout_is_valid(16, 2, 2, -8));
        assert!(!bgra_layout_is_valid(16, 2, 2, 4));
        assert!(!bgra_layout_is_valid(16, 0, 2, 8));
    }

    #[test]
    fn queue_survives_short_outages_and_backs_off() {
        assert!(state_errors_tolerated(Duration::from_secs(119), true));
        assert!(!state_errors_tolerated(Duration::from_secs(120), true));
        assert!(!state_errors_tolerated(Duration::from_secs(20), false));
        let waits = |status| [1, 2, 3, 4, 9].map(|n| state_error_backoff(status, n).as_secs());
        assert_eq!(waits(None), [1, 2, 4, 8, 8]);
        assert_eq!(waits(Some(429)), [5, 5, 5, 8, 8]);
        assert!(state_poll_interval(true) > state_poll_interval(false));
    }

    #[test]
    fn server_error_reason_keeps_only_what_xbox_said() {
        assert_eq!(
            server_error_reason("Start session failed (HTTP 400): Title not available"),
            Some("Title not available")
        );
        assert_eq!(
            server_error_reason("Start session failed with HTTP 400"),
            None
        );
    }

    #[test]
    fn the_log_keeps_the_field_names_of_an_answer_without_session() {
        let error = "Start session failed (HTTP 202): no session in the answer, only [queue sessionId state token transferUri]";
        assert_eq!(safe_error_category(error), "http_202");
        let reason = server_error_reason(error).unwrap();
        assert_eq!(sanitize_log_line(reason), reason);
    }

    #[test]
    fn sanitize_log_line_strips_tokens_uuids_ips_and_ice_credentials() {
        let line = "conn token=supersecret Authorization: Bearer abcdefghijklmnopqrstuvwx ice-ufrag:abcd1234 ice-pwd:efgh5678 uuid=123e4567-e89b-12d3-a456-426614174000 ip=192.168.1.100 v6=2001:db8::1 target=/v5/sessions/cloud/abc status=200 shape=empty body_bytes=42";
        let cleaned = sanitize_log_line(line);
        for secret in [
            "supersecret",
            "abcdefghijklmnopqrstuvwx",
            "abcd1234",
            "efgh5678",
            "123e4567-e89b-12d3-a456-426614174000",
            "192.168.1.100",
            "2001:db8::1",
            "/v5/sessions/cloud/abc",
        ] {
            assert!(!cleaned.contains(secret), "leaked {secret}: {cleaned}");
        }
        assert!(cleaned.contains("status=200"));
        assert!(cleaned.contains("shape=empty"));
        assert!(cleaned.contains("body_bytes=42"));
        assert!(cleaned.contains("<redacted>"));
    }

    #[test]
    fn ice_credential_pair_counter_counts_unique_pairs() {
        let same_pairs = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=ice-ufrag:same\r\na=ice-pwd:secret1\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=ice-ufrag:same\r\na=ice-pwd:secret1\r\n";
        assert_eq!(count_ice_credential_pairs(same_pairs), 1);
        let different_pairs = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=ice-ufrag:one\r\na=ice-pwd:secret1\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=ice-ufrag:two\r\na=ice-pwd:secret2\r\n";
        assert_eq!(count_ice_credential_pairs(different_pairs), 2);
        let logged = format!(
            "local offer ice credential pairs: {}",
            count_ice_credential_pairs(different_pairs)
        );
        assert!(!logged.contains("secret1"));
        assert!(!logged.contains("secret2"));
        assert!(!logged.contains("one"));
        assert!(!logged.contains("two"));
    }

    #[test]
    fn resolve_remote_mline_prefers_valid_mid_and_index() {
        let mut map = HashMap::new();
        map.insert("audio0".to_string(), 0u32);
        map.insert("video1".to_string(), 1u32);
        let matching = IceCandidatePayload {
            candidate: "candidate:1".to_string(),
            sdp_mid: Some("video1".to_string()),
            sdp_m_line_index: Some(1),
        };
        assert_eq!(resolve_remote_mline(&matching, &map, 2, false), Some(1));
        let mid_only = IceCandidatePayload {
            candidate: "candidate:2".to_string(),
            sdp_mid: Some("audio0".to_string()),
            sdp_m_line_index: None,
        };
        assert_eq!(resolve_remote_mline(&mid_only, &map, 2, false), Some(0));
        let index_only = IceCandidatePayload {
            candidate: "candidate:3".to_string(),
            sdp_mid: Some("unknown".to_string()),
            sdp_m_line_index: Some(1),
        };
        assert_eq!(resolve_remote_mline(&index_only, &map, 2, false), Some(1));
        let no_hints = IceCandidatePayload {
            candidate: "candidate:4".to_string(),
            sdp_mid: None,
            sdp_m_line_index: None,
        };
        assert_eq!(resolve_remote_mline(&no_hints, &map, 2, false), None);
        assert_eq!(resolve_remote_mline(&no_hints, &map, 2, true), Some(0));
    }

    #[test]
    fn bundled_candidates_always_use_owner_mline() {
        let map = HashMap::from([("video1".to_string(), 1u32)]);
        let candidate = IceCandidatePayload {
            candidate: "candidate:1".to_string(),
            sdp_mid: Some("video1".to_string()),
            sdp_m_line_index: Some(1),
        };
        assert_eq!(resolve_remote_mline(&candidate, &map, 2, true), Some(0));
    }

    #[test]
    fn mid_wins_over_conflicting_index() {
        let map = HashMap::from([("video1".to_string(), 1u32)]);
        let candidate = IceCandidatePayload {
            candidate: "candidate:1".to_string(),
            sdp_mid: Some("video1".to_string()),
            sdp_m_line_index: Some(0),
        };
        assert_eq!(resolve_remote_mline(&candidate, &map, 2, false), Some(1));
    }

    #[test]
    fn ice_error_action_matrix() {
        use IceErrorAction::{Fail, Ignore, Retry};
        assert_eq!(ice_error_action(true, 1, false, false), Retry);
        assert_eq!(ice_error_action(true, 2, false, false), Retry);
        assert_eq!(ice_error_action(true, 3, false, false), Fail);
        assert_eq!(ice_error_action(false, 1, false, false), Fail);
        assert_eq!(ice_error_action(false, 9, true, false), Ignore);
        assert_eq!(ice_error_action(false, 9, false, true), Ignore);
    }

    #[test]
    fn stall_action_thresholds() {
        use StallAction::{Fail, None, Reconnecting, RequestKeyframe};
        assert_eq!(stall_action(2, true), None);
        assert_eq!(stall_action(3, true), RequestKeyframe);
        assert_eq!(stall_action(6, false), Reconnecting);
        assert_eq!(stall_action(15, true), Reconnecting);
        assert_eq!(stall_action(15, false), Fail);
        assert_eq!(stall_action(30, true), Fail);
    }

    #[test]
    fn disconnect_target_requires_suffix() {
        let classify = |target| classify_transaction_target(Some(target));
        assert_eq!(classify("/streaming/session/disconnect"), "disconnect");
        assert_ne!(
            classify("/streaming/properties/disconnectreason"),
            "disconnect"
        );
    }

    #[test]
    fn first_gamepad_sequence_follows_metadata() {
        assert_eq!(FIRST_GAMEPAD_SEQUENCE, CLIENT_METADATA_SEQUENCE + 1);
        assert_eq!(FIRST_GAMEPAD_SEQUENCE, 1);
    }

    #[test]
    fn interval_loss_uses_deltas() {
        assert_eq!(interval_loss_pct((100, 50), (190, 60)), Some(10.0));
        assert_eq!(interval_loss_pct((100, 50), (100, 50)), Option::None);
    }

    #[test]
    fn diagnostic_codes_are_not_redacted() {
        let line = "stream failure stage=Sdp code=set_remote_description_failed retryable=true";
        assert_eq!(sanitize_log_line(line), line);
        let pairs = "(source=pipewiresink-fallback-element) tier=vaapi_vapostproc_fallback,";
        assert_eq!(sanitize_log_line(pairs), pairs);
    }

    #[test]
    fn lowercase_secret_without_safe_key_is_redacted() {
        let secret = "abcdefghijklmnopqrstuvwxyzabcd";
        for line in [
            format!("value {secret}"),
            format!("other={secret}"),
            format!("Bearer code={secret}"),
            "code=123e4567-e89b-12d3-a456-426614174000".to_string(),
        ] {
            let cleaned = sanitize_log_line(&line);
            assert!(cleaned.contains("<redacted>"), "not redacted: {cleaned}");
            assert!(!cleaned.contains(secret), "leaked: {cleaned}");
        }
    }

    /// The input of the voice is reserved when connecting and used much later.
    #[test]
    fn a_voice_turned_on_later_reaches_the_other_side() {
        if !init_gst() || gst::ElementFactory::find("webrtcbin").is_none() {
            return;
        }
        let stop = StopFlag::new();
        let side = || {
            let pipeline = gst::Pipeline::new();
            let webrtc = gst::ElementFactory::make("webrtcbin").build().unwrap();
            pipeline.add(&webrtc).unwrap();
            (pipeline, webrtc)
        };
        let (here, player) = side();
        let (there, xbox) = side();
        let caps = gst::Caps::builder("application/x-rtp")
            .field("media", "audio")
            .field("encoding-name", "OPUS")
            .field("payload", 111i32)
            .field("clock-rate", 48000i32)
            .field("encoding-params", "2")
            .build();
        let pad = add_audio_transceiver(&player, &caps).unwrap();
        for (from, to) in [(&player, &xbox), (&xbox, &player)] {
            let to = to.downgrade();
            from.connect("on-ice-candidate", false, move |values| {
                let line = values[1].get::<u32>().unwrap();
                let candidate = values[2].get::<String>().unwrap();
                if let Some(to) = to.upgrade() {
                    to.emit_by_name::<()>("add-ice-candidate", &[&line, &candidate]);
                }
                None
            });
        }
        let (heard, voice) = mpsc::channel();
        let there_weak = there.downgrade();
        xbox.connect_pad_added(move |_, pad| {
            let heard = heard.clone();
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                let _ = heard.send(());
                gst::PadProbeReturn::Ok
            });
            if let Some(there) = there_weak.upgrade() {
                let sink = gst::ElementFactory::make("fakesink")
                    .property("async", false)
                    .build()
                    .unwrap();
                there.add(&sink).unwrap();
                sink.sync_state_with_parent().unwrap();
                pad.link(&sink.static_pad("sink").unwrap()).unwrap();
            }
        });
        here.set_state(gst::State::Playing).unwrap();
        there.set_state(gst::State::Playing).unwrap();
        let ask = |side: &gst::Element, what: &str| {
            let promise = gst::Promise::new();
            let signal = format!("create-{what}");
            let none = None::<gst::Structure>;
            side.emit_by_name::<()>(&signal, &[&none, &Some(promise.clone())]);
            finish_promise(&promise, &stop, Duration::from_secs(5), what).unwrap();
            let reply = promise.get_reply().unwrap();
            reply.get::<WebRTCSessionDescription>(what).unwrap()
        };
        let set = |side: &gst::Element, which: &str, text: &WebRTCSessionDescription| {
            let promise = gst::Promise::new();
            let signal = format!("set-{which}-description");
            side.emit_by_name::<()>(&signal, &[text, &Some(promise.clone())]);
            finish_promise(&promise, &stop, Duration::from_secs(5), which).unwrap();
        };
        let offer = ask(&player, "offer");
        let text = offer.sdp().as_text().unwrap();
        assert_eq!(text.matches("m=audio").count(), 1, "{text}");
        assert!(text.contains("a=sendrecv") && !text.contains("a=ssrc"));
        set(&player, "local", &offer);
        set(&xbox, "remote", &offer);
        let answer = ask(&xbox, "answer");
        set(&xbox, "local", &answer);
        set(&player, "remote", &answer);

        let (source, _ssrc) = make_voice_sender(&here, &pad).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut arrived = false;
        while !arrived && Instant::now() < deadline {
            // One 20 ms packet of silence.
            let mut packet = gst::Buffer::from_slice([0xF8u8, 0xFF, 0xFE]);
            packet
                .make_mut()
                .set_pts(here.current_running_time().unwrap_or_default());
            let _ = source.push_buffer(packet);
            arrived = voice.recv_timeout(Duration::from_millis(20)).is_ok();
        }
        for pipeline in [&here, &there] {
            pipeline.set_state(gst::State::Null).unwrap();
        }
        assert!(arrived);
    }

    #[test]
    fn webrtcbin_creates_all_four_data_channels_in_ready_state() {
        if !init_gst() || gst::ElementFactory::find("webrtcbin").is_none() {
            return;
        }
        for bundle_policy in [WebRTCBundlePolicy::MaxCompat, WebRTCBundlePolicy::MaxBundle] {
            let pipeline = gst::Pipeline::new();
            let webrtc = gst::ElementFactory::make("webrtcbin")
                .name("webrtcbin-test")
                .property("bundle-policy", bundle_policy)
                .build()
                .expect("webrtcbin should build");
            pipeline.add(&webrtc).expect("webrtcbin should add");

            let audio_caps = gst::Caps::builder("application/x-rtp")
                .field("media", "audio")
                .field("encoding-name", "OPUS")
                .field("payload", 111i32)
                .field("clock-rate", 48000i32)
                .field("encoding-params", "2")
                .build();
            let _: WebRTCRTPTransceiver = webrtc.emit_by_name(
                "add-transceiver",
                &[&WebRTCRTPTransceiverDirection::Sendrecv, &audio_caps],
            );
            let video_caps = h264_caps(CodecProfile::High, "vah264dec");
            let _: WebRTCRTPTransceiver = webrtc.emit_by_name(
                "add-transceiver",
                &[&WebRTCRTPTransceiverDirection::Recvonly, &video_caps],
            );

            pipeline
                .set_state(gst::State::Ready)
                .expect("pipeline should reach Ready");
            let (res, state, _) = pipeline.state(Some(gst::ClockTime::from_seconds(2)));
            assert!(res.is_ok() && state >= gst::State::Ready);

            for (label, protocol_id) in [
                ("chat", "chatV1"),
                ("control", "controlV1"),
                ("input", "1.0"),
                ("message", "messageV1"),
            ] {
                let channel = create_data_channel(&webrtc, label, protocol_id);
                assert!(channel.is_ok(), "data channel '{label}' should be created");
            }

            let _ = pipeline.set_state(gst::State::Null);
        }
    }

    #[test]
    fn a_receipt_only_counts_the_voice() {
        gst::init().unwrap();
        let ours = |ssrc: u32| {
            gst::Structure::builder("s")
                .field("internal", true)
                .field("ssrc", ssrc)
                .field("packets-sent", 250u64)
                .build()
        };
        let xbox = |ssrc: u32, reported: bool| {
            gst::Structure::builder("s")
                .field("internal", false)
                .field("have-rb", reported)
                .field("rb-ssrc", ssrc)
                .field("rb-exthighestseq", 900u32)
                .field("rb-packetslost", 3i32)
                .build()
        };
        let mut receipt = VoiceReceipt::default();
        for source in [ours(8), xbox(8, true), xbox(7, false)] {
            receipt.add(&source, 7);
        }
        assert_eq!(receipt, VoiceReceipt::default());
        assert_eq!(receipt.to_string(), "sent=none xbox: nothing");
        receipt.add(&ours(7), 7);
        receipt.add(&xbox(7, true), 7);
        assert_eq!(receipt.to_string(), "sent=250 xbox: last=900 lost=3");
    }
}
