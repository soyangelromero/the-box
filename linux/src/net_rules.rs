//! Network interception rules and classic-portal guard for CDP `Fetch`.
//!
//! Mirrors `src/webview_net.rs` from Windows so telemetry blocking, country
//! bypass headers, `OculusBrowser VR` User-Agent injection, and the classic
//! portal redirect guard behave identically on Linux.

use serde_json::{json, Value};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Base64 of `{"acc":1,"webResult":{}}`.
pub const TELEMETRY_BLOCK_BODY_B64: &str = "eyJhY2MiOjEsIndlYlJlc3VsdCI6e319";

pub const BLOCKED_TELEMETRY_HOSTS: &[&str] = &[
    "arc.msn.com",
    "dc.services.visualstudio.com",
    "o427368.ingest.sentry.io",
    "mscom.demdex.net",
    "c.msn.com",
    "vortex.data.microsoft.com",
    "events.data.microsoft.com",
    "pipe.aria.microsoft.com",
    "telemetry.microsoft.com",
];

const LOGIN_PATH: &str = "/v2/login/user";
const OFFERINGS_PATH: &str = "/v1/offerings/user";
const FORWARDED_FOR_HEADER: &str = "X-Forwarded-For";
const FORWARDED_HEADER: &str = "Forwarded";
const EMERALD_HOST: &str = "emerald.xboxservices.com";
const IRIS_HOST: &str = "arc.msn.com";
const DEFAULT_DESKTOP_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

const CLASSIC_REDIRECT_MAX: usize = 12;
const CLASSIC_REDIRECT_WINDOW: Duration = Duration::from_secs(90);

#[derive(Debug, Clone)]
pub struct NetInterceptState {
    pub block_telemetry: bool,
    pub bypass_ip: Option<String>,
    pub classic_mode: bool,
    pub classic_migration_url: Option<String>,
}

#[derive(Debug, Default)]
pub struct ClassicRedirectLimiter {
    attempts: VecDeque<Instant>,
}

impl ClassicRedirectLimiter {
    pub fn try_acquire(&mut self, now: Instant) -> bool {
        self.try_acquire_at(now, CLASSIC_REDIRECT_MAX, CLASSIC_REDIRECT_WINDOW)
    }

