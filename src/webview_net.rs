//! WebView2 network interception and Chromium flag helpers.
//!
//! The controller attaches lightweight hooks to the WebView2 instance created
//! by `wry`. It can block known telemetry endpoints, inject a spoofed
//! `X-Forwarded-For` header on login requests, and manage document-created
//! init scripts used by the application.

use crate::i18n::tr;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2Environment12, ICoreWebView2Settings4, ICoreWebView2Settings5,
    ICoreWebView2Settings6, ICoreWebView2Settings8, ICoreWebView2SharedBuffer, ICoreWebView2_17,
    ICoreWebView2_19, ICoreWebView2_2, ICoreWebView2_22, ICoreWebView2_3,
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
    COREWEBVIEW2_PERMISSION_KIND, COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ,
    COREWEBVIEW2_PERMISSION_STATE_ALLOW, COREWEBVIEW2_SHARED_BUFFER_ACCESS_READ_ONLY,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH,
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
};
use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler, NavigationStartingEventHandler,
    PermissionRequestedEventHandler, TrySuspendCompletedHandler, WebResourceRequestedEventHandler,
};
use windows::core::{w, Interface, HSTRING, PWSTR};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::SHCreateMemStream;
use wry::WebViewExtWindows;

const TELEMETRY_BLOCK_BODY: &[u8] = br#"{"acc":1,"webResult":{}}"#;

/// Size in bytes of the shared gamepad memory buffer exposed to the page.
const GAMEPAD_SHM_BYTES: u64 = 256;

/// Hosts that are known to receive Microsoft / third-party telemetry.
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

const BASE_CHROMIUM_ARGS: &str = concat!(
    "--autoplay-policy=no-user-gesture-required ",
    "--disable-extensions ",
    "--disable-component-extensions-with-background-pages ",
    "--disable-component-update ",
    "--disable-background-networking ",
    "--disable-sync ",
    "--disable-translate ",
    "--disable-default-apps ",
    "--disable-breakpad ",
    "--disable-crash-reporter ",
    "--disable-in-process-stack-traces ",
    "--disable-speech-api ",
    "--disable-domain-reliability ",
    "--disable-client-side-phishing-detection ",
    "--renderer-process-limit=2 ",
    "--disk-cache-size=268435456 ",
    "--media-cache-size=33554432 ",
    "--no-first-run ",
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,Translate,BackForwardCache,MediaRouter,OptimizationHints,",
    "InterestFeedContentSuggestions,msEdgeSidebarV2,msHubApps,msEdgeCollections,msEdgeShoppingAssistant,",
    "msEdgeWallet,msEdgeMiniMenu,AutofillServerCommunication,PreloadMediaEngagementData,SpareRendererForSitePerProcess",
);

const LOW_LATENCY_CHROMIUM_ARGS: &str = concat!(
    " --ignore-gpu-blocklist",
    " --enable-hardware-overlays=single-fullscreen,single-on-top,underlay",
);

const LOGIN_PATH: &str = "/v2/login/user";
const OFFERINGS_PATH: &str = "/v1/offerings/user";
const FORWARDED_FOR_HEADER: &str = "X-Forwarded-For";
const FORWARDED_HEADER: &str = "Forwarded";
const TERRITORY_COOKIE: &str = "territory";
const EMERALD_HOST: &str = "emerald.xboxservices.com";
/// Microsoft Iris advertising host; blocked with a schema-valid empty body.
const IRIS_HOST: &str = "arc.msn.com";
const DEFAULT_DESKTOP_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

