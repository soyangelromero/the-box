//! Xbox WebRTC DataChannel binary input/control/message protocol and SDP helpers.
//!
//! Public API is consumed by `media.rs` / `ui.rs` in Wave 2.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};

use serde_json::Value;
use uuid::Uuid;

use crate::config::CodecProfile;
use crate::types::{GamepadState, OfferMode, TextRequest, VibrationFrame};

/// Xbox WebRTC input report type flags.
pub mod report_types {
    pub const NONE: u16 = 0;
    pub const METADATA: u16 = 1;
    pub const GAMEPAD: u16 = 2;
    pub const POINTER: u16 = 4;
    pub const CLIENT_METADATA: u16 = 8;
    pub const SERVER_METADATA: u16 = 16;
    pub const MOUSE: u16 = 32;
    pub const KEYBOARD: u16 = 64;
    pub const VIBRATION: u16 = 128;
}

/// Size in bytes of the common input packet header.
const HEADER_LEN: usize = 14;

/// Size in bytes of a single serialized gamepad frame (excluding report header/count).
const GAMEPAD_FRAME_LEN: usize = 23;

/// Writes the 14-byte little-endian report header.
fn write_header(out: &mut Vec<u8>, report_type: u16, sequence: u32, timestamp_ms: f64) {
    out.extend_from_slice(&report_type.to_le_bytes());
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&timestamp_ms.to_le_bytes());
}

/// Encodes a client metadata report (15 bytes exact).
pub fn encode_client_metadata(sequence: u32, timestamp_ms: f64, max_touchpoints: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + 1);
    write_header(
        &mut out,
        report_types::CLIENT_METADATA,
        sequence,
        timestamp_ms,
    );
    out.push(max_touchpoints);
    out
}

/// Computes the 16-bit Xbox gamepad button mask.
fn button_mask(frame: &GamepadState) -> u16 {
    let mut mask = 0u16;

    if frame.nexus {
        mask |= 2;
    }
    if frame.menu {
        mask |= 4;
    }
    if frame.view {
        mask |= 8;
    }
    if frame.a {
        mask |= 16;
    }
    if frame.b {
        mask |= 32;
    }
    if frame.x {
        mask |= 64;
    }
    if frame.y {
        mask |= 128;
    }
    if frame.dpad_up {
        mask |= 256;
    }
    if frame.dpad_down {
        mask |= 512;
    }
    if frame.dpad_left {
        mask |= 1024;
    }
    if frame.dpad_right {
        mask |= 2048;
    }
    if frame.lb {
        mask |= 4096;
    }
    if frame.rb {
        mask |= 8192;
    }
    if frame.ls {
        mask |= 16384;
    }
    if frame.rs {
        mask |= 32768;
    }

    mask
}

/// Encodes one or more gamepad frames into a single input report.
///
/// Wire layout: 14-byte header + 1-byte frame count + `23 * frames.len()` bytes.
pub fn encode_gamepad_packet(sequence: u32, timestamp_ms: f64, frames: &[GamepadState]) -> Vec<u8> {
    let count = frames.len().min(u8::MAX as usize);
    let mut out = Vec::with_capacity(HEADER_LEN + 1 + GAMEPAD_FRAME_LEN * count);

    write_header(&mut out, report_types::GAMEPAD, sequence, timestamp_ms);
    out.push(count as u8);

    for frame in &frames[..count] {
        out.push(frame.index);
        out.extend_from_slice(&button_mask(frame).to_le_bytes());
        out.extend_from_slice(&normalize_axis(frame.lx).to_le_bytes());
        // GamepadState Y axes are already up-positive; serialize them directly.
        out.extend_from_slice(&normalize_axis(frame.ly).to_le_bytes());
        out.extend_from_slice(&normalize_axis(frame.rx).to_le_bytes());
        out.extend_from_slice(&normalize_axis(frame.ry).to_le_bytes());
        out.extend_from_slice(&normalize_trigger(frame.lt).to_le_bytes());
        out.extend_from_slice(&normalize_trigger(frame.rt).to_le_bytes());
        // PhysicalPhysicality is little-endian; VirtualPhysicality is big-endian on the wire.
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&1u32.to_be_bytes());
    }

    out
}

/// Normalizes a thumbstick axis from `-1.0..=1.0` to an `i16` in `-32767..=32767`.
pub fn normalize_axis(value: f32) -> i16 {
    if value.is_nan() {
        return 0;
    }
    let clamped = value.clamp(-1.0, 1.0);
    let scaled = (clamped * 32767.0).round().clamp(-32767.0, 32767.0);
    scaled as i16
}

/// Normalizes a trigger from `0.0..=1.0` to a `u16` in `0..=65535`.
pub fn normalize_trigger(value: f32) -> u16 {
    if value.is_nan() {
        return 0;
    }
    let clamped = value.clamp(0.0, 1.0);
    let scaled = (clamped * 65535.0).round().clamp(0.0, 65535.0);
    scaled as u16
}

/// Decoded server-to-client input channel event.
#[derive(Debug, Clone, PartialEq)]
pub enum ServerInputEvent {
    Vibration(VibrationFrame),
    ServerMetadata { width: u32, height: u32 },
}

/// Parses an incoming server input report (vibration command or video metadata).
pub fn parse_server_input_packet(data: &[u8]) -> Option<ServerInputEvent> {
    if data.len() >= 13 && data[0] == report_types::VIBRATION as u8 {
        let frame = VibrationFrame {
            gamepad_index: data[3],
            left_motor_percent: f32::from(data[4]) / 100.0,
            right_motor_percent: f32::from(data[5]) / 100.0,
            left_trigger_motor_percent: f32::from(data[6]) / 100.0,
            right_trigger_motor_percent: f32::from(data[7]) / 100.0,
            duration_ms: u16::from_le_bytes([data[8], data[9]]),
            delay_ms: u16::from_le_bytes([data[10], data[11]]),
            repeat: data[12],
        };
        return Some(ServerInputEvent::Vibration(frame));
    }

    if data.len() >= 10 && data[0] == report_types::SERVER_METADATA as u8 {
        let height = u32::from_le_bytes([data[2], data[3], data[4], data[5]]);
        let width = u32::from_le_bytes([data[6], data[7], data[8], data[9]]);
        return Some(ServerInputEvent::ServerMetadata { width, height });
    }

    None
}

/// Returns `value` as a JSON-escaped quoted string.
fn json_string(value: &str) -> String {
    Value::String(value.to_owned()).to_string()
}

/// Wraps a JSON content string in the message-channel envelope.
fn message_envelope(content: &str, target: &str) -> String {
    let id = Uuid::new_v4().to_string();
    format!(
        "{{\"type\":\"Message\",\"content\":{},\"id\":{},\"target\":{},\"cv\":\"\"}}",
        json_string(content),
        json_string(&id),
        json_string(target)
    )
}

/// Control channel authorization request.
pub fn control_auth_json() -> String {
    r#"{"message":"authorizationRequest","accessKey":"4BDB3609-C1F1-4195-9B37-FEFF45DA8B8E"}"#
        .to_string()
}

/// Control channel notification that a gamepad was added or removed.
pub fn control_gamepad_changed_json(index: u8, was_added: bool) -> String {
    format!("{{\"message\":\"gamepadChanged\",\"gamepadIndex\":{index},\"wasAdded\":{was_added}}}")
}

