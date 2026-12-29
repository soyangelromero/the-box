//! Microsoft OAuth2 Device Code and Xbox Live / GSSV authentication.
//!
//! The public API in this module is consumed by the native UI and streaming
//! layers in Wave 2. Raw credentials are never included in error strings or
//! debug output.

#![allow(dead_code)]

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::types::{AuthSession, DeviceCodePrompt, StreamingRegion};

const CLIENT_ID: &str = "1f907974-e22b-4810-a9de-d9647380c97e";
const MSA_SCOPE: &str = "xboxlive.signin openid profile offline_access";
const DEVICE_CODE_URL: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/devicecode";
const TOKEN_URL: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/token";
const MSAL_TOKEN_URL: &str = "https://login.live.com/oauth20_token.srf";
const MSAL_TRANSFER_SCOPE: &str =
    "service::http://Passport.NET/purpose::PURPOSE_XBOX_CLOUD_CONSOLE_TRANSFER_TOKEN";
const XBL_AUTH_URL: &str = "https://user.auth.xboxlive.com/user/authenticate";
const XSTS_AUTH_URL: &str = "https://xsts.auth.xboxlive.com/xsts/authorize";
const GSSV_XSTS_RELYING_PARTY: &str = "http://gssv.xboxlive.com/";
const GAMERTAG_XSTS_RELYING_PARTY: &str = "http://xboxlive.com";
const XHOME_FALLBACK_HOST: &str = "https://xhome.gssv-play-prod.xboxlive.com";
pub(crate) const DESKTOP_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

/// MSA OAuth tokens persisted between launches.
#[derive(Clone, Serialize, Deserialize)]
pub struct StoredMsaTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_unix: u64,
    pub scope: String,
}

impl fmt::Debug for StoredMsaTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredMsaTokens")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("expires_at_unix", &self.expires_at_unix)
            .field("scope", &self.scope)
            .finish()
    }
}

/// Result of polling the Microsoft device code token endpoint once.
#[derive(Debug, Clone)]
pub enum PollResult {
    Pending,
    SlowDown,
    Authorized(StoredMsaTokens),
    Expired,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn is_token_expired_at(expires_at_unix: u64, now_unix: u64) -> bool {
    expires_at_unix <= now_unix.saturating_add(60)
}

fn is_token_expired(expires_at_unix: u64) -> bool {
    is_token_expired_at(expires_at_unix, unix_now())
}

/// Path of the persisted native MSA token file.
pub fn tokens_file_path() -> PathBuf {
    crate::config::app_data_dir().join("native-tokens.json")
}

/// Returns `true` when a saved token file exists.
pub fn has_saved_tokens() -> bool {
    tokens_file_path().is_file()
}

/// Loads the saved MSA tokens from disk.
pub fn load_tokens() -> Result<StoredMsaTokens, String> {
    let path = tokens_file_path();
    let raw = std::fs::read_to_string(&path)
        .map_err(|err| format!("Failed to read saved Xbox tokens: {err}"))?;
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    serde_json::from_str(raw).map_err(|_| "Saved Xbox tokens file is invalid".to_string())
}

/// Saves the MSA tokens to disk with owner-only permissions.
fn save_tokens_to_path(path: &Path, tokens: &StoredMsaTokens) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)
            .map_err(|err| format!("Failed to prepare token directory: {err}"))?;
    }
    let json = serde_json::to_string(tokens)
        .map_err(|err| format!("Failed to serialize Xbox tokens: {err}"))?;
    write_private_atomic(path, json.as_bytes())
        .map_err(|err| format!("Failed to save Xbox tokens: {err}"))
}

/// Saves the MSA tokens to disk with owner-only permissions.
pub fn save_tokens(tokens: &StoredMsaTokens) -> Result<(), String> {
    save_tokens_to_path(&tokens_file_path(), tokens)
}

fn clear_tokens_at(path: &Path) -> Result<(), String> {
    let tmp = crate::atomic_file::tmp_path(path);
    let _ = std::fs::remove_file(&tmp);
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => {
            // Best effort: wipe the credentials even if the file must stay.
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(path);
            Err(format!("Failed to remove saved Xbox tokens: {err}"))
        }
    }
}

/// Removes the persisted token file, ignoring a missing file.
pub fn clear_tokens() -> Result<(), String> {
    clear_tokens_at(&tokens_file_path())
}

struct AuthState {
    generation: u64,
}

/// Cloneable coordinator that guards token persistence against stale
/// authentication workers and serializes concurrent refresh attempts.
#[derive(Clone)]
pub struct AuthCoordinator {
    state: Arc<Mutex<AuthState>>,
    auth_gate: Arc<Mutex<()>>,
    token_path: Option<PathBuf>,
}