fn append_classic_ua_token(existing: &str) -> String {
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

unsafe fn set_header(
    request: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2WebResourceRequest,
    name: &str,
    value: &str,
) -> windows::core::Result<()> {
    let headers = request.Headers()?;
    let header_name = HSTRING::from(name);
    let header_value = HSTRING::from(value);
    headers.SetHeader(&header_name, &header_value)?;
    Ok(())
}

unsafe fn inject_forwarded_for(
    request: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2WebResourceRequest,
    bypass_ip: &str,
) -> windows::core::Result<()> {
    set_header(request, FORWARDED_FOR_HEADER, bypass_ip)
}

unsafe fn inject_forwarded_rfc7239(
    request: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2WebResourceRequest,
    bypass_ip: &str,
) -> windows::core::Result<()> {
    set_header(
        request,
        FORWARDED_HEADER,
        &format_forwarded_header(bypass_ip),
    )
}

/// Builds the Chromium command-line switches passed to WebView2.
pub fn build_chromium_args(low_latency: bool) -> String {
    if low_latency {
        format!("{BASE_CHROMIUM_ARGS}{LOW_LATENCY_CHROMIUM_ARGS}")
    } else {
        BASE_CHROMIUM_ARGS.to_string()
    }
}

/// Mutable network interception configuration shared with the event handlers.
#[derive(Debug, Clone)]
pub struct NetInterceptState {
    /// Block requests to the hosts listed in [`BLOCKED_TELEMETRY_HOSTS`].
    pub block_telemetry: bool,
    /// Optional IP injected via `X-Forwarded-For` / `Forwarded` on
    /// `play.xbox.com`, `emerald.xboxservices.com` and GSSV auth requests.
    pub bypass_ip: Option<String>,
    /// Whether the app is currently in classic `www.xbox.com` Better xCloud mode.
    pub classic_mode: bool,
    /// `/migration/clear` URL used to send navigations back to the classic
    /// portal. Only consulted while `classic_mode` is enabled.
    pub classic_migration_url: Option<String>,
}

#[derive(Default)]
struct ScriptSlot {
    generation: u64,
    active_ids: Vec<String>,
}

/// Shared memory buffer used to hand gamepad state to the page without IPC copies.
struct GamepadSharedBuffer {
    buffer: ICoreWebView2SharedBuffer,
    ptr: *mut u8,
}

/// Best-effort creation of the shared gamepad buffer.
///
/// Returns `None` when WebView2 does not expose the SharedBuffer APIs, so that
/// hook attachment never fails just because the runtime is too old.
fn create_gamepad_shared_buffer(core: &ICoreWebView2) -> Option<GamepadSharedBuffer> {
    unsafe {
        let webview2 = core.cast::<ICoreWebView2_2>().ok()?;
        let env = webview2.Environment().ok()?;
        let env12 = env.cast::<ICoreWebView2Environment12>().ok()?;
        let buffer = env12.CreateSharedBuffer(GAMEPAD_SHM_BYTES).ok()?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        if buffer.Buffer(&mut ptr).is_err() || ptr.is_null() {
            let _ = buffer.Close();
            return None;
        }
        std::ptr::write_bytes(ptr, 0, GAMEPAD_SHM_BYTES as usize);
        Some(GamepadSharedBuffer { buffer, ptr })
    }
}

/// Live WebView2 network controller.
pub struct WebViewNetController {
    webview: ICoreWebView2,
    net_state: Arc<RwLock<NetInterceptState>>,
    bundle_script: Rc<RefCell<ScriptSlot>>,
    gamepad_shm: Option<GamepadSharedBuffer>,
}

impl WebViewNetController {
    /// Updates the state consulted by the WebResourceRequested handler.
    pub fn update_net_state(
        &self,
        block_telemetry: bool,
        bypass_ip: Option<String>,
        classic_mode: bool,
        classic_migration_url: Option<String>,
    ) {
        let mut state = match self.net_state.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };

        state.block_telemetry = block_telemetry;
        state.bypass_ip = bypass_ip;
        state.classic_mode = classic_mode;
        state.classic_migration_url = classic_migration_url;
    }

    /// Replaces the unified document-start script bundle executed on every new document,
    /// invoking `on_done` once registration finishes.
    pub fn set_document_bundle_then(&mut self, js: &str, on_done: Option<Box<dyn FnOnce()>>) {
        let generation = begin_script_generation(&self.webview, &self.bundle_script);
        add_script(&self.webview, js, &self.bundle_script, generation, on_done);
    }

    /// Returns the raw pointer to the 256-byte shared gamepad memory buffer, if available.
    pub fn gamepad_shm_ptr(&self) -> Option<*mut u8> {
        self.gamepad_shm.as_ref().map(|shm| shm.ptr)
    }

    /// Shares the read-only gamepad memory buffer with the current WebView2 document.
    pub fn post_gamepad_shared_buffer(&self) -> bool {
        let Some(shm) = &self.gamepad_shm else {
            return false;
        };
        let Ok(webview17) = self.webview.cast::<ICoreWebView2_17>() else {
            return false;
        };
        unsafe {
            webview17
                .PostSharedBufferToScript(
                    &shm.buffer,
                    COREWEBVIEW2_SHARED_BUFFER_ACCESS_READ_ONLY,
                    w!(r#"{"type":"the_box_gp_shm"}"#),
                )
                .is_ok()
        }
    }

    /// Sends a lightweight string message directly to `window.chrome.webview`.
    pub fn post_web_message(&self, message: &str) {
        let payload = HSTRING::from(message);
        unsafe {
            let _ = self.webview.PostWebMessageAsString(&payload);
        }
    }

    /// Hints Chromium to lower or restore its memory usage target level.
    pub fn set_low_memory_mode(&self, low: bool) {
        let Ok(webview19) = self.webview.cast::<ICoreWebView2_19>() else {
            return;
        };
        let level = if low {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
        } else {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
        };
        unsafe {
            let _ = webview19.SetMemoryUsageTargetLevel(level);
        }
    }

    /// Requests WebView2 suspension and reports the actual result via `on_done`.
    pub fn try_suspend_then<F: FnOnce(bool) + 'static>(&self, on_done: F) {
        let Ok(webview3) = self.webview.cast::<ICoreWebView2_3>() else {
            on_done(false);
            return;
        };
        let callback_slot = Rc::new(RefCell::new(Some(on_done)));
        let callback_for_handler = Rc::clone(&callback_slot);
        let handler = TrySuspendCompletedHandler::create(Box::new(move |result, success| {
            if let Some(cb) = callback_for_handler.borrow_mut().take() {
                // Suspension succeeded only when the HRESULT is ok and the
                // handler's success flag is true.
                cb(result.is_ok() && success);
            }
            Ok(())
        }));
        if unsafe { webview3.TrySuspend(&handler) }.is_err() {
            if let Some(cb) = callback_slot.borrow_mut().take() {
                cb(false);
            }
        }
    }

    /// Resumes a previously suspended WebView2 instance.
    pub fn resume(&self) {
        let Ok(webview3) = self.webview.cast::<ICoreWebView2_3>() else {
            return;
        };
        unsafe {
            let _ = webview3.Resume();
        }
    }

    /// Best-effort removal of any stale `territory` cookie for `play.xbox.com`.
    pub fn clear_territory_cookie(&self) {
        let Ok(webview2) = self.webview.cast::<ICoreWebView2_2>() else {
            return;
        };
        unsafe {
            let Ok(cookie_manager) = webview2.CookieManager() else {
                return;
            };
            let cookie_name = HSTRING::from(TERRITORY_COOKIE);
            let uri = HSTRING::from("https://play.xbox.com/");
            let _ = cookie_manager.DeleteCookies(&cookie_name, &uri);
        }
    }
}