    fn try_acquire_at(&mut self, now: Instant, max: usize, window: Duration) -> bool {
        while let Some(&oldest) = self.attempts.front() {
            if now.duration_since(oldest) > window {
                self.attempts.pop_front();
            } else {
                break;
            }
        }
        if self.attempts.len() >= max {
            return false;
        }
        self.attempts.push_back(now);
        true
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum FetchAction {
    AbortAndNavigateClassic(String),
    FulfillTelemetryBlock {
        headers: Vec<(String, String)>,
        body_b64: &'static str,
    },
    ContinueWithHeaders(Vec<(String, String)>),
    ContinueUnchanged,
}

/// Returns targeted CDP `Fetch.RequestPattern` entries so media, scripts,
/// stylesheets, and WebRTC traffic are NEVER paused by CDP.
pub fn fetch_request_patterns() -> Value {
    let mut patterns: Vec<Value> = Vec::new();

    for url_pattern in [
        "*://play.xbox.com/*",
        "*://www.xbox.com/*/play*",
        "*://www.xbox.com/play*",
    ] {
        for resource_type in ["Document", "Fetch", "XHR"] {
            patterns.push(json!({
                "urlPattern": url_pattern,
                "resourceType": resource_type,
                "requestStage": "Request",
            }));
        }
    }

    for url_pattern in [
        "*://*.gssv-play-prod.xboxlive.com/v2/login/user*",
        "*://gssv-play-prod.xboxlive.com/v2/login/user*",
        "*://*.gssv-play-prod.xboxlive.com/v1/offerings/user*",
        "*://gssv-play-prod.xboxlive.com/v1/offerings/user*",
        "*://emerald.xboxservices.com/*",
    ] {
        patterns.push(json!({
            "urlPattern": url_pattern,
            "requestStage": "Request",
        }));
    }

    for host in BLOCKED_TELEMETRY_HOSTS {
        patterns.push(json!({
            "urlPattern": format!("*://{host}/*"),
            "requestStage": "Request",
        }));
        patterns.push(json!({
            "urlPattern": format!("*://*.{host}/*"),
            "requestStage": "Request",
        }));
    }

    Value::Array(patterns)
}

pub fn parse_uri(raw: &str) -> Option<url::Url> {
    if raw.contains('\\') || raw.chars().any(char::is_control) {
        return None;
    }
    url::Url::parse(raw).ok()
}

pub fn is_classic_redirect_target(parsed: &url::Url) -> bool {
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if !host.eq_ignore_ascii_case("play.xbox.com") {
        return false;
    }
    let path = parsed.path().to_ascii_lowercase();
    !(path.contains("/migration/clear")
        || path.contains("/remoteplay/")
        || path.ends_with("/remoteplay")
        || path.contains("/consoles/launch/")
        || path.contains("/launch/"))
}

fn is_emerald_host(host: &str) -> bool {
    host.eq_ignore_ascii_case(EMERALD_HOST)
}

pub fn is_gssv_auth_request(parsed: &url::Url, method: &str) -> bool {
    if !method.eq_ignore_ascii_case("POST") {
        return false;
    }
    let path = parsed.path();
    if !path.eq_ignore_ascii_case(LOGIN_PATH) && !path.eq_ignore_ascii_case(OFFERINGS_PATH) {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    if host.starts_with("xhome.") {
        return false;
    }
    host == "gssv-play-prod.xboxlive.com" || host.ends_with(".gssv-play-prod.xboxlive.com")
}

pub fn is_blocked_host(host: &str) -> bool {
    BLOCKED_TELEMETRY_HOSTS
        .iter()
        .any(|blocked| host_matches(host, blocked))
}

fn host_matches(host: &str, domain: &str) -> bool {
    let host = host.as_bytes();
    let domain = domain.as_bytes();
    bytes_eq_ignore_ascii_case(host, domain)
        || (host.len() > domain.len()
            && host[host.len() - domain.len() - 1] == b'.'
            && bytes_eq_ignore_ascii_case(&host[host.len() - domain.len()..], domain))
}

fn bytes_eq_ignore_ascii_case(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
}

pub fn append_classic_ua_token(existing: &str) -> String {
    let base = existing.trim();
    let base = if base.is_empty() {
        DEFAULT_DESKTOP_UA
    } else {
        base
    };
    if base.contains("OculusBrowser") {
        base.to_string()
    } else {
        format!("{base} OculusBrowser VR")
    }
}

fn format_forwarded_header(bypass_ip: &str) -> String {
    if bypass_ip.contains(':') {
        format!("for=\"[{bypass_ip}]\"")
    } else {
        format!("for={bypass_ip}")
    }
}

fn blocked_telemetry_headers(
    origin: Option<&str>,
    allow_headers: Option<&str>,
) -> Vec<(String, String)> {
    let origin = origin.map(str::trim).filter(|v| !v.is_empty());
    let allowed_origin = origin.filter(|v| {
        v.eq_ignore_ascii_case("https://www.xbox.com")
            || v.eq_ignore_ascii_case("https://play.xbox.com")
    });

    if let Some(origin) = allowed_origin {
        let mut headers = vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            (
                "Access-Control-Allow-Origin".to_string(),
                origin.to_string(),
            ),
            (
                "Access-Control-Allow-Credentials".to_string(),
                "true".to_string(),
            ),
            ("Vary".to_string(), "Origin".to_string()),
            (
                "Access-Control-Allow-Methods".to_string(),
                "GET, POST, OPTIONS".to_string(),
            ),
        ];
        if let Some(allow_headers) = allow_headers.map(str::trim).filter(|v| !v.is_empty()) {
            headers.push((
                "Access-Control-Allow-Headers".to_string(),
                allow_headers.to_string(),
            ));
        }
        headers
    } else {
        vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Access-Control-Allow-Origin".to_string(), "*".to_string()),
        ]
    }
}

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn upsert_header(headers: &mut Vec<(String, String)>, name: &str, value: String) {
    if let Some(entry) = headers
        .iter_mut()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
    {
        entry.1 = value;
    } else {
        headers.push((name.to_string(), value));
    }
}

pub fn extract_headers(request_headers: Option<&Value>) -> Vec<(String, String)> {
    let Some(obj) = request_headers.and_then(Value::as_object) else {
        return Vec::new();
    };
    obj.iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
        .collect()
}

pub fn headers_to_cdp(headers: &[(String, String)]) -> Value {
    Value::Array(
        headers
            .iter()
            .map(|(name, value)| json!({ "name": name, "value": value }))
            .collect(),
    )
}

/// Evaluates an intercepted CDP `Fetch.requestPaused` request and decides the
/// action to take.
pub fn decide_request(
    state: &NetInterceptState,
    limiter: &mut ClassicRedirectLimiter,
    url: &str,
    method: &str,
    resource_type: &str,
    is_main_frame: bool,
    mut headers: Vec<(String, String)>,
) -> FetchAction {
    let parsed = parse_uri(url);
    let host = parsed.as_ref().and_then(url::Url::host_str).unwrap_or("");

    // 1. Native classic-portal navigation guard.
    if state.classic_mode && is_main_frame && resource_type == "Document" {
        if let (Some(parsed_url), Some(migration_url)) =
            (parsed.as_ref(), state.classic_migration_url.as_ref())
        {
            if is_classic_redirect_target(parsed_url) && limiter.try_acquire(Instant::now()) {
                return FetchAction::AbortAndNavigateClassic(migration_url.clone());
            }
        }
    }

    // 2. Telemetry blocking (keep arc.msn.com allowed on modern play.xbox.com).
    let blocked = state.block_telemetry
        && is_blocked_host(host)
        && !(host_matches(host, IRIS_HOST) && !state.classic_mode);
    if blocked {
        let origin = find_header(&headers, "Origin").map(str::to_string);
        let allow_headers =
            find_header(&headers, "Access-Control-Request-Headers").map(str::to_string);
        return FetchAction::FulfillTelemetryBlock {
            headers: blocked_telemetry_headers(origin.as_deref(), allow_headers.as_deref()),
            body_b64: TELEMETRY_BLOCK_BODY_B64,
        };
    }

    // 3. Country bypass headers & Classic User-Agent injection.
    if host.eq_ignore_ascii_case("play.xbox.com")
        && !method.eq_ignore_ascii_case("OPTIONS")
        && !parsed
            .as_ref()
            .is_some_and(|p| p.path().starts_with("/assets/"))
    {
        if let Some(ip) = &state.bypass_ip {
            upsert_header(&mut headers, FORWARDED_FOR_HEADER, ip.clone());
            return FetchAction::ContinueWithHeaders(headers);
        }
    } else if is_emerald_host(host) && !method.eq_ignore_ascii_case("OPTIONS") {
        if let Some(ip) = &state.bypass_ip {
            upsert_header(&mut headers, FORWARDED_FOR_HEADER, ip.clone());
            upsert_header(&mut headers, FORWARDED_HEADER, format_forwarded_header(ip));
            return FetchAction::ContinueWithHeaders(headers);
        }
    } else if state.classic_mode
        && host.eq_ignore_ascii_case("www.xbox.com")
        && !method.eq_ignore_ascii_case("OPTIONS")
    {
        let current_ua = find_header(&headers, "User-Agent").unwrap_or("");
        let next_ua = append_classic_ua_token(current_ua);
        if next_ua != current_ua {
            upsert_header(&mut headers, "User-Agent", next_ua);
            return FetchAction::ContinueWithHeaders(headers);
        }
    } else if !state.classic_mode
        && parsed
            .as_ref()
            .is_some_and(|p| is_gssv_auth_request(p, method))
    {
        if let Some(ip) = &state.bypass_ip {
            upsert_header(&mut headers, FORWARDED_FOR_HEADER, ip.clone());
            return FetchAction::ContinueWithHeaders(headers);
        }
    }

    FetchAction::ContinueUnchanged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_state() -> NetInterceptState {
        NetInterceptState {
            block_telemetry: true,
            bypass_ip: Some("143.244.47.65".to_string()),
            classic_mode: false,
            classic_migration_url: None,
        }
    }

    #[test]
    fn telemetry_blocked_with_cors_echo() {
        let state = default_state();
        let mut limiter = ClassicRedirectLimiter::default();
        let action = decide_request(
            &state,
            &mut limiter,
            "https://events.data.microsoft.com/OneCollector/1.0/",
            "POST",
            "Fetch",
            false,
            vec![("Origin".to_string(), "https://play.xbox.com".to_string())],
        );
        match action {
            FetchAction::FulfillTelemetryBlock { headers, body_b64 } => {
                assert_eq!(body_b64, TELEMETRY_BLOCK_BODY_B64);
                assert!(headers.iter().any(
                    |(k, v)| k == "Access-Control-Allow-Origin" && v == "https://play.xbox.com"
                ));
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn classic_mode_aborts_play_xbox_redirect_and_injects_oculus_ua() {
        let state = NetInterceptState {
            block_telemetry: true,
            bypass_ip: Some("143.244.47.65".to_string()),
            classic_mode: true,
            classic_migration_url: Some(
                "https://play.xbox.com/migration/clear?returnUrl=x".to_string(),
            ),
        };
        let mut limiter = ClassicRedirectLimiter::default();

        let redirect = decide_request(
            &state,
            &mut limiter,
            "https://play.xbox.com/es-es",
            "GET",
            "Document",
            true,
            vec![],
        );
        assert_eq!(
            redirect,
            FetchAction::AbortAndNavigateClassic(
                "https://play.xbox.com/migration/clear?returnUrl=x".to_string()
            )
        );

        let ua_action = decide_request(
            &state,
            &mut limiter,
            "https://www.xbox.com/es-ES/play",
            "GET",
            "Document",
            true,
            vec![(
                "User-Agent".to_string(),
                "Mozilla/5.0 Chrome/159".to_string(),
            )],
        );
        match ua_action {
            FetchAction::ContinueWithHeaders(headers) => {
                assert!(headers
                    .iter()
                    .any(|(k, v)| k == "User-Agent" && v.contains("OculusBrowser VR")));
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn iris_is_allowed_in_modern_mode_and_blocked_in_classic_mode() {
        let mut state = default_state();
        let mut limiter = ClassicRedirectLimiter::default();

        assert_eq!(
            decide_request(
                &state,
                &mut limiter,
                "https://arc.msn.com/v4/api/selection",
                "GET",
                "Fetch",
                false,
                vec![]
            ),
            FetchAction::ContinueUnchanged
        );

        state.classic_mode = true;
        assert!(matches!(
            decide_request(
                &state,
                &mut limiter,
                "https://arc.msn.com/v4/api/selection",
                "GET",
                "Fetch",
                false,
                vec![]
            ),
            FetchAction::FulfillTelemetryBlock { .. }
        ));
    }
}