impl Default for AuthCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl AuthCoordinator {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(AuthState { generation: 0 })),
            auth_gate: Arc::new(Mutex::new(())),
            token_path: None,
        }
    }

    #[cfg(test)]
    fn with_token_path(path: PathBuf) -> Self {
        Self {
            state: Arc::new(Mutex::new(AuthState { generation: 0 })),
            auth_gate: Arc::new(Mutex::new(())),
            token_path: Some(path),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, AuthState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_auth_gate(&self) -> MutexGuard<'_, ()> {
        self.auth_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn token_path(&self) -> PathBuf {
        self.token_path.clone().unwrap_or_else(tokens_file_path)
    }

    pub fn generation(&self) -> u64 {
        self.lock_state().generation
    }

    pub fn invalidate(&self) -> u64 {
        let mut state = self.lock_state();
        state.generation = state.generation.wrapping_add(1);
        state.generation
    }

    pub fn save_tokens_checked(
        &self,
        expected_gen: u64,
        tokens: &StoredMsaTokens,
    ) -> Result<bool, String> {
        let state = self.lock_state();
        if state.generation != expected_gen {
            return Ok(false);
        }
        save_tokens_to_path(&self.token_path(), tokens)?;
        Ok(true)
    }

    pub fn clear(&self) -> Result<(), String> {
        let mut state = self.lock_state();
        state.generation = state.generation.wrapping_add(1);
        clear_tokens_at(&self.token_path())
    }

    /// What the service that manages the consoles takes as identification.
    pub fn console_authorization(&self, expected_gen: u64) -> Result<Option<String>, String> {
        let _gate = self.lock_auth_gate();
        if self.generation() != expected_gen {
            return Ok(None);
        }
        let Some(tokens) = fresh_tokens(Some((self, expected_gen)))? else {
            return Ok(None);
        };
        let agent = build_http_agent();
        let xbl_token = fetch_xbl_token(&agent, &tokens.access_token)?;
        let xsts = fetch_xsts_token(&agent, &xbl_token, GAMERTAG_XSTS_RELYING_PARTY)?;
        let hash = xsts
            .user_hash
            .ok_or_else(|| "Xbox authorization did not say who the user is".to_string())?;
        Ok(Some(format!("XBL3.0 x={hash};{}", xsts.token)))
    }

    pub fn authenticate_from_store_checked(
        &self,
        expected_gen: u64,
        bypass_ip: Option<&str>,
        preferred_region: &str,
    ) -> Result<Option<AuthSession>, String> {
        if self.generation() != expected_gen {
            return Ok(None);
        }
        let _gate = self.lock_auth_gate();
        if self.generation() != expected_gen {
            return Ok(None);
        }
        match authenticate_from_store_inner(bypass_ip, preferred_region, Some((self, expected_gen)))
        {
            Ok(Some(session)) => {
                if self.generation() == expected_gen {
                    Ok(Some(session))
                } else {
                    Ok(None)
                }
            }
            Ok(None) => Ok(None),
            Err(err) => {
                if self.generation() == expected_gen {
                    Err(err)
                } else {
                    Ok(None)
                }
            }
        }
    }
}

fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    if dir.exists() {
        return Ok(());
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = crate::atomic_file::tmp_path(path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.flush()?;
    drop(file);
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Creates a ureq agent with a global timeout and rustls TLS.
pub(crate) fn build_http_agent() -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .build();
    ureq::config::Config::builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .http_status_as_error(false)
        .tls_config(tls)
        .build()
        .new_agent()
}

fn encode_form(pairs: &[(&str, &str)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in pairs {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

fn post_form(
    agent: &ureq::Agent,
    url: &str,
    body: &str,
    context: &str,
) -> Result<(u16, String), String> {
    let mut response = agent
        .post(url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .send(body)
        .map_err(|err| format!("{context} request failed: {err}"))?;
    let status = response.status().as_u16();
    let raw = response
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("Failed to read {context} response: {err}"))?;
    Ok((status, raw))
}

fn oauth_error_code(raw: &str) -> Option<String> {
    let value: Value = serde_json::from_str(raw).ok()?;
    value
        .get("error")
        .and_then(Value::as_str)
        .filter(|code| !code.is_empty())
        .map(str::to_string)
}

fn required_string(value: &Value, key: &str) -> Result<String, String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("Response did not include {key}"))
}

/// Reads a JSON field that may be sent as a number or a numeric string.
fn json_seconds(value: &Value, key: &str) -> Option<u64> {
    match value.get(key)? {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn parse_token_response(
    raw: &str,
    fallback_refresh_token: Option<&str>,
) -> Result<StoredMsaTokens, String> {
    let value: Value =
        serde_json::from_str(raw).map_err(|_| "Token response was not valid JSON".to_string())?;
    let access_token = value
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| "Token response did not include an access token".to_string())?
        .to_string();
    let refresh_token = value
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .or_else(|| fallback_refresh_token.map(str::to_string))
        .ok_or_else(|| "Token response did not include a refresh token".to_string())?;
    let expires_in = json_seconds(&value, "expires_in").unwrap_or(3600);
    let scope = value
        .get("scope")
        .and_then(Value::as_str)
        .filter(|scope| !scope.is_empty())
        .unwrap_or(MSA_SCOPE)
        .to_string();
    Ok(StoredMsaTokens {
        access_token,
        refresh_token,
        expires_at_unix: unix_now().saturating_add(expires_in),
        scope,
    })
}

/// Starts the Microsoft device code authorization flow.
pub fn start_device_code_auth() -> Result<DeviceCodePrompt, String> {
    let agent = build_http_agent();
    let body =
        format!("client_id={CLIENT_ID}&scope=xboxlive.signin%20openid%20profile%20offline_access");
    let (status, raw) = post_form(&agent, DEVICE_CODE_URL, &body, "Device code")?;
    if !(200..300).contains(&status) {
        let detail = oauth_error_code(&raw).unwrap_or_else(|| format!("HTTP {status}"));
        return Err(format!("Device code request failed: {detail}"));
    }
    let value: Value = serde_json::from_str(&raw)
        .map_err(|_| "Device code response was not valid JSON".to_string())?;
    let user_code = required_string(&value, "user_code")?;
    let device_code = required_string(&value, "device_code")?;
    let verification_uri = value
        .get("verification_uri")
        .or_else(|| value.get("verification_url"))
        .and_then(Value::as_str)
        .filter(|uri| !uri.is_empty())
        .ok_or_else(|| "Device code response did not include a verification URI".to_string())?
        .to_string();
    let expires_in = json_seconds(&value, "expires_in").unwrap_or(900);
    let interval = value.get("interval").and_then(Value::as_u64).unwrap_or(5);
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .filter(|message| !message.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Open {verification_uri} and enter code {user_code}"));
    Ok(DeviceCodePrompt {
        user_code,
        device_code,
        verification_uri,
        expires_in,
        interval,
        message,
    })
}

fn parse_device_poll_error(raw: &str) -> Result<PollResult, String> {
    match oauth_error_code(raw).as_deref() {
        Some("authorization_pending") => Ok(PollResult::Pending),
        Some("slow_down") => Ok(PollResult::SlowDown),
        Some("expired_token") => Ok(PollResult::Expired),
        Some(code) => Err(format!("Device auth error: {code}")),
        None => Err("Device auth error: invalid response".to_string()),
    }
}

/// Whether a device-code poll failure is worth retrying: network trouble or an
/// unreadable response, never an explicit OAuth error code.
pub fn is_transient_poll_error(message: &str) -> bool {
    message.starts_with("Device auth poll request failed")
        || message.starts_with("Failed to read Device auth poll response")
        || message == "Device auth error: invalid response"
}

/// Polls the device code token endpoint once.
pub fn poll_device_code_once(device_code: &str) -> Result<PollResult, String> {
    let agent = build_http_agent();
    let body = encode_form(&[
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ("client_id", CLIENT_ID),
        ("device_code", device_code),
    ]);
    let (status, raw) = post_form(&agent, TOKEN_URL, &body, "Device auth poll")?;
    if status == 200 {
        let tokens = parse_token_response(&raw, None)?;
        return Ok(PollResult::Authorized(tokens));
    }
    parse_device_poll_error(&raw)
}

/// Refreshes the saved MSA tokens using a refresh token.
pub fn refresh_msa_token(refresh_token: &str) -> Result<StoredMsaTokens, String> {
    let agent = build_http_agent();
    let body = encode_form(&[
        ("client_id", CLIENT_ID),
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
        ("scope", MSA_SCOPE),
    ]);
    let (status, raw) = post_form(&agent, TOKEN_URL, &body, "MSA token refresh")?;
    if !(200..300).contains(&status) {
        let detail = oauth_error_code(&raw).unwrap_or_else(|| format!("HTTP {status}"));
        return Err(format!("MSA token refresh failed: {detail}"));
    }
    parse_token_response(&raw, Some(refresh_token))
}

/// Whether a session restore failed because the saved refresh token is no
/// longer valid, so retrying cannot help.
pub fn is_expired_grant(message: &str) -> bool {
    message.contains("MSA token refresh failed: invalid_grant")
}

/// Fetches the MSAL transfer token (LPT) used for console cloud play.
pub fn fetch_msal_transfer_token(refresh_token: &str) -> Result<String, String> {
    let agent = build_http_agent();
    let body = encode_form(&[
        ("client_id", CLIENT_ID),
        ("scope", MSAL_TRANSFER_SCOPE),
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
    ]);
    let (status, raw) = post_form(&agent, MSAL_TOKEN_URL, &body, "Xbox console transfer token")?;
    if !(200..300).contains(&status) {
        let detail = oauth_error_code(&raw).unwrap_or_else(|| format!("HTTP {status}"));
        return Err(format!("Xbox console transfer token failed: {detail}"));
    }
    let value: Value = serde_json::from_str(&raw)
        .map_err(|_| "Transfer token response was not valid JSON".to_string())?;
    value
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "Transfer token response did not include an access token".to_string())
}

fn extract_xerr(value: &Value) -> Option<u64> {
    let xerr = value.get("XErr")?;
    xerr.as_u64()
        .or_else(|| xerr.as_str().and_then(|raw| raw.parse::<u64>().ok()))
}

fn xbox_auth_error(value: &Value, status: u16) -> String {
    if let Some(code) = extract_xerr(value) {
        let detail = match code {
            2148916233 => {
                "This Microsoft account does not have an Xbox profile. Sign in at xbox.com to create one."
            }
            2148916235 => "Xbox Live is not available in this account's country or region.",
            2148916227 => "This Xbox account has been suspended or banned.",
            2148916236 | 2148916237 => {
                "This account requires adult verification (Microsoft family settings)."
            }
            2148916238 => {
                "Child accounts must be added to a Microsoft family by an adult before signing in."
            }
            _ => "Xbox Live rejected the sign-in.",
        };
        return format!("{detail} (XErr {code})");
    }
    let message = value
        .get("Message")
        .and_then(Value::as_str)
        .filter(|message| !message.is_empty() && message.chars().count() <= 160);
    match message {
        Some(message) => format!("Xbox authorization failed with HTTP {status}: {message}"),
        None => format!("Xbox authorization failed with HTTP {status}"),
    }
}

fn post_xbox_json(
    agent: &ureq::Agent,
    url: &str,
    payload: &Value,
    xsts: bool,
    context: &str,
) -> Result<(u16, Value), String> {
    let body = serde_json::to_string(payload)
        .map_err(|err| format!("Failed to encode {context} request: {err}"))?;
    let mut request = agent
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("x-xbl-contract-version", "1")
        .header("Cache-Control", "no-cache")
        .header("Origin", "https://www.xbox.com")
        .header("Referer", "https://www.xbox.com/");
    if xsts {
        request = request
            .header("ms-cv", "0")
            .header("User-Agent", DESKTOP_USER_AGENT);
    }
    let mut response = request
        .send(body.as_str())
        .map_err(|err| format!("{context} request failed: {err}"))?;
    let status = response.status().as_u16();
    let raw = response
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("Failed to read {context} response: {err}"))?;
    let value: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    Ok((status, value))
}

fn fetch_xbl_token(agent: &ureq::Agent, msa_access_token: &str) -> Result<String, String> {
    let payload = json!({
        "Properties": {
            "AuthMethod": "RPS",
            "RpsTicket": format!("d={msa_access_token}"),
            "SiteName": "user.auth.xboxlive.com"
        },
        "RelyingParty": "http://auth.xboxlive.com",
        "TokenType": "JWT"
    });
    let (status, value) = post_xbox_json(
        agent,
        XBL_AUTH_URL,
        &payload,
        false,
        "Xbox Live authentication",
    )?;
    if !(200..300).contains(&status) {
        return Err(xbox_auth_error(&value, status));
    }
    value
        .get("Token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "Xbox Live authentication did not return a token".to_string())
}

struct XstsAuth {
    token: String,
    /// Goes next to the token in the services that are not of streaming.
    user_hash: Option<String>,
    gamertag: Option<String>,
}

fn fetch_xsts_token(
    agent: &ureq::Agent,
    xbl_token: &str,
    relying_party: &str,
) -> Result<XstsAuth, String> {
    let payload = json!({
        "Properties": {
            "SandboxId": "RETAIL",
            "UserTokens": [xbl_token]
        },
        "RelyingParty": relying_party,
        "TokenType": "JWT"
    });
    let (status, value) =
        post_xbox_json(agent, XSTS_AUTH_URL, &payload, true, "Xbox authorization")?;
    if !(200..300).contains(&status) {
        return Err(xbox_auth_error(&value, status));
    }
    let token = value
        .get("Token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "Xbox authorization did not return a token".to_string())?;
    let gamertag = value
        .pointer("/DisplayClaims/xui/0/gtg")
        .and_then(Value::as_str)
        .filter(|gamertag| !gamertag.is_empty())
        .map(str::to_string);
    let user_hash = value
        .pointer("/DisplayClaims/xui/0/uhs")
        .and_then(Value::as_str)
        .filter(|hash| !hash.is_empty())
        .map(str::to_string);
    Ok(XstsAuth {
        token,
        user_hash,
        gamertag,
    })
}

struct GssvLogin {
    token: String,
    regions: Vec<StreamingRegion>,
    duration_seconds: Option<u64>,
}

fn parse_duration_seconds(value: &Value) -> Option<u64> {
    let field = value
        .get("durationInSeconds")
        .or_else(|| value.pointer("/offeringSettings/durationInSeconds"))?;
    match field {
        Value::Number(number) => number.as_u64().or_else(|| {
            let seconds = number.as_f64()?;
            (seconds >= 0.0 && seconds.is_finite()).then_some(seconds as u64)
        }),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn gssv_expiry(now_unix: u64, duration_seconds: Option<u64>) -> Option<u64> {
    duration_seconds.map(|duration| now_unix.saturating_add(duration))
}

fn parse_streaming_regions(value: &Value) -> Vec<StreamingRegion> {
    let array = value
        .pointer("/offeringSettings/regions")
        .and_then(Value::as_array)
        .or_else(|| value.get("regions").and_then(Value::as_array));
    let Some(array) = array else {
        return Vec::new();
    };
    array
        .iter()
        .filter_map(|region| {
            let name = region.get("name").and_then(Value::as_str)?.to_string();
            let base_uri = region
                .get("baseUri")
                .and_then(Value::as_str)
                .filter(|uri| !uri.is_empty())?
                .to_string();
            let is_default = region
                .get("isDefault")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(StreamingRegion {
                name,
                base_uri,
                is_default,
            })
        })
        .collect()
}

fn gssv_login(
    agent: &ureq::Agent,
    offering: &str,
    xsts_token: &str,
    bypass_ip: Option<&str>,
) -> Result<GssvLogin, String> {
    let url = format!("https://{offering}.gssv-play-prod.xboxlive.com/v2/login/user");
    let payload = json!({
        "token": xsts_token,
        "offeringId": offering
    });
    let body = serde_json::to_string(&payload)
        .map_err(|err| format!("Failed to encode GSSV {offering} login request: {err}"))?;
    let mut request = agent
        .post(url.as_str())
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("Cache-Control", "no-store, must-revalidate, no-cache")
        .header("x-gssv-client", "XboxComBrowser")
        .header("User-Agent", DESKTOP_USER_AGENT);
    let forwarded_ip = if offering == "xhome" {
        None
    } else {
        bypass_ip.map(str::trim).filter(|ip| !ip.is_empty())
    };
    if let Some(ip) = forwarded_ip {
        request = request.header("X-Forwarded-For", ip);
    }
    let mut response = request
        .send(body.as_str())
        .map_err(|err| format!("GSSV {offering} login request failed: {err}"))?;
    let status = response.status().as_u16();
    let raw = response
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("Failed to read GSSV {offering} login response: {err}"))?;
    if !(200..300).contains(&status) {
        return Err(format!("GSSV {offering} login failed with HTTP {status}"));
    }
    let value: Value = serde_json::from_str(&raw)
        .map_err(|_| format!("GSSV {offering} login response was not valid JSON"))?;
    let token = value
        .get("gsToken")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("GSSV {offering} login did not return a token"))?;
    let regions = parse_streaming_regions(&value);
    let duration_seconds = parse_duration_seconds(&value);
    Ok(GssvLogin {
        token,
        regions,
        duration_seconds,
    })
}

/// Transport failures and server-side outages, as opposed to a rejection of
/// the account itself.
fn is_network_login_error(error: &str) -> bool {
    error.contains("login request failed")
        || error.starts_with("Failed to read GSSV")
        || error.contains("failed with HTTP 5")
        || error.ends_with("failed with HTTP 408")
        || error.ends_with("failed with HTTP 429")
}

fn streaming_login_error(xhome_error: &str, xcloud_error: &str) -> String {
    let summary = if is_network_login_error(xhome_error) || is_network_login_error(xcloud_error) {
        crate::i18n::tr(
            "No se pudo contactar con los servicios de Xbox. Revisa tu conexión e inténtalo de nuevo.",
            "Could not reach the Xbox services. Check your connection and try again.",
            "Não foi possível contatar os serviços do Xbox. Verifique sua conexão e tente novamente.",
        )
    } else {
        crate::i18n::tr(
            "El streaming de Xbox no está disponible para esta cuenta.",
            "Xbox streaming is not available for this account.",
            "O streaming do Xbox não está disponível para esta conta.",
        )
    };
    format!("{summary} (xHome: {xhome_error}; xCloud: {xcloud_error})")
}

fn region_host(region: &StreamingRegion) -> Option<&str> {
    let host = region.base_uri.trim().trim_end_matches('/');
    (!host.is_empty()).then_some(host)
}

fn select_region(
    regions: &[StreamingRegion],
    preferred_region: &str,
    fallback_host: &str,
) -> (String, Option<String>) {
    let preferred = preferred_region.trim();
    if !preferred.is_empty() && !preferred.eq_ignore_ascii_case("default") {
        if let Some(region) = regions
            .iter()
            .find(|region| region.name.trim().eq_ignore_ascii_case(preferred))
        {
            if let Some(host) = region_host(region) {
                return (host.to_string(), Some(region.name.clone()));
            }
        }
    }
    let default_region = regions
        .iter()
        .filter(|region| region.is_default)
        .find(|region| region_host(region).is_some());
    let selected =
        default_region.or_else(|| regions.iter().find(|region| region_host(region).is_some()));
    if let Some(region) = selected {
        if let Some(host) = region_host(region) {
            return (host.to_string(), Some(region.name.clone()));
        }
    }
    (fallback_host.trim().trim_end_matches('/').to_string(), None)
}

/// Xbox lists regions for Remote Play whose servers are not on the Internet,
/// so a region chosen for the cloud may lead nowhere. The choice stays when its
/// server exists; otherwise the one Xbox assigns by default takes its place.
fn select_home_region(
    regions: &[StreamingRegion],
    preferred_region: &str,
    fallback_host: &str,
    exists: impl Fn(&str) -> bool,
) -> (String, Option<String>) {
    let chosen = select_region(regions, preferred_region, fallback_host);
    if exists(&chosen.0) {
        return chosen;
    }
    let default = select_region(regions, "", fallback_host);
    let others = regions.iter().filter_map(|region| {
        region_host(region).map(|host| (host.to_string(), Some(region.name.clone())))
    });
    std::iter::once(default)
        .chain(others)
        .filter(|candidate| candidate.0 != chosen.0)
        .find(|candidate| exists(&candidate.0))
        // With no network at all, nothing says the choice is wrong.
        .unwrap_or(chosen)
}

fn host_exists(address: &str) -> bool {
    use std::net::ToSocketAddrs;
    url::Url::parse(address)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .is_some_and(|host| {
            (host.as_str(), 443)
                .to_socket_addrs()
                .is_ok_and(|mut found| found.next().is_some())
        })
}

/// Selects a streaming region base URI following the configured preference.
pub fn select_region_host(
    regions: &[StreamingRegion],
    preferred_region: &str,
    fallback_host: &str,
) -> String {
    select_region(regions, preferred_region, fallback_host).0
}

/// Authenticates from the saved MSA tokens and builds a full Xbox session.
pub fn authenticate_from_store(
    bypass_ip: Option<&str>,
    preferred_region: &str,
) -> Result<AuthSession, String> {
    authenticate_from_store_inner(bypass_ip, preferred_region, None)?
        .ok_or_else(|| "Authentication was cancelled".to_string())
}

/// What the Xbox services answer, before choosing a region.
struct SignIn {
    msal_lpt: Result<String, String>,
    gamertag: Option<String>,
    xhome: Result<GssvLogin, String>,
    xcloud: Result<(&'static str, GssvLogin), String>,
}

/// Every step takes around half a second, so those that do not depend on each
/// other go at the same time.
fn sign_in(
    agent: &ureq::Agent,
    tokens: &StoredMsaTokens,
    bypass_ip: Option<&str>,
) -> Result<SignIn, String> {
    fn finish<T>(step: thread::ScopedJoinHandle<'_, T>) -> Result<T, String> {
        step.join().map_err(|_| "Sign-in step failed".to_string())
    }
    thread::scope(|scope| {
        let msal_lpt = scope.spawn(|| fetch_msal_transfer_token(&tokens.refresh_token));
        let xbl_token = &fetch_xbl_token(agent, &tokens.access_token)?;
        thread::scope(|scope| {
            let profile =
                scope.spawn(|| fetch_xsts_token(agent, xbl_token, GAMERTAG_XSTS_RELYING_PARTY));
            let gssv_xsts = fetch_xsts_token(agent, xbl_token, GSSV_XSTS_RELYING_PARTY)?;
            let xhome = {
                let token = gssv_xsts.token.clone();
                scope.spawn(move || gssv_login(agent, "xhome", &token, bypass_ip))
            };
            let xcloud = xcloud_login(agent, &gssv_xsts.token, bypass_ip);
            let profile = finish(profile)?.ok().and_then(|auth| auth.gamertag);
            Ok(SignIn {
                msal_lpt: finish(msal_lpt)?,
                gamertag: profile.or(gssv_xsts.gamertag),
                xhome: finish(xhome)?,
                xcloud,
            })
        })
    })
}

fn xcloud_login(
    agent: &ureq::Agent,
    token: &str,
    bypass_ip: Option<&str>,
) -> Result<(&'static str, GssvLogin), String> {
    let login = |offering| gssv_login(agent, offering, token, bypass_ip);
    login("xgpuweb")
        .map(|found| ("xgpuweb", found))
        .or_else(|primary| match login("xgpuwebf2p") {
            Ok(found) => Ok(("xgpuwebf2p", found)),
            // Keep a network failure over the fallback's eligibility answer.
            Err(fallback) if !is_network_login_error(&primary) => Err(fallback),
            Err(_) => Err(primary),
        })
}

/// The saved tokens, renewed if they are about to expire.
fn fresh_tokens(
    coordinator: Option<(&AuthCoordinator, u64)>,
) -> Result<Option<StoredMsaTokens>, String> {
    let mut tokens = load_tokens()?;
    if is_token_expired(tokens.expires_at_unix) {
        let refreshed = refresh_msa_token(&tokens.refresh_token)?;
        match coordinator {
            Some((coord, expected_gen)) => {
                if !coord.save_tokens_checked(expected_gen, &refreshed)? {
                    return Ok(None);
                }
            }
            None => save_tokens(&refreshed)?,
        }
        tokens = refreshed;
    }
    if let Some((coord, expected_gen)) = coordinator {
        if coord.generation() != expected_gen {
            return Ok(None);
        }
    }
    Ok(Some(tokens))
}

fn authenticate_from_store_inner(
    bypass_ip: Option<&str>,
    preferred_region: &str,
    coordinator: Option<(&AuthCoordinator, u64)>,
) -> Result<Option<AuthSession>, String> {
    let Some(tokens) = fresh_tokens(coordinator)? else {
        return Ok(None);
    };
    let agent = build_http_agent();
    let SignIn {
        msal_lpt,
        gamertag,
        xhome,
        xcloud,
    } = sign_in(&agent, &tokens, bypass_ip)?;
    let (msal_lpt, msal_lpt_error) = match msal_lpt {
        Ok(token) => (Some(token), None),
        Err(err) => (None, Some(err)),
    };
    let (xhome_login, xhome_error) = match xhome {
        Ok(login) => (Some(login), None),
        Err(err) => (None, Some(err)),
    };
    let (xhome_token, xhome_host, xhome_resolved_region, xhome_expires_at) = match xhome_login {
        Some(login) => {
            let (host, region) = select_home_region(
                &login.regions,
                preferred_region,
                XHOME_FALLBACK_HOST,
                host_exists,
            );
            let expires_at = gssv_expiry(unix_now(), login.duration_seconds);
            let GssvLogin { token, .. } = login;
            (Some(token), host, region, expires_at)
        }
        None => (None, XHOME_FALLBACK_HOST.to_string(), None, None),
    };

    let (xcloud_login, xcloud_error) = match xcloud {
        Ok(login) => (Some(login), None),
        Err(err) => (None, Some(err)),
    };

    let xhome_network_error =
        xhome_token.is_none() && xhome_error.as_deref().is_some_and(is_network_login_error);
    let xcloud_network_error =
        xcloud_login.is_none() && xcloud_error.as_deref().is_some_and(is_network_login_error);

    if xhome_token.is_none() && xcloud_login.is_none() {
        return Err(streaming_login_error(
            xhome_error.as_deref().unwrap_or("unknown"),
            xcloud_error.as_deref().unwrap_or("unknown"),
        ));
    }

    let (xcloud_token, xcloud_host, xcloud_regions, xcloud_resolved_region, xcloud_expires_at) =
        match xcloud_login {
            Some((offering, login)) => {
                let fallback_host = format!("https://{offering}.gssv-play-prod.xboxlive.com");
                let (host, region) =
                    select_region(&login.regions, preferred_region, &fallback_host);
                let expires_at = gssv_expiry(unix_now(), login.duration_seconds);
                let GssvLogin { token, regions, .. } = login;
                (Some(token), Some(host), regions, region, expires_at)
            }
            None => (None, None, Vec::new(), None, None),
        };
    let resolved_region = xcloud_resolved_region.or(xhome_resolved_region);

    if let Some((coord, expected_gen)) = coordinator {
        if coord.generation() != expected_gen {
            return Ok(None);
        }
    }

    Ok(Some(AuthSession {
        gamertag,
        resolved_region,
        xcloud_token,
        xcloud_host,
        xcloud_expires_at,
        xcloud_regions,
        xhome_token,
        xhome_host,
        xhome_expires_at,
        msal_lpt,
        msal_lpt_error,
        xcloud_network_error,
        xhome_network_error,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_invalid_grant_counts_as_expired_session() {
        assert!(is_expired_grant("MSA token refresh failed: invalid_grant"));
        assert!(!is_expired_grant("MSA token refresh failed: HTTP 503"));
        assert!(!is_expired_grant(
            "MSA token refresh request failed: timed out"
        ));
    }

    #[test]
    fn token_expiry_uses_sixty_second_margin() {
        let now = 1_700_000_000;
        assert!(is_token_expired_at(now, now));
        assert!(is_token_expired_at(now + 60, now));
        assert!(!is_token_expired_at(now + 61, now));

        assert!(is_token_expired(unix_now().saturating_sub(1)));
        assert!(!is_token_expired(unix_now().saturating_add(3600)));
    }

    #[test]
    fn select_region_host_handles_preference_default_and_fallback() {
        let regions = [
            StreamingRegion {
                name: "eastus".to_string(),
                base_uri: "https://eastus.example.com/".to_string(),
                is_default: false,
            },
            StreamingRegion {
                name: "westus".to_string(),
                base_uri: "https://westus.example.com/".to_string(),
                is_default: true,
            },
        ];

        assert_eq!(
            select_region_host(&regions, "eastus", "https://fallback.example.com"),
            "https://eastus.example.com"
        );
        assert_eq!(
            select_region_host(&regions, "EASTUS", "https://fallback.example.com"),
            "https://eastus.example.com"
        );
        assert_eq!(
            select_region_host(&regions, "default", "https://fallback.example.com"),
            "https://westus.example.com"
        );
        assert_eq!(
            select_region_host(&regions, "", "https://fallback.example.com"),
            "https://westus.example.com"
        );
        assert_eq!(
            select_region_host(&regions, "unknown", "https://fallback.example.com"),
            "https://westus.example.com"
        );
        assert_eq!(
            select_region_host(&[], "default", "https://fallback.example.com"),
            "https://fallback.example.com"
        );

        let no_default = [StreamingRegion {
            name: "japaneast".to_string(),
            base_uri: "https://jp.example.com///".to_string(),
            is_default: false,
        }];
        assert_eq!(
            select_region_host(&no_default, "default", "https://fallback.example.com"),
            "https://jp.example.com"
        );
    }

    #[test]
    fn stored_tokens_serde_roundtrip_redacts_debug() {
        let tokens = StoredMsaTokens {
            access_token: "secret-access-value".to_string(),
            refresh_token: "secret-refresh-value".to_string(),
            expires_at_unix: 1_700_000_000,
            scope: MSA_SCOPE.to_string(),
        };
        let json = serde_json::to_string(&tokens).unwrap();
        let restored: StoredMsaTokens = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.access_token, tokens.access_token);
        assert_eq!(restored.refresh_token, tokens.refresh_token);
        assert_eq!(restored.expires_at_unix, tokens.expires_at_unix);
        assert_eq!(restored.scope, tokens.scope);

        let debug = format!("{tokens:?}");
        assert!(!debug.contains("secret-access-value"));
        assert!(!debug.contains("secret-refresh-value"));
    }

    #[test]
    fn poll_error_mapping_covers_device_flow_codes() {
        assert!(matches!(
            parse_device_poll_error(r#"{"error":"authorization_pending"}"#),
            Ok(PollResult::Pending)
        ));
        assert!(matches!(
            parse_device_poll_error(r#"{"error":"slow_down"}"#),
            Ok(PollResult::SlowDown)
        ));
        assert!(matches!(
            parse_device_poll_error(r#"{"error":"expired_token"}"#),
            Ok(PollResult::Expired)
        ));
        let unknown = parse_device_poll_error(r#"{"error":"invalid_grant"}"#).unwrap_err();
        assert_eq!(unknown, "Device auth error: invalid_grant");
        assert!(parse_device_poll_error("not json").is_err());
    }

    #[test]
    fn parse_streaming_regions_reads_offering_settings() {
        let value = json!({
            "offeringSettings": {
                "regions": [
                    {
                        "name": "eastus",
                        "baseUri": "https://eastus.example.com",
                        "isDefault": true
                    },
                    {
                        "name": "westus",
                        "baseUri": "https://westus.example.com",
                        "isDefault": false
                    }
                ]
            }
        });
        let regions = parse_streaming_regions(&value);
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0].name, "eastus");
        assert_eq!(regions[0].base_uri, "https://eastus.example.com");
        assert!(regions[0].is_default);
        assert!(!regions[1].is_default);
        assert!(parse_streaming_regions(&json!({})).is_empty());
    }

    #[test]
    fn coordinator_clear_bumps_generation_and_rejects_stale_save() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "the-box-auth-test-{}-{unique}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let coordinator = AuthCoordinator::with_token_path(path.clone());
        let generation = coordinator.generation();
        assert_eq!(generation, 0);
        let tokens = StoredMsaTokens {
            access_token: "fake-access-value".to_string(),
            refresh_token: "fake-refresh-value".to_string(),
            expires_at_unix: unix_now().saturating_add(3600),
            scope: MSA_SCOPE.to_string(),
        };
        assert!(coordinator
            .save_tokens_checked(generation, &tokens)
            .unwrap());
        assert!(path.exists());
        coordinator.clear().unwrap();
        assert_eq!(coordinator.generation(), generation + 1);
        assert!(!path.exists());
        assert!(!coordinator
            .save_tokens_checked(generation, &tokens)
            .unwrap());
        assert!(!path.exists());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn clear_tokens_reports_a_failed_removal_and_wipes_the_file() {
        use std::os::unix::fs::PermissionsExt;

        // Root ignores directory permissions, so the removal cannot fail.
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "the-box-auth-readonly-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("tokens.json");
        std::fs::write(&path, "fake-credentials").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();

        let result = clear_tokens_at(&path);
        let length = std::fs::metadata(&path).map(|meta| meta.len());

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(result.is_err());
        assert_eq!(length.unwrap(), 0);
    }

    #[test]
    fn auth_session_and_device_code_debug_are_redacted() {
        let session = AuthSession {
            gamertag: Some("PlayerOne".to_string()),
            resolved_region: Some("eastus".to_string()),
            xcloud_token: Some("secret-xcloud-token".to_string()),
            xcloud_host: Some("https://cloud.example.com".to_string()),
            xcloud_expires_at: Some(1_700_003_600),
            xcloud_regions: Vec::new(),
            xhome_token: Some("secret-xhome-token".to_string()),
            xhome_host: "https://home.example.com".to_string(),
            xhome_expires_at: Some(1_700_007_200),
            msal_lpt: Some("secret-lpt-token".to_string()),
            msal_lpt_error: Some("transfer token failed".to_string()),
            xcloud_network_error: false,
            xhome_network_error: false,
        };
        let debug = format!("{session:?}");
        assert!(!debug.contains("secret-xcloud-token"));
        assert!(!debug.contains("secret-xhome-token"));
        assert!(!debug.contains("secret-lpt-token"));
        assert!(debug.contains("eastus"));
        assert!(debug.contains("transfer token failed"));

        let prompt = DeviceCodePrompt {
            user_code: "SECRET-CODE".to_string(),
            device_code: "secret-device-code".to_string(),
            verification_uri: "https://microsoft.com/devicelogin".to_string(),
            expires_in: 900,
            interval: 5,
            message: "secret device message".to_string(),
        };
        let prompt_debug = format!("{prompt:?}");
        assert!(!prompt_debug.contains("SECRET-CODE"));
        assert!(!prompt_debug.contains("secret-device-code"));
        assert!(!prompt_debug.contains("secret device message"));
        assert!(prompt_debug.contains("https://microsoft.com/devicelogin"));
    }

    #[test]
    fn gssv_duration_in_seconds_calculates_expiry() {
        assert_eq!(
            parse_duration_seconds(&json!({ "durationInSeconds": 3600 })),
            Some(3600)
        );
        assert_eq!(
            parse_duration_seconds(&json!({
                "offeringSettings": { "durationInSeconds": "7200" }
            })),
            Some(7200)
        );
        assert_eq!(
            parse_duration_seconds(&json!({ "durationInSeconds": 15.0 })),
            Some(15)
        );
        assert_eq!(parse_duration_seconds(&json!({})), None);
        assert_eq!(gssv_expiry(1_700_000_000, Some(3600)), Some(1_700_003_600));
        assert_eq!(gssv_expiry(1_700_000_000, None), None);
    }

    #[test]
    fn remote_play_leaves_a_region_whose_server_does_not_exist() {
        let region = |name: &str, is_default| StreamingRegion {
            name: name.to_string(),
            base_uri: format!("https://{name}.example.com/"),
            is_default,
        };
        let regions = [
            region("eastus", false),
            region("uksouth", false),
            region("westus2", true),
        ];
        let choose = |live: &[&str]| {
            select_home_region(&regions, "eastus", "https://fallback.example.com", |host| {
                live.iter().any(|name| host.contains(name))
            })
            .1
        };
        assert_eq!(choose(&["eastus", "westus2"]).as_deref(), Some("eastus"));
        assert_eq!(choose(&["uksouth", "westus2"]).as_deref(), Some("westus2"));
        assert_eq!(choose(&["uksouth"]).as_deref(), Some("uksouth"));
        assert_eq!(choose(&[]).as_deref(), Some("eastus"));
        assert!(!host_exists("not an address"));
    }

    #[test]
    fn select_region_extracts_actual_region_name() {
        let regions = [
            StreamingRegion {
                name: "eastus".to_string(),
                base_uri: "https://eastus.example.com/".to_string(),
                is_default: false,
            },
            StreamingRegion {
                name: "westus".to_string(),
                base_uri: "https://westus.example.com/".to_string(),
                is_default: true,
            },
        ];
        let (host, region) = select_region(&regions, "eastus", "https://fallback.example.com");
        assert_eq!(host, "https://eastus.example.com");
        assert_eq!(region.as_deref(), Some("eastus"));

        let (host, region) = select_region(&regions, "unknown", "https://fallback.example.com");
        assert_eq!(host, "https://westus.example.com");
        assert_eq!(region.as_deref(), Some("westus"));

        let (host, region) = select_region(&regions, "default", "https://fallback.example.com");
        assert_eq!(host, "https://westus.example.com");
        assert_eq!(region.as_deref(), Some("westus"));

        let (host, region) = select_region(&[], "eastus", "https://fallback.example.com");
        assert_eq!(host, "https://fallback.example.com");
        assert_eq!(region, None);
    }

    #[test]
    fn expires_in_accepts_numbers_and_numeric_strings() {
        assert_eq!(
            json_seconds(&json!({ "expires_in": 900 }), "expires_in"),
            Some(900)
        );
        assert_eq!(
            json_seconds(&json!({ "expires_in": "900" }), "expires_in"),
            Some(900)
        );
        assert_eq!(
            json_seconds(&json!({ "expires_in": "soon" }), "expires_in"),
            None
        );
    }

    #[test]
    fn login_errors_distinguish_network_from_eligibility() {
        assert!(is_network_login_error(
            "GSSV xhome login request failed: timeout"
        ));
        assert!(is_network_login_error(
            "GSSV xhome login failed with HTTP 503"
        ));
        assert!(!is_network_login_error(
            "GSSV xhome login failed with HTTP 403"
        ));
        assert!(is_transient_poll_error(
            "Device auth poll request failed: reset"
        ));
        assert!(!is_transient_poll_error("Device auth error: access_denied"));
        assert!(!is_transient_poll_error("Device auth error: invalid_grant"));
    }
}