impl Drop for WebViewNetController {
    fn drop(&mut self) {
        if let Some(shm) = self.gamepad_shm.take() {
            unsafe {
                let _ = shm.buffer.Close();
            }
        }
    }
}

fn begin_script_generation(webview: &ICoreWebView2, slot: &Rc<RefCell<ScriptSlot>>) -> u64 {
    let (generation, previous_ids) = {
        let mut guard = slot.borrow_mut();
        guard.generation = guard.generation.wrapping_add(1);
        let ids = std::mem::take(&mut guard.active_ids);
        (guard.generation, ids)
    };

    for script_id in previous_ids {
        let script_id = HSTRING::from(script_id);
        unsafe {
            let _ = webview.RemoveScriptToExecuteOnDocumentCreated(&script_id);
        }
    }

    generation
}

fn add_script(
    webview: &ICoreWebView2,
    js: &str,
    slot: &Rc<RefCell<ScriptSlot>>,
    expected_generation: u64,
    on_done: Option<Box<dyn FnOnce()>>,
) {
    let script = HSTRING::from(js);
    let slot_for_handler = Rc::clone(slot);
    let webview_clone = webview.clone();
    let callback_slot = Rc::new(RefCell::new(on_done));
    let callback_for_handler = Rc::clone(&callback_slot);

    let handler = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
        move |result, script_id| {
            let (is_current, stale_id) = match result {
                Ok(()) => {
                    let mut guard = slot_for_handler.borrow_mut();
                    if guard.generation == expected_generation {
                        guard.active_ids.push(script_id);
                        (true, None)
                    } else {
                        (false, Some(script_id))
                    }
                }
                // Registration failed asynchronously, but the pending completion
                // callback must still run when this is the current generation.
                Err(_) => (
                    slot_for_handler.borrow().generation == expected_generation,
                    None,
                ),
            };

            if let Some(id_to_remove) = stale_id {
                // Borrow guard was dropped above before re-entering COM.
                let stale_hstring = HSTRING::from(id_to_remove);
                unsafe {
                    let _ = webview_clone.RemoveScriptToExecuteOnDocumentCreated(&stale_hstring);
                }
            }

            let callback = if is_current {
                callback_for_handler.borrow_mut().take()
            } else {
                None
            };
            if let Some(cb) = callback {
                cb();
            }

            Ok(())
        },
    ));

    let res = unsafe { webview.AddScriptToExecuteOnDocumentCreated(&script, &handler) };
    let fallback_callback = if res.is_err() && slot.borrow().generation == expected_generation {
        callback_slot.borrow_mut().take()
    } else {
        None
    };
    if let Some(cb) = fallback_callback {
        cb();
    }
}

/// Parses an absolute URI using the WHATWG URL parser.
///
/// Backslashes and control characters are rejected outright to close
/// parser-differential bypasses between this check and Chromium.
fn parse_uri(raw: &str) -> Option<url::Url> {
    if raw.contains('\\') || raw.chars().any(char::is_control) {
        return None;
    }
    url::Url::parse(raw).ok()
}

/// Maximum classic-portal redirects allowed inside [`CLASSIC_REDIRECT_WINDOW`].
const CLASSIC_REDIRECT_MAX: usize = 12;
/// Sliding window for [`ClassicRedirectLimiter`] and the JS opt-out guard.
const CLASSIC_REDIRECT_WINDOW: Duration = Duration::from_secs(90);

/// Sliding-window limiter for native classic-portal redirects.
///
/// Microsoft intermittently bounces `www.xbox.com/play` back:
/// `play.xbox.com → /migration/clear → www → 307 play…`. The native hook may
/// follow that bounce a bounded number of times (the bounce normally settles
/// on the classic portal after a few cycles); if it does not settle, the
/// limiter stops cancelling navigations instead of looping forever.
#[derive(Debug, Default)]
struct ClassicRedirectLimiter {
    attempts: VecDeque<Instant>,
}