/// Control channel keyframe request.
pub fn control_keyframe_request_json(ifr_requested: bool) -> String {
    format!("{{\"message\":\"videoKeyframeRequested\",\"ifrRequested\":{ifr_requested}}}")
}

/// Control channel Remote Play video preference request.
pub fn control_video_preference_json(width: u32, height: u32, max_fps: u32) -> String {
    format!(
        "{{\"message\":\"VideoPreference\",\"type\":\"VideoPreference\",\"dimensions\":{{\"width\":{width},\"height\":{height}}},\"resolution\":{{\"width\":{width},\"height\":{height}}},\"maxFPS\":{max_fps}}}"
    )
}

/// Control channel Remote Play resolution update request.
pub fn control_resolution_update_json(height: u32) -> String {
    format!("{{\"message\":\"userRequestedResolutionUpdate\",\"resolutionAlias\":\"{height}\"}}")
}

/// Message channel handshake.
pub fn message_handshake_json() -> String {
    let id = Uuid::new_v4().to_string();
    format!(
        "{{\"type\":\"Handshake\",\"version\":\"messageV1\",\"id\":{},\"cv\":\"0\"}}",
        json_string(&id)
    )
}

/// Message channel initial configuration messages sent after the handshake.
/// With `type_on_computer`, Xbox asks the app for texts instead of showing its
/// own keyboard.
pub fn message_startup_configs(width: u32, height: u32, type_on_computer: bool) -> Vec<String> {
    let system_uis = if type_on_computer { "10" } else { "" };
    let system_ui = message_envelope(
        &format!("{{\"version\":[0,2,0],\"systemUis\":[{system_uis}]}}"),
        "/streaming/systemUi/configuration",
    );

    let install_id = Uuid::new_v4().to_string();
    let client_install = message_envelope(
        &format!("{{\"clientAppInstallId\":\"{install_id}\"}}"),
        "/streaming/properties/clientappinstallidchanged",
    );

    let orientation = message_envelope(
        r#"{"orientation":0}"#,
        "/streaming/characteristics/orientationchanged",
    );

    let touch_input = message_envelope(
        r#"{"touchInputEnabled":false}"#,
        "/streaming/characteristics/touchinputenabledchanged",
    );

    let device_capabilities =
        message_envelope("{}", "/streaming/characteristics/clientdevicecapabilities");

    let dimensions = message_envelope(
        &format!(
            "{{\"horizontal\":{width},\"vertical\":{height},\"preferredWidth\":{width},\"preferredHeight\":{height},\"safeAreaLeft\":0,\"safeAreaTop\":0,\"safeAreaRight\":{width},\"safeAreaBottom\":{height},\"supportsCustomResolution\":true}}"
        ),
        "/streaming/characteristics/dimensionschanged",
    );

    vec![
        system_ui,
        client_install,
        orientation,
        touch_input,
        device_capabilities,
        dimensions,
    ]
}

/// Message channel transaction completion response.
pub fn message_transaction_complete_json(id: &str, result: i32) -> String {
    let content = format!("{{\"Result\":{result}}}");
    format!(
        "{{\"type\":\"TransactionComplete\",\"content\":{},\"id\":{},\"cv\":\"\"}}",
        json_string(&content),
        json_string(id)
    )
}

/// Reads the request that opens a keyboard, or `None` for any other message.
pub fn text_request(message: &Value) -> Option<TextRequest> {
    let target = message.get("target")?.as_str()?;
    if !target.eq_ignore_ascii_case("/streaming/systemUi/messages/ShowVirtualKeyboard") {
        return None;
    }
    let id = message.get("id")?.as_str().filter(|id| !id.is_empty())?;
    let content = match message.get("content") {
        Some(Value::String(text)) => serde_json::from_str(text).unwrap_or_default(),
        Some(content) => content.clone(),
        None => Value::Null,
    };
    let text = |name: &str| {
        let text = content.get(name).and_then(Value::as_str);
        text.unwrap_or_default().trim().to_string()
    };
    Some(TextRequest {
        id: id.to_string(),
        title: text("TitleText"),
        description: text("DescriptionText"),
        text: content
            .get("DefaultText")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        max_length: content
            .get("MaxLength")
            .and_then(Value::as_u64)
            .and_then(|max| usize::try_from(max).ok())
            .unwrap_or(0),
    })
}

/// Answers a [`TextRequest`]; no text means that the player gave up.
pub fn text_answer_json(id: &str, text: Option<&str>) -> String {
    let content = serde_json::json!({
        "Result": i32::from(text.is_none()),
        "Text": text.unwrap_or_default(),
    });
    serde_json::json!({
        "type": "TransactionComplete",
        "content": content.to_string(),
        "id": id,
        "cv": "",
    })
    .to_string()
}

/// Returns the H.264 payload-type/profile-level-id pairs advertised in SDP offers.
pub fn h264_profiles(profile: CodecProfile, decoder: &str) -> Vec<(i32, &'static str)> {
    if decoder == "openh264dec" {
        return vec![(97, "42e01f"), (98, "42001f")];
    }
    match profile {
        CodecProfile::Default => vec![
            (96, "4d0032"),
            (97, "42e01f"),
            (98, "42001f"),
            (99, "640028"),
        ],
        CodecProfile::High => vec![
            (99, "640028"),
            (96, "4d0032"),
            (97, "42e01f"),
            (98, "42001f"),
        ],
        CodecProfile::Low => vec![
            (97, "42e01f"),
            (98, "42001f"),
            (96, "4d0032"),
            (99, "640028"),
        ],
    }
}

/// Extracts the trimmed `a=mid:` value of every `m=` section, in order.
///
/// Returns `None` for sections without a non-empty MID and rejects duplicate
/// non-empty MIDs across sections.
pub fn extract_media_mids(sdp: &str) -> Result<Vec<Option<String>>, String> {
    let normalized = sdp.replace("\r\n", "\n").replace('\r', "\n");
    let mut mids: Vec<Option<String>> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut in_media = false;

    for raw_line in normalized.split('\n') {
        let line = raw_line.trim();
        if line.starts_with("m=") {
            mids.push(None);
            in_media = true;
        } else if in_media {
            if let Some(rest) = line.strip_prefix("a=mid:") {
                let mid = rest.trim();
                if !mid.is_empty() {
                    let current = mids.last_mut().expect("m= section exists");
                    if current.is_none() {
                        if !seen.insert(mid.to_string()) {
                            return Err(format!("duplicate media mid: {mid}"));
                        }
                        *current = Some(mid.to_string());
                    }
                }
            }
        }
    }

    Ok(mids)
}

/// Splits normalized SDP lines into the session header and ordered `m=` sections.
fn split_sdp_sections(lines: Vec<String>) -> (Vec<String>, Vec<Vec<String>>) {
    let mut header = Vec::new();
    let mut sections: Vec<Vec<String>> = Vec::new();
    for line in lines {
        if line.starts_with("m=") {
            sections.push(vec![line]);
        } else if let Some(section) = sections.last_mut() {
            section.push(line);
        } else {
            header.push(line);
        }
    }
    (header, sections)
}

/// Returns the `m=` line of a media section.
fn section_media_line(section: &[String]) -> Option<&str> {
    section
        .first()
        .map(String::as_str)
        .filter(|line| line.starts_with("m="))
}

/// Returns the media token (`m=audio`, `m=video`, ...) of a media section.
fn section_media(section: &[String]) -> Option<&str> {
    section_media_line(section)?.split_whitespace().next()
}