impl ClassicRedirectLimiter {
    fn try_acquire(&mut self, now: Instant) -> bool {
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

/// Returns `true` when a main-frame navigation to `parsed` must be sent back
/// to the classic portal in classic mode.
///
/// Mirrors the exclusions of the `bx_bridge.js` opt-out redirect: the
/// migration endpoint itself, Remote Play pages and console/cloud launch
/// routes are left alone.
fn is_classic_redirect_target(parsed: &url::Url) -> bool {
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

/// Returns the lowercased host component of an absolute URI.
#[cfg(test)]
fn uri_host(uri: &str) -> Option<String> {
    parse_uri(uri)?.host_str().map(str::to_ascii_lowercase)
}

/// Returns `true` when `host` is the Xbox Emerald services host.
fn is_emerald_host(host: &str) -> bool {
    host.eq_ignore_ascii_case(EMERALD_HOST)
}

/// Returns `true` when `method` targets a GSSV auth endpoint on a
/// `gssv-play-prod.xboxlive.com` host that is not an `xhome` stream host.
fn is_gssv_auth_request(parsed: &url::Url, method: &str) -> bool {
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

/// Case-insensitive match of a request host against a blocked telemetry host.
fn is_blocked_host(host: &str) -> bool {
    BLOCKED_TELEMETRY_HOSTS
        .iter()
        .any(|blocked| host_matches(host, blocked))
}

/// Returns `true` when `host` is `domain` or one of its subdomains.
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

fn free_pwstr(value: PWSTR) {
    if !value.is_null() {
        unsafe {
            CoTaskMemFree(Some(value.0 as *const std::ffi::c_void));
        }
    }
}

unsafe fn read_and_free_pwstr(value: PWSTR) -> String {
    let text = if value.is_null() {
        String::new()
    } else {
        value.to_string().unwrap_or_default()
    };

    free_pwstr(value);
    text
}

/// Builds the response headers for a blocked telemetry request.
///
/// The Microsoft 1DS SDK sends credentialed requests, which reject a wildcard
/// `Access-Control-Allow-Origin`. Echo the exact origin with credentials for
/// the Xbox portals and fall back to `*` for anything else.
fn blocked_telemetry_headers(origin: Option<&str>, allow_headers: Option<&str>) -> String {
    let origin = origin.map(str::trim).filter(|value| !value.is_empty());
    let allowed_origin = origin.filter(|value| {
        value.eq_ignore_ascii_case("https://www.xbox.com")
            || value.eq_ignore_ascii_case("https://play.xbox.com")
    });

    if let Some(origin) = allowed_origin {
        let mut headers = format!(
            "Content-Type: application/json\r\n\
             Access-Control-Allow-Origin: {origin}\r\n\
             Access-Control-Allow-Credentials: true\r\n\
             Vary: Origin\r\n\
             Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n"
        );
        if let Some(allow_headers) = allow_headers
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            headers.push_str(&format!(
                "Access-Control-Allow-Headers: {allow_headers}\r\n"
            ));
        }
        headers
    } else {
        "Content-Type: application/json\r\nAccess-Control-Allow-Origin: *".to_string()
    }
}

unsafe fn request_header(
    headers: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2HttpRequestHeaders,
    name: windows::core::PCWSTR,
) -> String {
    let mut value_ptr = PWSTR::null();
    if headers.GetHeader(name, &mut value_ptr).is_err() {
        free_pwstr(value_ptr);
        return String::new();
    }
    read_and_free_pwstr(value_ptr)
}

/// Attaches network interception, permission and settings hooks to `webview`.
///
/// `navigate_sink` is invoked (from the WebView2 UI thread) with a URL that
/// the host should load in the webview, e.g. when the native classic-portal
/// guard cancels a navigation to `play.xbox.com`. Navigating from inside the
/// `NavigationStarting` handler itself is unreliable, so the actual load is
/// deferred to the host event loop.
pub fn attach_webview2_hooks(
    webview: &wry::WebView,
    initial_state: NetInterceptState,
    navigate_sink: Arc<dyn Fn(String) + Send + Sync + 'static>,
) -> Result<WebViewNetController, String> {
    let core = WebViewExtWindows::webview(webview);

    let settings = unsafe { core.Settings() }.map_err(|error| {
        format!(
            "{}: {error}",
            tr(
                "No se pudieron leer los ajustes de WebView2",
                "Could not read WebView2 settings",
                "Não foi possível ler as configurações do WebView2"
            )
        )
    })?;

    unsafe {
        let _ = settings.SetIsStatusBarEnabled(false);
        let _ = settings.SetAreDevToolsEnabled(cfg!(debug_assertions));
        let _ = settings.SetIsBuiltInErrorPageEnabled(true);
        let _ = settings.SetIsZoomControlEnabled(false);
    }

    // Best-effort: disable autofill and SmartScreen reputation checks to cut
    // background network work in the embedded browser.
    if let Ok(settings4) = settings.cast::<ICoreWebView2Settings4>() {
        unsafe {
            let _ = settings4.SetIsGeneralAutofillEnabled(false);
        }
    }
    if let Ok(settings8) = settings.cast::<ICoreWebView2Settings8>() {
        unsafe {
            let _ = settings8.SetIsReputationCheckingRequired(false);
        }
    }

    // Best-effort: avoid zoom gestures and swipe-to-navigate overhead.
    if let Ok(settings5) = settings.cast::<ICoreWebView2Settings5>() {
        unsafe {
            let _ = settings5.SetIsPinchZoomEnabled(false);
        }
    }
    if let Ok(settings6) = settings.cast::<ICoreWebView2Settings6>() {
        unsafe {
            let _ = settings6.SetIsSwipeNavigationEnabled(false);
        }
    }

    for filter in [
        "*://play.xbox.com/*",
        "*://www.xbox.com/*/play*",
        "*://www.xbox.com/play*",
    ] {
        add_filter(&core, filter, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT)?;
        add_filter(&core, filter, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH)?;
    }

    for filter in [
        "*://*.gssv-play-prod.xboxlive.com/v2/login/user*",
        "*://gssv-play-prod.xboxlive.com/v2/login/user*",
        "*://*.gssv-play-prod.xboxlive.com/v1/offerings/user*",
        "*://gssv-play-prod.xboxlive.com/v1/offerings/user*",
        "*://emerald.xboxservices.com/*",
    ] {
        add_filter(&core, filter, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
    }

    for host in BLOCKED_TELEMETRY_HOSTS {
        add_filter(
            &core,
            &format!("*://{host}/*"),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        )?;
        add_filter(
            &core,
            &format!("*://*.{host}/*"),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        )?;
    }

    let net_state = Arc::new(RwLock::new(initial_state));

    let request_state = Arc::clone(&net_state);
    let environment = unsafe {
        core.cast::<ICoreWebView2_2>()
            .and_then(|webview2| webview2.Environment())
            .map_err(|error| {
                format!(
                    "{}: {error}",
                    tr(
                        "No se pudo obtener el entorno de WebView2",
                        "Could not access the WebView2 environment",
                        "Não foi possível acessar o ambiente do WebView2"
                    )
                )
            })?
    };

    unsafe {
        core.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_sender, args| {
                let Some(args) = args else {
                    return Ok(());
                };

                let request = args.Request()?;

                let mut uri_ptr = PWSTR::null();
                request.Uri(&mut uri_ptr)?;
                let uri = read_and_free_pwstr(uri_ptr);

                let mut method_ptr = PWSTR::null();
                request.Method(&mut method_ptr)?;
                let method = read_and_free_pwstr(method_ptr);

                let (block_telemetry, bypass_ip, classic_mode) = {
                    let state = match request_state.read() {
                        Ok(guard) => guard,
                        Err(poisoned) => poisoned.into_inner(),
                    };

                    (
                        state.block_telemetry,
                        state.bypass_ip.clone(),
                        state.classic_mode,
                    )
                };

                let parsed_uri = parse_uri(&uri);
                let host = parsed_uri
                    .as_ref()
                    .and_then(url::Url::host_str)
                    .unwrap_or("");
                let blocked = block_telemetry
                    && is_blocked_host(host)
                    // The new play.xbox.com home channel treats a blocked Iris
                    // response as a fatal error, so let the official ad load
                    // there. Classic mode keeps blocking it (Better xCloud
                    // handles that UI).
                    && !(host_matches(host, IRIS_HOST) && !classic_mode);

                if blocked {
                    let request_headers = request.Headers()?;
                    let origin = request_header(&request_headers, w!("Origin"));
                    let allow_headers =
                        request_header(&request_headers, w!("Access-Control-Request-Headers"));
                    let response_headers = blocked_telemetry_headers(
                        (!origin.is_empty()).then_some(origin.as_str()),
                        (!allow_headers.is_empty()).then_some(allow_headers.as_str()),
                    );
                    let stream = SHCreateMemStream(Some(TELEMETRY_BLOCK_BODY));

                    let response = environment.CreateWebResourceResponse(
                        stream.as_ref(),
                        200,
                        w!("OK"),
                        &HSTRING::from(response_headers),
                    )?;

                    args.SetResponse(&response)?;
                } else if host.eq_ignore_ascii_case("play.xbox.com")
                    && !method.eq_ignore_ascii_case("OPTIONS")
                    && !parsed_uri
                        .as_ref()
                        .is_some_and(|parsed| parsed.path().starts_with("/assets/"))
                {
                    if let Some(ip) = bypass_ip {
                        inject_forwarded_for(&request, &ip)?;
                    }
                } else if is_emerald_host(host) && !method.eq_ignore_ascii_case("OPTIONS") {
                    if let Some(ip) = bypass_ip {
                        inject_forwarded_for(&request, &ip)?;
                        inject_forwarded_rfc7239(&request, &ip)?;
                    }
                } else if classic_mode
                    && host.eq_ignore_ascii_case("www.xbox.com")
                    && !method.eq_ignore_ascii_case("OPTIONS")
                {
                    let headers = request.Headers()?;
                    let mut ua_ptr = PWSTR::null();
                    let current_ua = if headers.GetHeader(w!("User-Agent"), &mut ua_ptr).is_ok() {
                        read_and_free_pwstr(ua_ptr)
                    } else {
                        String::new()
                    };
                    let next_ua = append_classic_ua_token(&current_ua);
                    if next_ua != current_ua {
                        headers.SetHeader(w!("User-Agent"), &HSTRING::from(next_ua.as_str()))?;
                    }
                // Classic login headers belong to BX (or the JS fallback).
                // Do not overwrite a different choice or an explicit Off.
                } else if !classic_mode
                    && parsed_uri
                        .as_ref()
                        .is_some_and(|parsed| is_gssv_auth_request(parsed, &method))
                {
                    if let Some(ip) = bypass_ip {
                        inject_forwarded_for(&request, &ip)?;
                    }
                }

                Ok(())
            })),
            &mut 0i64,
        )
        .map_err(|error| {
            format!(
                "{}: {error}",
                tr(
                    "No se pudo registrar WebResourceRequested",
                    "Could not register WebResourceRequested",
                    "Não foi possível registrar WebResourceRequested"
                )
            )
        })?;

        core.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_sender, args| {
                let Some(args) = args else {
                    return Ok(());
                };

                let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                args.PermissionKind(&mut kind)?;

                if kind == COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ {
                    let mut uri_ptr = PWSTR::null();
                    args.Uri(&mut uri_ptr)?;
                    let uri = read_and_free_pwstr(uri_ptr);
                    if parse_uri(&uri).is_some_and(|parsed| {
                        parsed.scheme() == "https"
                            && parsed.host_str().is_some_and(|host| {
                                host.eq_ignore_ascii_case("play.xbox.com")
                                    || host.eq_ignore_ascii_case("www.xbox.com")
                            })
                    }) {
                        args.SetState(COREWEBVIEW2_PERMISSION_STATE_ALLOW)?;
                    }
                }

                Ok(())
            })),
            &mut 0i64,
        )
        .map_err(|error| {
            format!(
                "{}: {error}",
                tr(
                    "No se pudo registrar PermissionRequested",
                    "Could not register PermissionRequested",
                    "Não foi possível registrar PermissionRequested"
                )
            )
        })?;

        // Native classic-portal guard: Microsoft intermittently bounces
        // `www.xbox.com/play` back to `play.xbox.com` (307, then a service-
        // worker shell), which defeated the document-start opt-out once its
        // loop guard gave up. Cancelling the navigation before the new portal
        // loads and going through `/migration/clear` keeps the classic page
        // regardless of page scripts. A bounded sliding-window limiter stops
        // a true redirect loop.
        let nav_state = Arc::clone(&net_state);
        let nav_webview = core.clone();
        let classic_redirects = Arc::new(Mutex::new(ClassicRedirectLimiter::default()));
        core.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |sender, args| {
                let Some(args) = args else {
                    return Ok(());
                };

                // This SDK/webview2-com version does not expose IsMainFrame on
                // NavigationStartingEventArgs. Only the main (top-level) frame
                // reports the core WebView2 itself as the sender; child-frame
                // navigations report their frame object instead.
                let Some(sender) = sender else {
                    return Ok(());
                };
                if Interface::as_raw(&sender) != Interface::as_raw(&nav_webview) {
                    return Ok(());
                }

                let (classic_mode, migration_url) = {
                    let state = match nav_state.read() {
                        Ok(guard) => guard,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    (state.classic_mode, state.classic_migration_url.clone())
                };
                let Some(migration_url) = migration_url.filter(|_| classic_mode) else {
                    return Ok(());
                };

                let mut uri_ptr = PWSTR::null();
                args.Uri(&mut uri_ptr)?;
                let uri = read_and_free_pwstr(uri_ptr);
                let Some(parsed) = parse_uri(&uri) else {
                    return Ok(());
                };
                if !is_classic_redirect_target(&parsed) {
                    return Ok(());
                }

                let allowed = match classic_redirects.lock() {
                    Ok(mut limiter) => limiter.try_acquire(Instant::now()),
                    Err(poisoned) => poisoned.into_inner().try_acquire(Instant::now()),
                };
                if !allowed {
                    return Ok(());
                }

                args.SetCancel(true)?;
                navigate_sink(migration_url);

                Ok(())
            })),
            &mut 0i64,
        )
        .map_err(|error| {
            format!(
                "{}: {error}",
                tr(
                    "No se pudo registrar NavigationStarting",
                    "Could not register NavigationStarting",
                    "Não foi possível registrar NavigationStarting"
                )
            )
        })?;
    }

    let gamepad_shm = create_gamepad_shared_buffer(&core);

    let controller = WebViewNetController {
        webview: core,
        net_state,
        bundle_script: Rc::new(RefCell::new(ScriptSlot::default())),
        gamepad_shm,
    };
    // Clear any stale territory cookie before the first navigation, so the
    // gallery does not keep resolving territory from an old cookie.
    controller.clear_territory_cookie();
    Ok(controller)
}

fn add_filter(
    core: &ICoreWebView2,
    filter: &str,
    context: COREWEBVIEW2_WEB_RESOURCE_CONTEXT,
) -> Result<(), String> {
    let filter = HSTRING::from(filter);

    let result = if let Ok(webview22) = core.cast::<ICoreWebView2_22>() {
        unsafe {
            webview22.AddWebResourceRequestedFilterWithRequestSourceKinds(
                &filter,
                context,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )
        }
    } else {
        unsafe { core.AddWebResourceRequestedFilter(&filter, context) }
    };

    result.map_err(|error| {
        format!(
            "{}: {error}",
            tr(
                "No se pudo registrar el filtro de red",
                "Could not register network filter",
                "Não foi possível registrar o filtro de rede"
            )
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_chromium_args_include_all_flags() {
        let args = build_chromium_args(false);

        for flag in [
            "--autoplay-policy=no-user-gesture-required",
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
            "--renderer-process-limit=2",
            "--disk-cache-size=268435456",
            "--media-cache-size=33554432",
            "--no-first-run",
            "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,Translate,BackForwardCache,MediaRouter,OptimizationHints,InterestFeedContentSuggestions,msEdgeSidebarV2,msHubApps,msEdgeCollections,msEdgeShoppingAssistant,msEdgeWallet,msEdgeMiniMenu,AutofillServerCommunication,PreloadMediaEngagementData,SpareRendererForSitePerProcess",
        ] {
            assert!(args.contains(flag), "missing flag: {flag}");
        }

        assert!(!args.contains("--enable-gpu-rasterization"));
        assert!(!args.ends_with(' '));
    }

    #[test]
    fn low_latency_args_extend_base_args() {
        let base = build_chromium_args(false);
        let low_latency = build_chromium_args(true);

        assert!(low_latency.starts_with(&base));

        for flag in [
            "--ignore-gpu-blocklist",
            "--enable-hardware-overlays=single-fullscreen,single-on-top,underlay",
        ] {
            assert!(low_latency.contains(flag), "missing flag: {flag}");
        }

        assert!(!low_latency.contains("--disable-background-timer-throttling"));
        assert!(!low_latency.contains("--enable-zero-copy"));
        assert!(!low_latency.contains("--enable-gpu-rasterization"));
        assert!(!low_latency.contains("--disable-renderer-backgrounding"));
        assert!(!low_latency.contains("--disable-backgrounding-occluded-windows"));
    }

    #[test]
    fn extracts_host_from_absolute_uri() {
        assert_eq!(
            uri_host("https://arc.msn.com/path?q=1"),
            Some("arc.msn.com".to_string())
        );
        assert_eq!(
            uri_host("https://user:pass@arc.msn.com:443/x"),
            Some("arc.msn.com".to_string())
        );
        assert_eq!(uri_host("not an absolute uri"), None);
        // WHATWG (and Chromium) fold the extra slash away, so the effective
        // host is still parsed and checked; this is not a bypass.
        assert_eq!(
            uri_host("https:///missing-host"),
            Some("missing-host".to_string())
        );
        assert_eq!(uri_host("https://"), None);
    }

    #[test]
    fn uri_host_rejects_backslash_spoof() {
        assert_eq!(uri_host(r"https://evil.com\@play.xbox.com/"), None);
    }

    #[test]
    fn gssv_auth_request_validation() {
        let accepted =
            url::Url::parse("https://eus.gssv-play-prod.xboxlive.com/v2/login/user").unwrap();
        assert!(is_gssv_auth_request(&accepted, "POST"));

        let case_path =
            url::Url::parse("https://gssv-play-prod.xboxlive.com/V2/LOGIN/USER").unwrap();
        assert!(is_gssv_auth_request(&case_path, "post"));

        let offerings =
            url::Url::parse("https://gssv-play-prod.xboxlive.com/v1/offerings/user").unwrap();
        assert!(is_gssv_auth_request(&offerings, "POST"));

        let offerings_sub =
            url::Url::parse("https://cloudgaming.gssv-play-prod.xboxlive.com/v1/offerings/user")
                .unwrap();
        assert!(is_gssv_auth_request(&offerings_sub, "POST"));

        let xhome =
            url::Url::parse("https://xhome.gssv-play-prod.xboxlive.com/v2/login/user").unwrap();
        assert!(!is_gssv_auth_request(&xhome, "POST"));

        let xhome_upper =
            url::Url::parse("https://XHOME.gssv-play-prod.xboxlive.com/v2/login/user").unwrap();
        assert!(!is_gssv_auth_request(&xhome_upper, "POST"));

        let xhome_offerings =
            url::Url::parse("https://xhome.gssv-play-prod.xboxlive.com/v1/offerings/user").unwrap();
        assert!(!is_gssv_auth_request(&xhome_offerings, "POST"));

        assert!(!is_gssv_auth_request(&accepted, "GET"));
        assert!(!is_gssv_auth_request(&offerings, "GET"));

        let evil = url::Url::parse("https://evil.com/v2/login/user").unwrap();
        assert!(!is_gssv_auth_request(&evil, "POST"));
    }

    #[test]
    fn formats_forwarded_header_for_ipv4_and_ipv6() {
        assert_eq!(
            format_forwarded_header("143.244.47.65"),
            "for=143.244.47.65"
        );
        assert_eq!(
            format_forwarded_header("2001:db8::1"),
            "for=\"[2001:db8::1]\""
        );
    }

    #[test]
    fn classic_redirect_target_matches_play_portal_only() {
        let target = |url: &str| url::Url::parse(url).map(|u| is_classic_redirect_target(&u));

        assert_eq!(target("https://play.xbox.com/"), Ok(true));
        assert_eq!(target("https://play.xbox.com/es-es"), Ok(true));
        assert_eq!(target("https://play.xbox.com/es-es/play"), Ok(true));
        assert_eq!(target("https://PLAY.XBOX.COM/es-es"), Ok(true));

        assert_eq!(
            target("https://play.xbox.com/migration/clear?returnUrl=x"),
            Ok(false)
        );
        assert_eq!(target("https://play.xbox.com/es-es/remoteplay"), Ok(false));
        assert_eq!(
            target("https://play.xbox.com/es-es/remoteplay/F4001E78"),
            Ok(false)
        );
        assert_eq!(
            target("https://play.xbox.com/consoles/launch/ABC"),
            Ok(false)
        );
        assert_eq!(target("https://play.xbox.com/es-es/launch/ABC"), Ok(false));
        assert_eq!(target("https://www.xbox.com/es-ES/play"), Ok(false));
        assert_eq!(target("http://play.xbox.com/es-es"), Ok(false));
    }

    #[test]
    fn classic_redirect_limiter_bounds_bounces() {
        let start = Instant::now();
        let mut limiter = ClassicRedirectLimiter::default();

        for _ in 0..CLASSIC_REDIRECT_MAX {
            assert!(limiter.try_acquire_at(start, CLASSIC_REDIRECT_MAX, Duration::from_secs(90)));
        }
        assert!(!limiter.try_acquire_at(start, CLASSIC_REDIRECT_MAX, Duration::from_secs(90)));

        // Once the window has slid past the first attempts, redirects flow again.
        let later = start + Duration::from_secs(91);
        assert!(limiter.try_acquire_at(later, CLASSIC_REDIRECT_MAX, Duration::from_secs(90)));
    }

    #[test]
    fn matches_emerald_host_exactly() {
        assert!(is_emerald_host("emerald.xboxservices.com"));
        assert!(is_emerald_host("EMERALD.XBOXSERVICES.COM"));
        assert!(!is_emerald_host("sub.emerald.xboxservices.com"));
        assert!(!is_emerald_host("emerald.xboxservices.com.evil.test"));
    }

    #[test]
    fn blocks_exact_and_subdomain_hosts() {
        assert!(is_blocked_host("arc.msn.com"));
        assert!(is_blocked_host("ARC.MSN.COM"));
        assert!(is_blocked_host("foo.arc.msn.com"));
        assert!(!is_blocked_host("notarc.msn.com"));
        assert!(!is_blocked_host("arc.msn.com.evil.test"));
        assert!(!is_blocked_host("example.com"));
    }

    #[test]
    fn iris_host_matches_exact_and_subdomains() {
        assert!(host_matches("arc.msn.com", IRIS_HOST));
        assert!(host_matches("foo.arc.msn.com", IRIS_HOST));
        assert!(!host_matches("notarc.msn.com", IRIS_HOST));
        assert!(!host_matches("arc.msn.com.evil.test", IRIS_HOST));
    }

    #[test]
    fn blocked_telemetry_headers_echo_allowed_origin_with_credentials() {
        let headers = blocked_telemetry_headers(
            Some("https://www.xbox.com"),
            Some("authorization, content-type"),
        );

        assert!(headers.starts_with("Content-Type: application/json\r\n"));
        assert!(headers.contains("Access-Control-Allow-Origin: https://www.xbox.com\r\n"));
        assert!(headers.contains("Access-Control-Allow-Credentials: true\r\n"));
        assert!(headers.contains("Vary: Origin\r\n"));
        assert!(headers.contains("Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n"));
        assert!(headers.contains("Access-Control-Allow-Headers: authorization, content-type\r\n"));

        let without_request_headers =
            blocked_telemetry_headers(Some("https://play.xbox.com"), None);
        assert!(without_request_headers
            .contains("Access-Control-Allow-Origin: https://play.xbox.com\r\n"));
        assert!(without_request_headers.contains("Access-Control-Allow-Credentials: true\r\n"));
        assert!(!without_request_headers.contains("Access-Control-Allow-Headers:"));

        let mixed_case = blocked_telemetry_headers(Some("HTTPS://PLAY.XBOX.COM"), Some(""));
        assert!(mixed_case.contains("Access-Control-Allow-Origin: HTTPS://PLAY.XBOX.COM\r\n"));
        assert!(!mixed_case.contains("Access-Control-Allow-Headers:"));
    }

    #[test]
    fn blocked_telemetry_headers_use_wildcard_for_other_origins() {
        for origin in [
            None,
            Some(""),
            Some("https://evil.example"),
            Some("https://xbox.com"),
            Some("https://www.xbox.com.evil.example"),
        ] {
            let headers = blocked_telemetry_headers(origin, Some("authorization"));

            assert_eq!(
                headers,
                "Content-Type: application/json\r\nAccess-Control-Allow-Origin: *"
            );
            assert!(!headers.contains("Access-Control-Allow-Credentials"));
            assert!(!headers.contains("Access-Control-Allow-Headers"));
            assert!(!headers.contains("Vary: Origin"));
        }
    }

    #[test]
    fn classic_ua_helper_appends_token_once() {
        assert!(append_classic_ua_token("").contains("OculusBrowser VR"));
        assert_eq!(
            append_classic_ua_token("Mozilla/5.0 Chrome/140.0.0.0"),
            "Mozilla/5.0 Chrome/140.0.0.0 OculusBrowser VR"
        );
        assert_eq!(
            append_classic_ua_token("Mozilla/5.0 OculusBrowser VR"),
            "Mozilla/5.0 OculusBrowser VR"
        );
    }
}