/// Returns the parsed port of a media section.
fn section_port(section: &[String]) -> Option<u32> {
    section_media_line(section)?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

/// Rewrites the port token of a section's `m=` line.
fn rewrite_section_port(section: &mut [String], port: u32) {
    let Some(first) = section.first_mut() else {
        return;
    };
    let tokens: Vec<String> = first.split_whitespace().map(str::to_string).collect();
    if tokens.len() < 2 {
        return;
    }
    let mut rebuilt = String::new();
    rebuilt.push_str(&tokens[0]);
    rebuilt.push(' ');
    rebuilt.push_str(&port.to_string());
    for token in &tokens[2..] {
        rebuilt.push(' ');
        rebuilt.push_str(token);
    }
    *first = rebuilt;
}

/// Returns the trimmed non-empty `a=mid:` of a media section.
fn section_mid(section: &[String]) -> Option<String> {
    section.iter().find_map(|line| {
        line.strip_prefix("a=mid:")
            .map(str::trim)
            .filter(|mid| !mid.is_empty())
            .map(str::to_string)
    })
}

/// Reads session-level MIDs from `a=group:BUNDLE ...` in the SDP header.
fn session_bundle_mids(header: &[String]) -> HashSet<String> {
    let mut mids = HashSet::new();
    for line in header {
        if let Some(rest) = line.strip_prefix("a=group:BUNDLE") {
            if rest.is_empty() || rest.chars().next().is_some_and(char::is_whitespace) {
                for mid in rest.split_whitespace() {
                    mids.insert(mid.to_string());
                }
            }
        }
    }
    mids
}

/// Splits the first whitespace-delimited token from `rest`.
fn split_first_token(rest: &str) -> (&str, &str) {
    let trimmed = rest.trim_start();
    match trimmed.find(char::is_whitespace) {
        Some(position) => (&trimmed[..position], trimmed[position..].trim_start()),
        None => (trimmed, ""),
    }
}

/// Returns the canonical lowercase-`opus` encoding spec for Opus/48000 lines.
fn canonical_opus_encoding(encoding: &str) -> Option<String> {
    let lower = encoding.to_ascii_lowercase();
    if lower == "opus/48000" || lower.starts_with("opus/48000/") {
        Some(format!("opus{}", &encoding[4..]))
    } else {
        None
    }
}

/// Adds missing Opus fmtp parameters while touching nothing else.
fn rewrite_opus_params(params: &str) -> String {
    let mut parts: Vec<String> = params
        .split(';')
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect();

    let keys: HashSet<String> = parts
        .iter()
        .map(|part| {
            part.split('=')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .collect();

    for (key, addition) in [
        ("minptime", "minptime=10"),
        ("useinbandfec", "useinbandfec=1"),
        ("stereo", "stereo=1"),
    ] {
        if !keys.contains(key) {
            parts.push(addition.to_string());
        }
    }

    parts.join(";")
}

/// Returns whether `line` is an `a=fmtp:` attribute for payload type `pt`.
fn is_fmtp_for(line: &str, pt: &str) -> bool {
    let Some(rest) = line.strip_prefix("a=fmtp:") else {
        return false;
    };
    let (found_pt, _) = split_first_token(rest);
    found_pt == pt
}

/// Canonicalizes Opus encodings and inserts/updates their fmtp attributes.
fn rewrite_audio_section(section: &mut Vec<String>) {
    let mut opus_rtpmaps: Vec<(usize, String)> = Vec::new();

    for (index, line) in section.iter_mut().enumerate() {
        let parsed = {
            let Some(rest) = line.strip_prefix("a=rtpmap:") else {
                continue;
            };
            let mut parts = rest.split_whitespace();
            match (parts.next(), parts.next()) {
                (Some(pt), Some(encoding)) => canonical_opus_encoding(encoding).map(|canonical| {
                    let replacement = if canonical != encoding {
                        Some(line.replacen(encoding, &canonical, 1))
                    } else {
                        None
                    };
                    (pt.to_string(), replacement)
                }),
                _ => None,
            }
        };
        if let Some((pt, replacement)) = parsed {
            if let Some(replacement) = replacement {
                *line = replacement;
            }
            opus_rtpmaps.push((index, pt));
        }
    }

    for (rtpmap_index, pt) in opus_rtpmaps.into_iter().rev() {
        let fmtp_index = section.iter().position(|line| is_fmtp_for(line, &pt));
        if let Some(fmtp_index) = fmtp_index {
            if let Some(line) = section.get_mut(fmtp_index) {
                let rest = line.strip_prefix("a=fmtp:").unwrap_or("");
                let (_, params) = split_first_token(rest);
                let rewritten = rewrite_opus_params(params);
                *line = format!("a=fmtp:{pt} {rewritten}");
            }
        } else {
            let fmtp = format!("a=fmtp:{pt} {}", rewrite_opus_params(""));
            section.insert(rtpmap_index + 1, fmtp);
        }
    }
}

/// Reorders H.264 payload types on the `m=video` line per `codec_profile`.
fn reorder_h264_payloads_in_section(section: &mut [String], codec_profile: CodecProfile) {
    let priority: &[&str] = match codec_profile {
        CodecProfile::Default => return,
        CodecProfile::High => &["64", "4d", "42e", "420"],
        CodecProfile::Low => &["42e", "420", "4d", "64"],
    };

    let mut h264_payloads: HashSet<String> = HashSet::new();
    let mut fmtp_profiles: HashMap<String, String> = HashMap::new();

    for line in &section[1..] {
        if let Some(rest) = line.strip_prefix("a=rtpmap:") {
            let mut parts = rest.split_whitespace();
            if let (Some(pt), Some(codec)) = (parts.next(), parts.next()) {
                if codec
                    .get(..4)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("h264"))
                {
                    h264_payloads.insert(pt.to_string());
                }
            }
        } else if let Some(rest) = line.strip_prefix("a=fmtp:") {
            let pt = rest.split_whitespace().next().map(str::to_string);
            let lower = line.to_ascii_lowercase();
            let profile = lower
                .split("profile-level-id=")
                .nth(1)
                .map(|tail| tail.chars().take(6).collect::<String>());
            let (Some(pt), Some(profile)) = (pt, profile) else {
                continue;
            };
            if profile.len() == 6 {
                fmtp_profiles.insert(pt, profile);
            }
        }
    }

    if h264_payloads.is_empty() {
        return;
    }

    let parts: Vec<String> = section[0].split_whitespace().map(str::to_string).collect();
    if parts.len() <= 3 {
        return;
    }

    let mut buckets: Vec<Vec<String>> = vec![Vec::new(); priority.len()];
    let mut remaining_h264: Vec<String> = Vec::new();
    let mut others: Vec<String> = Vec::new();

    for pt in &parts[3..] {
        let pt = pt.clone();
        if h264_payloads.contains(&pt) {
            let bucket = fmtp_profiles.get(&pt).and_then(|profile| {
                priority
                    .iter()
                    .position(|prefix| profile.starts_with(*prefix))
            });
            match bucket {
                Some(index) => buckets[index].push(pt),
                None => remaining_h264.push(pt),
            }
        } else {
            others.push(pt);
        }
    }

    let mut reordered: Vec<String> = Vec::with_capacity(parts.len() - 3);
    for bucket in buckets {
        reordered.extend(bucket);
    }
    reordered.extend(remaining_h264);
    reordered.extend(others);

    let mut line = parts[..3].join(" ");
    for pt in reordered {
        line.push(' ');
        line.push_str(&pt);
    }
    section[0] = line;
}

/// Replaces existing `b=AS:` lines and inserts the requested video bitrate.
fn rewrite_video_bitrate(section: &mut Vec<String>, bitrate_kbps: u32) {
    if bitrate_kbps == 0 {
        return;
    }

    section.retain(|line| !line.starts_with("b=AS:"));

    let mut insert_at = 1;
    while insert_at < section.len()
        && (section[insert_at].starts_with("i=") || section[insert_at].starts_with("c="))
    {
        insert_at += 1;
    }
    section.insert(insert_at, format!("b=AS:{bitrate_kbps}"));
}

/// Applies video profile ordering and bitrate rewriting to a video section.
fn rewrite_video_section(
    section: &mut Vec<String>,
    bitrate_kbps: u32,
    codec_profile: CodecProfile,
) {
    reorder_h264_payloads_in_section(section, codec_profile);
    rewrite_video_bitrate(section, bitrate_kbps);
}

/// Applies BUNDLE policy and strips `a=rtcp-mux-only` on a media section.
fn rewrite_bundle_section(
    section: &mut Vec<String>,
    mode: OfferMode,
    bundle_mids: &HashSet<String>,
) {
    let port = section_port(section);
    let port_zero = port == Some(0);
    let has_bundle_only = section
        .iter()
        .any(|line| line.trim().eq_ignore_ascii_case("a=bundle-only"));
    let mid = section_mid(section);
    let in_bundle = mid.as_ref().is_some_and(|mid| bundle_mids.contains(mid));

    let mut remove_bundle_only = false;
    let mut activate = false;
    match mode {
        OfferMode::Compatible => {
            if matches!(port, Some(value) if value != 0) {
                remove_bundle_only = true;
            }
        }
        OfferMode::SingleTransport => {
            if port_zero {
                if has_bundle_only && in_bundle {
                    activate = true;
                    remove_bundle_only = true;
                }
            } else if matches!(port, Some(value) if value != 0) {
                remove_bundle_only = true;
            }
        }
    }

    if activate {
        rewrite_section_port(section, 9);
    }

    if remove_bundle_only {
        section.retain(|line| !line.trim().eq_ignore_ascii_case("a=bundle-only"));
    }
    section.retain(|line| !line.trim().eq_ignore_ascii_case("a=rtcp-mux-only"));
}

/// Rewrites an SDP offer/answer with bitrate, Opus, H.264 profile, and BUNDLE policy.
///
/// Output always uses CRLF line endings and preserves whether the input ended with a newline.
pub fn rewrite_offer(
    sdp: &str,
    bitrate_kbps: u32,
    profile: CodecProfile,
    mode: OfferMode,
) -> Result<String, String> {
    if sdp.is_empty() {
        return Ok(String::new());
    }

    let normalized = sdp.replace("\r\n", "\n").replace('\r', "\n");
    let had_trailing_newline = normalized.ends_with('\n');
    let mut lines: Vec<String> = normalized.split('\n').map(str::to_string).collect();
    if had_trailing_newline {
        lines.pop();
    }

    let (header, mut sections) = split_sdp_sections(lines);
    let bundle_mids = session_bundle_mids(&header);

    for section in &mut sections {
        rewrite_bundle_section(section, mode, &bundle_mids);
        match section_media(section) {
            Some("m=audio") => rewrite_audio_section(section),
            Some("m=video") => rewrite_video_section(section, bitrate_kbps, profile),
            _ => {}
        }
    }

    let mut out_lines = header;
    for section in sections {
        out_lines.extend(section);
    }

    let mut out = out_lines.join("\r\n");
    if had_trailing_newline {
        out.push_str("\r\n");
    }

    extract_media_mids(&out)?;
    Ok(out)
}

/// The offer that announces the voice: `offer` again, a version later, with the
/// microphone as the source of the audio section.
pub fn voice_offer(offer: &str, ssrc: u32, track: &str) -> Option<String> {
    let lines = offer.lines().map(str::to_string).collect();
    let (mut header, mut sections) = split_sdp_sections(lines);
    let origin = header.iter_mut().find(|line| line.starts_with("o="))?;
    let mut fields: Vec<String> = origin.split(' ').map(str::to_string).collect();
    let version = fields.get_mut(2)?;
    *version = version.parse::<u64>().ok()?.wrapping_add(1).to_string();
    *origin = fields.join(" ");
    let audio = sections
        .iter_mut()
        .find(|section| section_media(section) == Some("m=audio"))?;
    let mid = audio.iter().position(|line| line.starts_with("a=mid:"))?;
    let source = [
        format!("a=msid:- {track}"),
        format!("a=ssrc:{ssrc} cname:{track}"),
        format!("a=ssrc:{ssrc} msid:- {track}"),
    ];
    audio.splice(mid + 1..mid + 1, source);
    let mut out = header;
    out.extend(sections.into_iter().flatten());
    out.push(String::new());
    Some(out.join("\r\n"))
}

/// Whether an answer leaves no way to send audio.
pub fn refuses_audio(answer: &str) -> bool {
    let lines = answer.lines().map(|line| line.trim().to_string()).collect();
    let (_, sections) = split_sdp_sections(lines);
    let Some(audio) = sections
        .iter()
        .find(|section| section_media(section) == Some("m=audio"))
    else {
        return true;
    };
    section_port(audio) == Some(0)
        || audio
            .iter()
            .any(|line| matches!(line.as_str(), "a=inactive" | "a=sendonly"))
}

/// Rewrites a local SDP to apply bitrate, Opus stereo, and H.264 profile ordering.
///
/// Output always uses CRLF line endings and preserves whether the input ended with a newline.
pub fn rewrite_local_sdp(
    sdp: &str,
    max_video_bitrate_kbps: u32,
    codec_profile: CodecProfile,
) -> String {
    rewrite_offer(
        sdp,
        max_video_bitrate_kbps,
        codec_profile,
        OfferMode::Compatible,
    )
    .unwrap_or_else(|_| sdp.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_u16_le(bytes: &[u8], offset: usize) -> u16 {
        u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
    }

    fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ])
    }

    fn read_i16_le(bytes: &[u8], offset: usize) -> i16 {
        i16::from_le_bytes([bytes[offset], bytes[offset + 1]])
    }

    fn mask_with(set: impl FnOnce(&mut GamepadState)) -> u16 {
        let mut state = GamepadState::default();
        set(&mut state);
        let packet = encode_gamepad_packet(0, 0.0, &[state]);
        read_u16_le(&packet, 16)
    }

    #[test]
    fn report_types_match_xbox_protocol() {
        assert_eq!(report_types::NONE, 0);
        assert_eq!(report_types::METADATA, 1);
        assert_eq!(report_types::GAMEPAD, 2);
        assert_eq!(report_types::POINTER, 4);
        assert_eq!(report_types::CLIENT_METADATA, 8);
        assert_eq!(report_types::SERVER_METADATA, 16);
        assert_eq!(report_types::MOUSE, 32);
        assert_eq!(report_types::KEYBOARD, 64);
        assert_eq!(report_types::VIBRATION, 128);
    }

    #[test]
    fn client_metadata_packet_has_exact_layout() {
        let packet = encode_client_metadata(0x1122_3344, 1234.5, 5);
        assert_eq!(packet.len(), 15);
        assert_eq!(read_u16_le(&packet, 0), report_types::CLIENT_METADATA);
        assert_eq!(read_u32_le(&packet, 2), 0x1122_3344);
        assert_eq!(
            f64::from_le_bytes(packet[6..14].try_into().unwrap()).to_bits(),
            1234.5f64.to_bits()
        );
        assert_eq!(packet[14], 5);
    }

    #[test]
    fn single_gamepad_frame_has_exact_layout() {
        let frame = GamepadState {
            index: 2,
            nexus: true,
            menu: true,
            view: true,
            a: true,
            b: true,
            x: true,
            y: true,
            dpad_up: true,
            dpad_down: true,
            dpad_left: true,
            dpad_right: true,
            lb: true,
            rb: true,
            ls: true,
            rs: true,
            lx: 0.5,
            ly: -0.25,
            rx: -0.5,
            ry: 0.25,
            lt: 1.0,
            rt: 0.0,
        };
        let packet = encode_gamepad_packet(7, 99.0, &[frame]);
        assert_eq!(packet.len(), 38);
        assert_eq!(read_u16_le(&packet, 0), report_types::GAMEPAD);
        assert_eq!(read_u32_le(&packet, 2), 7);
        assert_eq!(
            f64::from_le_bytes(packet[6..14].try_into().unwrap()).to_bits(),
            99.0f64.to_bits()
        );
        assert_eq!(packet[14], 1, "frame count");
        assert_eq!(packet[15], 2, "gamepad index");
        assert_eq!(read_u16_le(&packet, 16), 65534, "all buttons except bit 0");
        assert_eq!(read_i16_le(&packet, 18), normalize_axis(0.5));
        assert_eq!(
            read_i16_le(&packet, 20),
            normalize_axis(-0.25),
            "ly is serialized up-positive without negation"
        );
        assert_eq!(read_i16_le(&packet, 22), normalize_axis(-0.5));
        assert_eq!(
            read_i16_le(&packet, 24),
            normalize_axis(0.25),
            "ry is serialized up-positive without negation"
        );
        assert_eq!(read_u16_le(&packet, 26), 65535);
        assert_eq!(read_u16_le(&packet, 28), 0);
        assert_eq!(read_u32_le(&packet, 30), 1, "PhysicalPhysicality LE");
        assert_eq!(
            u32::from_be_bytes([packet[34], packet[35], packet[36], packet[37]]),
            1,
            "VirtualPhysicality BE"
        );
    }

    #[test]
    fn gamepad_button_bits_match_xbox_wire_format() {
        assert_eq!(mask_with(|s| s.nexus = true), 2);
        assert_eq!(mask_with(|s| s.menu = true), 4);
        assert_eq!(mask_with(|s| s.view = true), 8);
        assert_eq!(mask_with(|s| s.a = true), 16);
        assert_eq!(mask_with(|s| s.b = true), 32);
        assert_eq!(mask_with(|s| s.x = true), 64);
        assert_eq!(mask_with(|s| s.y = true), 128);
        assert_eq!(mask_with(|s| s.dpad_up = true), 256);
        assert_eq!(mask_with(|s| s.dpad_down = true), 512);
        assert_eq!(mask_with(|s| s.dpad_left = true), 1024);
        assert_eq!(mask_with(|s| s.dpad_right = true), 2048);
        assert_eq!(mask_with(|s| s.lb = true), 4096);
        assert_eq!(mask_with(|s| s.rb = true), 8192);
        assert_eq!(mask_with(|s| s.ls = true), 16384);
        assert_eq!(mask_with(|s| s.rs = true), 32768);

        assert_eq!(button_mask(&GamepadState::default()), 0);
    }

    #[test]
    fn multiple_gamepad_frames_pack_sequentially() {
        let frames = [
            GamepadState {
                index: 0,
                a: true,
                ..GamepadState::default()
            },
            GamepadState {
                index: 3,
                b: true,
                ..GamepadState::default()
            },
        ];
        let packet = encode_gamepad_packet(1, 2.0, &frames);
        assert_eq!(packet.len(), 14 + 1 + 23 * 2);
        assert_eq!(packet[14], 2);
        assert_eq!(packet[15], 0);
        assert_eq!(read_u16_le(&packet, 16), 16);
        let second = 15 + 23;
        assert_eq!(packet[second], 3);
        assert_eq!(read_u16_le(&packet, second + 1), 32);
        assert_eq!(read_u32_le(&packet, second + 15), 1);
        assert_eq!(
            u32::from_be_bytes([
                packet[second + 19],
                packet[second + 20],
                packet[second + 21],
                packet[second + 22],
            ]),
            1
        );
    }

    #[test]
    fn axis_and_trigger_normalization_rounds_and_clamps() {
        assert_eq!(normalize_axis(0.0), 0);
        assert_eq!(normalize_axis(1.0), 32767);
        assert_eq!(normalize_axis(-1.0), -32767);
        assert_eq!(normalize_axis(2.0), 32767);
        assert_eq!(normalize_axis(-2.0), -32767);
        assert_eq!(normalize_axis(0.5), 16384);
        assert_eq!(normalize_axis(-0.5), -16384);
        assert_eq!(normalize_axis(0.25), 8192);
        assert_eq!(normalize_axis(-0.25), -8192);
        assert_eq!(normalize_axis(f32::NAN), 0);
        assert_eq!(normalize_axis(f32::INFINITY), 32767);
        assert_eq!(normalize_axis(f32::NEG_INFINITY), -32767);

        assert_eq!(normalize_trigger(0.0), 0);
        assert_eq!(normalize_trigger(0.25), 16384);
        assert_eq!(normalize_trigger(0.5), 32768);
        assert_eq!(normalize_trigger(1.0), 65535);
        assert_eq!(normalize_trigger(2.0), 65535);
        assert_eq!(normalize_trigger(-1.0), 0);
        assert_eq!(normalize_trigger(f32::NAN), 0);
    }

    #[test]
    fn gamepad_y_axes_are_serialized_up_positive() {
        let frame = GamepadState {
            ly: 1.0,
            ry: -1.0,
            ..GamepadState::default()
        };
        let packet = encode_gamepad_packet(0, 0.0, &[frame]);
        assert_eq!(read_i16_le(&packet, 20), 32767);
        assert_eq!(read_i16_le(&packet, 24), -32767);
    }

    #[test]
    fn parse_vibration_packet() {
        let mut data = vec![0u8; 13];
        data[0] = report_types::VIBRATION as u8;
        data[2] = 0;
        data[3] = 2;
        data[4] = 50;
        data[5] = 75;
        data[6] = 25;
        data[7] = 100;
        data[8..10].copy_from_slice(&300u16.to_le_bytes());
        data[10..12].copy_from_slice(&100u16.to_le_bytes());
        data[12] = 3;

        let event = parse_server_input_packet(&data).unwrap();
        assert_eq!(
            event,
            ServerInputEvent::Vibration(VibrationFrame {
                gamepad_index: 2,
                left_motor_percent: 0.5,
                right_motor_percent: 0.75,
                left_trigger_motor_percent: 0.25,
                right_trigger_motor_percent: 1.0,
                duration_ms: 300,
                delay_ms: 100,
                repeat: 3,
            })
        );
    }

    #[test]
    fn parse_server_metadata_packet() {
        let mut data = vec![0u8; 10];
        data[0] = report_types::SERVER_METADATA as u8;
        data[2..6].copy_from_slice(&1080u32.to_le_bytes());
        data[6..10].copy_from_slice(&1920u32.to_le_bytes());

        let event = parse_server_input_packet(&data).unwrap();
        assert_eq!(
            event,
            ServerInputEvent::ServerMetadata {
                width: 1920,
                height: 1080,
            }
        );
    }

    #[test]
    fn parse_rejects_short_or_unknown_packets() {
        assert_eq!(parse_server_input_packet(&[]), None);
        assert_eq!(
            parse_server_input_packet(&[report_types::VIBRATION as u8]),
            None
        );
        assert_eq!(
            parse_server_input_packet(&[report_types::VIBRATION as u8; 12]),
            None
        );
        assert_eq!(
            parse_server_input_packet(&[report_types::SERVER_METADATA as u8; 9]),
            None
        );
        let mut unknown = [0u8; 20];
        unknown[0] = report_types::GAMEPAD as u8;
        assert_eq!(parse_server_input_packet(&unknown), None);
    }

    #[test]
    fn control_channel_json_builders() {
        assert_eq!(
            control_auth_json(),
            r#"{"message":"authorizationRequest","accessKey":"4BDB3609-C1F1-4195-9B37-FEFF45DA8B8E"}"#
        );
        assert_eq!(
            control_gamepad_changed_json(0, true),
            r#"{"message":"gamepadChanged","gamepadIndex":0,"wasAdded":true}"#
        );
        assert_eq!(
            control_gamepad_changed_json(3, false),
            r#"{"message":"gamepadChanged","gamepadIndex":3,"wasAdded":false}"#
        );
        assert_eq!(
            control_keyframe_request_json(true),
            r#"{"message":"videoKeyframeRequested","ifrRequested":true}"#
        );
        assert_eq!(
            control_keyframe_request_json(false),
            r#"{"message":"videoKeyframeRequested","ifrRequested":false}"#
        );
    }

    #[test]
    fn handshake_json_has_expected_shape() {
        let value: Value = serde_json::from_str(&message_handshake_json()).unwrap();
        assert_eq!(value["type"], "Handshake");
        assert_eq!(value["version"], "messageV1");
        assert_eq!(value["cv"], "0");
        let id = value["id"].as_str().unwrap();
        assert!(Uuid::parse_str(id).is_ok());
    }

    #[test]
    fn startup_configs_emit_all_six_messages() {
        let messages = message_startup_configs(1280, 720, false);
        assert_eq!(messages.len(), 6);

        let expected_targets = [
            "/streaming/systemUi/configuration",
            "/streaming/properties/clientappinstallidchanged",
            "/streaming/characteristics/orientationchanged",
            "/streaming/characteristics/touchinputenabledchanged",
            "/streaming/characteristics/clientdevicecapabilities",
            "/streaming/characteristics/dimensionschanged",
        ];

        let mut ids = HashSet::new();
        for (raw, expected_target) in messages.iter().zip(expected_targets) {
            let outer: Value = serde_json::from_str(raw).unwrap();
            assert_eq!(outer["type"], "Message");
            assert_eq!(outer["target"], expected_target);
            assert_eq!(outer["cv"], "");
            let id = outer["id"].as_str().unwrap();
            assert!(Uuid::parse_str(id).is_ok());
            assert!(ids.insert(id.to_string()), "message ids must be unique");
            assert!(outer["content"].is_string());
        }

        let content = |index: usize| -> Value {
            let outer: Value = serde_json::from_str(&messages[index]).unwrap();
            let inner = outer["content"].as_str().unwrap();
            serde_json::from_str(inner).unwrap()
        };

        let system_ui = content(0);
        assert_eq!(system_ui["version"], serde_json::json!([0, 2, 0]));
        assert_eq!(system_ui["systemUis"], serde_json::json!([]));

        let install = content(1);
        assert!(Uuid::parse_str(install["clientAppInstallId"].as_str().unwrap()).is_ok());

        assert_eq!(content(2)["orientation"], 0);
        assert_eq!(content(3)["touchInputEnabled"], false);
        assert_eq!(content(4), serde_json::json!({}));

        let dimensions = content(5);
        assert_eq!(dimensions["horizontal"], 1280);
        assert_eq!(dimensions["vertical"], 720);
        assert_eq!(dimensions["preferredWidth"], 1280);
        assert_eq!(dimensions["preferredHeight"], 720);
        assert_eq!(dimensions["safeAreaLeft"], 0);
        assert_eq!(dimensions["safeAreaTop"], 0);
        assert_eq!(dimensions["safeAreaRight"], 1280);
        assert_eq!(dimensions["safeAreaBottom"], 720);
        assert_eq!(dimensions["supportsCustomResolution"], true);
    }

    #[test]
    fn typing_on_the_computer_is_offered_only_when_chosen() {
        let messages = message_startup_configs(1280, 720, true);
        let outer: Value = serde_json::from_str(&messages[0]).unwrap();
        let inner: Value = serde_json::from_str(outer["content"].as_str().unwrap()).unwrap();
        assert_eq!(inner["systemUis"], serde_json::json!([10]));
    }

    #[test]
    fn text_requests_are_read_and_answered() {
        let request = |content: Value| {
            text_request(&serde_json::json!({
                "type": "TransactionStart",
                "id": "tx-1",
                "target": "/streaming/systemUi/messages/ShowVirtualKeyboard",
                "content": content,
            }))
        };
        let expected = TextRequest {
            id: "tx-1".to_string(),
            title: "Chat".to_string(),
            description: String::new(),
            text: "hi ".to_string(),
            max_length: 90,
        };
        let content = serde_json::json!({
            "TitleText": "Chat", "DescriptionText": null, "DefaultText": "hi ", "MaxLength": 90
        });
        let as_text = Value::String(content.to_string());
        assert_eq!(request(as_text), Some(expected.clone()));
        assert_eq!(request(content), Some(expected));
        // A question that cannot be read can still be answered.
        let unknown = request(Value::String("{".to_string())).unwrap();
        assert_eq!((unknown.id.as_str(), unknown.max_length), ("tx-1", 0));
        let other = serde_json::json!({"id": "tx-1", "target": "/streaming/systemUi/other"});
        assert_eq!(text_request(&other), None);

        let answer = |text: Option<&str>| -> (Value, Value) {
            let outer: Value = serde_json::from_str(&text_answer_json("tx-1", text)).unwrap();
            let inner = serde_json::from_str(outer["content"].as_str().unwrap()).unwrap();
            (outer, inner)
        };
        let (outer, inner) = answer(Some("¡Sí! \"gg\" 🎮"));
        assert_eq!(outer["type"], "TransactionComplete");
        assert_eq!(outer["id"], "tx-1");
        assert_eq!(
            inner,
            serde_json::json!({"Result": 0, "Text": "¡Sí! \"gg\" 🎮"})
        );
        let (_, inner) = answer(None);
        assert_eq!(inner, serde_json::json!({"Result": 1, "Text": ""}));
    }

    #[test]
    fn transaction_complete_json_has_expected_shape() {
        let raw = message_transaction_complete_json("tx-42", 1);
        let value: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["type"], "TransactionComplete");
        assert_eq!(value["id"], "tx-42");
        assert_eq!(value["cv"], "");
        let content: Value = serde_json::from_str(value["content"].as_str().unwrap()).unwrap();
        assert_eq!(content["Result"], 1);
    }

    fn sample_sdp(eol: &str) -> String {
        [
            "v=0",
            "o=- 0 0 IN IP4 127.0.0.1",
            "s=-",
            "t=0 0",
            "m=audio 9 UDP/TLS/RTP/SAVPF 111",
            "c=IN IP4 0.0.0.0",
            "a=rtpmap:111 opus/48000/2",
            "a=fmtp:111 minptime=10;useinbandfec=1",
            "m=video 9 UDP/TLS/RTP/SAVPF 96 97 102 106 98",
            "c=IN IP4 0.0.0.0",
            "b=AS:5000",
            "a=rtpmap:96 H264/90000",
            "a=fmtp:96 profile-level-id=42001f",
            "a=rtpmap:97 H264/90000",
            "a=fmtp:97 profile-level-id=4d001f",
            "a=rtpmap:102 H264/90000",
            "a=fmtp:102 profile-level-id=64001f",
            "a=rtpmap:106 H264/90000",
            "a=fmtp:106 profile-level-id=42e01f",
            "a=rtpmap:98 VP8/90000",
            "",
        ]
        .join(eol)
    }

    fn video_line(sdp: &str) -> String {
        sdp.split("\r\n")
            .find(|line| line.starts_with("m=video "))
            .unwrap()
            .to_string()
    }

    #[test]
    fn sdp_bitrate_replaces_and_inserts_after_c_line() {
        let sdp = sample_sdp("\r\n");
        let out = rewrite_local_sdp(&sdp, 12_000, CodecProfile::Default);
        assert_eq!(out.matches("b=AS:").count(), 1);
        assert!(out.contains("c=IN IP4 0.0.0.0\r\nb=AS:12000\r\n"));
        assert!(!out.contains("b=AS:5000"));
        assert!(out.ends_with("\r\n"));

        let without_existing = sdp.replace("b=AS:5000\r\n", "");
        let out = rewrite_local_sdp(&without_existing, 8_000, CodecProfile::Default);
        assert!(out.contains("c=IN IP4 0.0.0.0\r\nb=AS:8000\r\n"));

        let out = rewrite_local_sdp(&sdp, 0, CodecProfile::Default);
        assert!(
            out.contains("b=AS:5000\r\n"),
            "zero bitrate leaves SDP untouched"
        );
    }

    #[test]
    fn sdp_bitrate_inserts_after_m_line_without_c_line() {
        let sdp = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=rtpmap:96 H264/90000\r\na=fmtp:96 profile-level-id=42001f\r\n";
        let out = rewrite_local_sdp(sdp, 4000, CodecProfile::Default);
        assert!(out
            .contains("m=video 9 UDP/TLS/RTP/SAVPF 96\r\nb=AS:4000\r\na=rtpmap:96 H264/90000\r\n"));
    }

    #[test]
    fn sdp_adds_opus_stereo_once() {
        let sdp = sample_sdp("\r\n");
        let out = rewrite_local_sdp(&sdp, 0, CodecProfile::Default);
        assert!(out.contains("a=fmtp:111 minptime=10;useinbandfec=1;stereo=1\r\n"));

        let already_stereo = sdp.replace("useinbandfec=1", "useinbandfec=1;stereo=1");
        let out = rewrite_local_sdp(&already_stereo, 0, CodecProfile::Default);
        assert_eq!(out.matches("stereo=1").count(), 1);
        assert!(!out.contains("stereo=1;stereo=1"));
    }

    #[test]
    fn sdp_reorders_h264_for_high_and_low_profiles() {
        let sdp = sample_sdp("\r\n");

        let high = rewrite_local_sdp(&sdp, 0, CodecProfile::High);
        assert_eq!(
            video_line(&high),
            "m=video 9 UDP/TLS/RTP/SAVPF 102 97 106 96 98"
        );

        let low = rewrite_local_sdp(&sdp, 0, CodecProfile::Low);
        assert_eq!(
            video_line(&low),
            "m=video 9 UDP/TLS/RTP/SAVPF 106 96 97 102 98"
        );

        let default = rewrite_local_sdp(&sdp, 0, CodecProfile::Default);
        assert_eq!(
            video_line(&default),
            "m=video 9 UDP/TLS/RTP/SAVPF 96 97 102 106 98"
        );
    }

    #[test]
    fn sdp_preserves_crlf_and_trailing_newline_state() {
        let lf = sample_sdp("\n");
        let out = rewrite_local_sdp(&lf, 0, CodecProfile::Default);
        assert!(out.contains("\r\n"));
        assert!(!out.replace("\r\n", "").contains('\n'));
        assert!(out.ends_with("\r\n"));

        let no_trailing = lf.trim_end_matches('\n').to_string();
        let out = rewrite_local_sdp(&no_trailing, 0, CodecProfile::Default);
        assert!(!out.ends_with("\r\n"));
        assert!(!out.replace("\r\n", "").contains('\n'));

        assert_eq!(rewrite_local_sdp("", 0, CodecProfile::Default), "");
    }

    #[test]
    fn sdp_strips_bundle_only_lines() {
        let sdp = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:audio0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=bundle-only\r\na=mid:application2\r\n";
        let out = rewrite_local_sdp(sdp, 0, CodecProfile::Default);
        assert!(!out.contains("a=bundle-only"));
        assert!(out.contains(
            "m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:application2\r\n"
        ));
        assert!(out.ends_with("\r\n"));
    }

    #[test]
    fn h264_profiles_orders_and_restricts_openh264() {
        assert_eq!(
            h264_profiles(CodecProfile::Default, "avdec_h264"),
            vec![
                (96, "4d0032"),
                (97, "42e01f"),
                (98, "42001f"),
                (99, "640028")
            ]
        );
        assert_eq!(
            h264_profiles(CodecProfile::High, "avdec_h264"),
            vec![
                (99, "640028"),
                (96, "4d0032"),
                (97, "42e01f"),
                (98, "42001f")
            ]
        );
        assert_eq!(
            h264_profiles(CodecProfile::Low, "avdec_h264"),
            vec![
                (97, "42e01f"),
                (98, "42001f"),
                (96, "4d0032"),
                (99, "640028")
            ]
        );
        for profile in [CodecProfile::Default, CodecProfile::High, CodecProfile::Low] {
            assert_eq!(
                h264_profiles(profile, "openh264dec"),
                vec![(97, "42e01f"), (98, "42001f")]
            );
        }
    }

    #[test]
    fn extract_media_mids_orders_sections_and_rejects_duplicates() {
        let sdp = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:audio0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid: data0 \r\n";
        assert_eq!(
            extract_media_mids(sdp).unwrap(),
            vec![Some("audio0".to_string()), None, Some("data0".to_string())]
        );

        let duplicate = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:same\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:same\r\n";
        assert!(extract_media_mids(duplicate).is_err());
    }

    #[test]
    fn sdp_inserts_missing_opus_fmtp_and_canonicalizes_encoding() {
        let sdp = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:111 OPUS/48000/2\r\n";
        let out = rewrite_local_sdp(sdp, 0, CodecProfile::Default);
        assert!(out.contains(
            "a=rtpmap:111 opus/48000/2\r\na=fmtp:111 minptime=10;useinbandfec=1;stereo=1\r\n"
        ));
        assert!(!out.contains("OPUS/48000/2"));
    }

    #[test]
    fn sdp_preserves_explicit_stereo_zero_and_ignores_sprop_stereo() {
        let make = |fmtp: &str| {
            format!(
                "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=rtpmap:111 opus/48000/2\r\na=fmtp:111 {fmtp}\r\n"
            )
        };

        let stereo_zero = rewrite_local_sdp(
            &make("minptime=10;useinbandfec=1;stereo=0"),
            0,
            CodecProfile::Default,
        );
        assert!(stereo_zero.contains("a=fmtp:111 minptime=10;useinbandfec=1;stereo=0\r\n"));
        assert!(!stereo_zero.contains("stereo=1"));

        let sprop = rewrite_local_sdp(
            &make("minptime=10;useinbandfec=1;sprop-stereo=1"),
            0,
            CodecProfile::Default,
        );
        assert!(sprop.contains("a=fmtp:111 minptime=10;useinbandfec=1;sprop-stereo=1;stereo=1\r\n"));
        assert_eq!(sprop.matches(";stereo=1").count(), 1);
    }

    #[test]
    fn the_voice_offer_only_adds_the_microphone() {
        let offer = "v=0\r\no=- 77 0 IN IP4 0.0.0.0\r\ns=-\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=ice-ufrag:u\r\na=mid:audio0\r\na=sendrecv\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\na=mid:video1\r\n";
        let voice = voice_offer(offer, 42, "voice").unwrap();
        assert!(voice.contains("o=- 77 1 IN IP4 0.0.0.0\r\n"));
        let added = "a=msid:- voice\r\na=ssrc:42 cname:voice\r\na=ssrc:42 msid:- voice\r\n";
        assert!(voice.contains(&format!("a=mid:audio0\r\n{added}a=sendrecv")));
        assert_eq!(voice.replace(added, "").replace("77 1", "77 0"), offer);
        assert_eq!(voice_offer("v=0\r\n", 42, "voice"), None);
    }

    #[test]
    fn an_answer_can_refuse_the_voice() {
        let answer = |port: u32, direction: &str| {
            format!("v=0\r\nm=audio {port} UDP/TLS/RTP/SAVPF 111\r\na={direction}\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\na=sendonly\r\n")
        };
        assert!(!refuses_audio(&answer(9, "sendrecv")));
        assert!(!refuses_audio(&answer(9, "recvonly")));
        assert!(refuses_audio(&answer(9, "sendonly")));
        assert!(refuses_audio(&answer(9, "inactive")));
        assert!(refuses_audio(&answer(0, "sendrecv")));
        assert!(refuses_audio("v=0\r\n"));
    }

    #[test]
    fn sdp_rewrite_is_idempotent() {
        let sdp = sample_sdp("\r\n");
        let once = rewrite_local_sdp(&sdp, 8_000, CodecProfile::High);
        let twice = rewrite_local_sdp(&once, 8_000, CodecProfile::High);
        assert_eq!(once, twice);

        let offer = bundle_offer();
        let once =
            rewrite_offer(&offer, 8_000, CodecProfile::Low, OfferMode::SingleTransport).unwrap();
        let twice =
            rewrite_offer(&once, 8_000, CodecProfile::Low, OfferMode::SingleTransport).unwrap();
        assert_eq!(once, twice);
    }

    fn bundle_offer() -> String {
        [
            "v=0",
            "o=- 0 0 IN IP4 127.0.0.1",
            "s=-",
            "t=0 0",
            "a=group:BUNDLE audio1 video1 video2 video3",
            "m=audio 9 UDP/TLS/RTP/SAVPF 111",
            "c=IN IP4 0.0.0.0",
            "a=mid:audio1",
            "a=rtpmap:111 opus/48000/2",
            "m=video 9 UDP/TLS/RTP/SAVPF 96",
            "c=IN IP4 0.0.0.0",
            "a=mid:video1",
            "a=bundle-only",
            "a=rtcp-mux-only",
            "a=rtpmap:96 H264/90000",
            "a=fmtp:96 profile-level-id=42001f",
            "m=video 0 UDP/TLS/RTP/SAVPF 96",
            "c=IN IP4 0.0.0.0",
            "a=mid:video2",
            "a=bundle-only",
            "a=rtcp-mux-only",
            "a=rtpmap:96 H264/90000",
            "a=fmtp:96 profile-level-id=42001f",
            "m=video 0 UDP/TLS/RTP/SAVPF 96",
            "c=IN IP4 0.0.0.0",
            "a=mid:video3",
            "a=rtpmap:96 H264/90000",
            "a=fmtp:96 profile-level-id=42001f",
            "m=application 0 UDP/DTLS/SCTP webrtc-datachannel",
            "a=mid:app9",
            "a=bundle-only",
            "",
        ]
        .join("\r\n")
    }

    #[test]
    fn offer_modes_handle_bundle_only_and_rejected_sections() {
        let offer = bundle_offer();

        let compatible =
            rewrite_offer(&offer, 0, CodecProfile::Default, OfferMode::Compatible).unwrap();
        assert!(!compatible.contains("a=rtcp-mux-only"));
        assert_eq!(
            compatible.matches("a=bundle-only").count(),
            2,
            "compatible mode keeps bundle-only on port-0 sections only"
        );
        assert!(compatible.contains(
            "m=video 0 UDP/TLS/RTP/SAVPF 96\r\nc=IN IP4 0.0.0.0\r\na=mid:video2\r\na=bundle-only"
        ));
        assert!(compatible.contains("a=mid:video1\r\na=rtpmap:96 H264/90000"));
        // The active port-9 section had its bundle-only stripped while rtcp-mux-only was stripped everywhere.
        assert!(!compatible.contains("a=mid:video1\r\na=bundle-only"));

        let single =
            rewrite_offer(&offer, 0, CodecProfile::Default, OfferMode::SingleTransport).unwrap();
        assert!(!single.contains("a=rtcp-mux-only"));
        assert_eq!(
            single.matches("a=bundle-only").count(),
            1,
            "only the rejected section not in BUNDLE keeps bundle-only"
        );
        assert!(single.contains("m=video 9 UDP/TLS/RTP/SAVPF 96\r\nc=IN IP4 0.0.0.0\r\na=mid:video2\r\na=rtpmap:96 H264/90000"));
        assert!(!single.contains("a=mid:video2\r\na=bundle-only"));
        assert!(single
            .contains("m=video 0 UDP/TLS/RTP/SAVPF 96\r\nc=IN IP4 0.0.0.0\r\na=mid:video3\r\n"));
        assert!(single.contains(
            "m=application 0 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:app9\r\na=bundle-only"
        ));
    }

    #[test]
    fn control_video_preference_and_resolution_json_builders() {
        let pref: Value =
            serde_json::from_str(&control_video_preference_json(1920, 1080, 60)).unwrap();
        assert_eq!(pref["message"], "VideoPreference");
        assert_eq!(pref["type"], "VideoPreference");
        assert_eq!(pref["dimensions"]["width"], 1920);
        assert_eq!(pref["dimensions"]["height"], 1080);
        assert_eq!(pref["resolution"]["width"], 1920);
        assert_eq!(pref["resolution"]["height"], 1080);
        assert_eq!(pref["maxFPS"], 60);

        let res: Value = serde_json::from_str(&control_resolution_update_json(1080)).unwrap();
        assert_eq!(res["message"], "userRequestedResolutionUpdate");
        assert_eq!(res["resolutionAlias"], "1080");
    }
}
