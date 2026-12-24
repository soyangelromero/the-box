//! The Box for Linux / Omarchy — Native Chrome/Chromium CDP host with full
//! Windows feature parity and maximum hardware-accelerated Wayland performance.

#[path = "../../src/atomic_file.rs"]
mod atomic_file;
mod browser;
mod bx_updater;
mod cdp;
#[allow(dead_code, clippy::field_reassign_with_default)]
#[path = "../../src/config.rs"]
mod config;
mod i18n;
#[allow(dead_code, clippy::field_reassign_with_default)]
#[path = "../../src/ipc.rs"]
mod ipc;
mod net_rules;
#[path = "../../src/regions.rs"]
mod regions;
mod sys_opt;

use crate::browser::{BrowserInfo, SpawnedBrowser};
use crate::cdp::{CdpClient, CdpMessage};
use crate::config::{AppConfig, PortalMode, ProcessPriority};
use crate::i18n::tr;
use crate::ipc::{BxScriptStatus, DiscoveredRegion, HostEvent, IpcRequest, MemorySnapshot};
use crate::net_rules::{ClassicRedirectLimiter, FetchAction, NetInterceptState};
use crate::sys_opt::SleepInhibitor;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::env;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BX_BRIDGE_JS: &str = include_str!("../../assets/js/bx_bridge.js");
const I18N_JS: &str = include_str!("../../assets/js/i18n.js");
const THE_BOX_CORE_JS: &str = include_str!("../../assets/js/the_box_core.js");
const OVERLAY_UI_JS: &str = include_str!("../../assets/js/overlay_ui.js");
const SPLASH_HTML: &str = include_str!("../../assets/splash.html");

const CLASSIC_MIGRATION_DELAY_MS: u64 = 500;
const MAX_SCREENSHOT_B64_BYTES: usize = 32 * 1024 * 1024;
const DEFAULT_WINDOW_TITLE: &str = "The Box — Xbox Cloud Gaming & Remote Play";

enum AppEvent {
    Cdp(CdpMessage),
    PingDone(Vec<regions::RegionPingResult>),
    BxUpdateDone(Result<BxScriptStatus, String>),
    MemoryMeasured {
        snapshot: MemorySnapshot,
        notify_trim: bool,
    },
    ClassicMigration {
        url: String,
        generation: u64,
    },
    BrowserExited,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PostConfigAction {
    None,
    Reload,
    NavigateTarget,
}

enum PendingRequest {
    GetTargets,
    AttachMainTarget,
    GetFrameTree,
    RegisterBundle { action: PostConfigAction },
    ToggleFullscreenWindow,
    SetFullscreenBounds { target_fullscreen: bool },
}

struct AppState {
    config: AppConfig,
    browser_label: &'static str,
    browser_pid: u32,
    bx_status: BxScriptStatus,
    bx_cached_raw: Option<String>,
    discovered_regions: Vec<DiscoveredRegion>,
    last_memory: MemorySnapshot,
    is_fullscreen: bool,
    is_streaming: bool,
    bx_reload_pending: bool,
    measure_in_flight: bool,
    ping_in_flight: bool,
    trim_in_flight: bool,
    net_state: NetInterceptState,
    classic_redirects: ClassicRedirectLimiter,
    classic_migration_generation: Arc<AtomicU64>,
    sleep_inhibitor: SleepInhibitor,
    main_target_id: Option<String>,
    session_id: Option<String>,
    main_frame_id: Option<String>,
    current_top_url: String,
    execution_contexts: HashMap<i64, (String, String)>,
    active_bundle_script_id: Option<String>,
    pending: HashMap<u64, PendingRequest>,
    startup_navigated: bool,
}

impl AppState {
    fn sync_event(&self) -> HostEvent {
        HostEvent::StateSync {
            config: self.config.clone(),
            bypass_ip: self.config.resolved_bypass_ip(),
            catalog: regions::catalog_json(),
            discovered_regions: self.discovered_regions.clone(),
            memory: self.last_memory.clone(),
            bx_status: self.bx_status.clone(),
            is_fullscreen: self.is_fullscreen,
        }
    }

    fn refresh_net_state(&mut self) {
        let classic = self.config.portal_mode == PortalMode::ClassicBetterXcloud;
        self.net_state = NetInterceptState {
            block_telemetry: self.config.block_telemetry,
            bypass_ip: self.config.resolved_bypass_ip(),
            classic_mode: classic,
            classic_migration_url: classic.then(|| self.config.classic_migration_url()),
        };
    }
}

fn build_document_bundle(
    config: &AppConfig,
    bx_cached_raw: Option<&str>,
    browser_label: &str,
) -> String {
    let include_bx = config.portal_mode == PortalMode::ClassicBetterXcloud;
    let wrapped_bx = if include_bx {
        bx_cached_raw.map(bx_updater::wrap_better_xcloud_for_webview)
    } else {
        None
    };

    let adapted_i18n = I18N_JS
        .replace("WebView2", browser_label)
        .replace("Windows", "Linux");
    let adapted_overlay = OVERLAY_UI_JS
        .replace("WebView2", browser_label)
        .replace("Windows", "Linux");

    let mut out = String::with_capacity(
        adapted_i18n.len()
            + BX_BRIDGE_JS.len()
            + THE_BOX_CORE_JS.len()
            + adapted_overlay.len()
            + wrapped_bx.as_ref().map_or(0, |s| s.len() + 16)
            + 2048,
    );

    // Bridge `window.ipc.postMessage` to the CDP Runtime binding `__theBoxIpc`.
    out.push_str(
        "(function(){if(!window.ipc||typeof window.ipc.postMessage!=='function'){window.ipc={postMessage:function(m){if(typeof window.__theBoxIpc==='function'){window.__theBoxIpc(typeof m==='string'?m:JSON.stringify(m));}}};}})();\n",
    );
    out.push_str(&ipc::config_bootstrap_script(config));
    out.push('\n');
    out.push_str("window.__THE_BOX_DEFAULTS__ = ");
    out.push_str(&serde_json::to_string(&AppConfig::default()).expect("serialize defaults"));
    out.push_str(";\n");
    out.push_str("window.__THE_BOX_SYSTEM_LANG__ = ");
    out.push_str(&serde_json::to_string(&i18n::system()).expect("serialize language"));
    out.push_str(";\n");
    out.push_str(&adapted_i18n);
    out.push('\n');
    out.push_str(BX_BRIDGE_JS);
    out.push('\n');
    out.push_str(THE_BOX_CORE_JS);
    out.push('\n');
    if let Some(script) = wrapped_bx {
        out.push_str(&script);
        out.push('\n');
    }
    out.push_str(&adapted_overlay);
    out
}

fn is_allowed_host(host: &str, allowed: &[&str]) -> bool {
    let host = host.to_ascii_lowercase();
    allowed.iter().any(|domain| {
        host == *domain
            || (host.len() > domain.len()
                && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
                && host.ends_with(domain))
    })
}

fn extract_https_host(raw: &str) -> Option<String> {
    if raw.contains('\\') || raw.chars().any(char::is_control) {
        return None;
    }
    let parsed = url::Url::parse(raw).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    parsed.host_str().map(str::to_ascii_lowercase)
}

fn is_allowed_ipc_origin(uri: &str) -> bool {
    let Some(host) = extract_https_host(uri) else {
        return false;
    };
    matches!(host.as_str(), "play.xbox.com" | "www.xbox.com")
}

fn is_allowed_navigation_url(url: &str) -> bool {
    let Some(host) = extract_https_host(url) else {
        return false;
    };
    is_allowed_host(
        &host,
        &[
            "play.xbox.com",
            "www.xbox.com",
            "xbox.com",
            "login.live.com",
            "login.microsoftonline.com",
            "account.microsoft.com",
        ],
    )
}

fn sanitize_screenshot_path(name: Option<&str>) -> PathBuf {
    let fallback_ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);

    let cleaned: String = name
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();

    let stem = cleaned.trim_matches('.');
    let filename = if stem.is_empty() {
        format!("the-box-{fallback_ts}.png")
    } else if stem.to_ascii_lowercase().ends_with(".png") {
        stem.to_string()
    } else {
        format!("{stem}.png")
    };

    config::screenshots_dir().join(filename)
}

fn send_host_event(cdp: &mut CdpClient, session_id: Option<&str>, event: &HostEvent) {
    let Some(sid) = session_id else {
        return;
    };
    let js = ipc::host_event_to_js(event);
    let _ = cdp.send_session(
        sid,
        "Runtime.evaluate",
        json!({ "expression": js, "silent": true }),
    );
}

fn send_toast(
    cdp: &mut CdpClient,
    session_id: Option<&str>,
    level: &str,
    message: impl Into<String>,
) {
    send_host_event(
        cdp,
        session_id,
        &HostEvent::Toast {
            level: level.to_string(),
            message: message.into(),
        },
    );
}

fn eval_page_js(cdp: &mut CdpClient, session_id: Option<&str>, expression: &str) {
    let Some(sid) = session_id else {
        return;
    };
    let _ = cdp.send_session(
        sid,
        "Runtime.evaluate",
        json!({ "expression": expression, "silent": true }),
    );
}

fn register_document_bundle(state: &mut AppState, cdp: &mut CdpClient, action: PostConfigAction) {
    let Some(sid) = state.session_id.clone() else {
        return;
    };
    if let Some(old_id) = state.active_bundle_script_id.take() {
        let _ = cdp.send_session(
            &sid,
            "Page.removeScriptToEvaluateOnNewDocument",
            json!({ "identifier": old_id }),
        );
    }
    let bundle = build_document_bundle(
        &state.config,
        state.bx_cached_raw.as_deref(),
        state.browser_label,
    );
    if let Ok(req_id) = cdp.send_session(
        &sid,
        "Page.addScriptToEvaluateOnNewDocument",
        json!({ "source": bundle }),
    ) {
        state
            .pending
            .insert(req_id, PendingRequest::RegisterBundle { action });
    }
}

fn navigate_page(state: &AppState, cdp: &mut CdpClient, url: &str) {
    let Some(sid) = state.session_id.as_deref() else {
        return;
    };
    state
        .classic_migration_generation
        .fetch_add(1, Ordering::SeqCst);
    let _ = cdp.send_session(sid, "Page.navigate", json!({ "url": url }));
}

fn reload_page(state: &AppState, cdp: &mut CdpClient) {
    let Some(sid) = state.session_id.as_deref() else {
        return;
    };
    state
        .classic_migration_generation
        .fetch_add(1, Ordering::SeqCst);
    let _ = cdp.send_session(sid, "Page.reload", json!({}));
}

fn clear_territory_cookie(cdp: &mut CdpClient, session_id: Option<&str>) {
    let Some(sid) = session_id else {
        return;
    };
    let _ = cdp.send_session(
        sid,
        "Network.deleteCookies",
        json!({ "name": "territory", "url": "https://play.xbox.com/" }),
    );
}

fn spawn_memory_measure(
    state: &mut AppState,
    tx: &Sender<AppEvent>,
    notify_trim: bool,
    delay_ms: u64,
) {
    if state.measure_in_flight && !notify_trim {
        return;
    }
    state.measure_in_flight = true;
    let browser_pid = state.browser_pid;
    let tx = tx.clone();
    thread::spawn(move || {
        if delay_ms > 0 {
            thread::sleep(Duration::from_millis(delay_ms));
        }
        let snapshot = sys_opt::measure_memory_tree(browser_pid);
        let _ = tx.send(AppEvent::MemoryMeasured {
            snapshot,
            notify_trim,
        });
    });
}

fn spawn_bx_update(state: &mut AppState, cdp: &mut CdpClient, tx: &Sender<AppEvent>) {
    if state.bx_status.updating {
        return;
    }
    state.bx_status.updating = true;
    state.bx_status.last_error = None;
    send_host_event(
        cdp,
        state.session_id.as_deref(),
        &HostEvent::BxStatus {
            status: state.bx_status.clone(),
        },
    );

    let scripts_dir = config::scripts_dir();
    let tx = tx.clone();
    thread::spawn(move || {
        let result = bx_updater::download_or_update(&scripts_dir);
        let _ = tx.send(AppEvent::BxUpdateDone(result));
    });
}

fn apply_config_update(
    state: &mut AppState,
    new_config: AppConfig,
    action: PostConfigAction,
    announce_saved: bool,
    cdp: &mut CdpClient,
    tx: &Sender<AppEvent>,
) {
    let old_config = state.config.clone();
    let old_mode = old_config.portal_mode;
    let old_locale = old_config.sanitized_locale();
    let old_low_latency = old_config.low_latency_flags;

    if let Err(err) = new_config.save() {
        send_toast(
            cdp,
            state.session_id.as_deref(),
            "error",
            format!(
                "{}: {err}",
                tr(
                    "Error al guardar config",
                    "Could not save settings",
                    "Erro ao salvar as configurações"
                )
            ),
        );
        return;
    }

    let language_changed = old_config.ui_language != new_config.ui_language;
    state.config = new_config;
    if language_changed {
        i18n::activate(state.config.ui_language);
        if !state.bx_status.installed && !state.bx_status.updating {
            state.bx_status = bx_updater::get_status(&config::scripts_dir());
        }
    }

    if announce_saved {
        send_toast(
            cdp,
            state.session_id.as_deref(),
            "info",
            tr(
                "Configuración guardada",
                "Settings saved",
                "Configurações salvas",
            ),
        );
    }

    // Toggling only the stats HUD requires no reload or bundle rebuild.
    let mut old_without_hud = old_config.clone();
    old_without_hud.show_stats_hud = state.config.show_stats_hud;
    if old_without_hud == state.config {
        send_host_event(cdp, state.session_id.as_deref(), &state.sync_event());
        return;
    }

    sys_opt::apply_process_priority(state.config.process_priority);
    if state.is_streaming {
        state.sleep_inhibitor.set(state.config.prevent_sleep);
        sys_opt::set_browser_tree_priority(
            state.browser_pid,
            state.config.process_priority != ProcessPriority::Normal,
            state.config.process_priority,
        );
    }

    let mode_changed = state.config.portal_mode != old_mode;
    let locale_changed = state.config.sanitized_locale() != old_locale;
    let bypass_changed = state.config.resolved_bypass_ip() != old_config.resolved_bypass_ip();

    state.refresh_net_state();
    if mode_changed || bypass_changed {
        clear_territory_cookie(cdp, state.session_id.as_deref());
    }

    let effective_action = if mode_changed || locale_changed {
        PostConfigAction::NavigateTarget
    } else {
        action
    };

    register_document_bundle(state, cdp, effective_action);

    if state.config.portal_mode == PortalMode::ClassicBetterXcloud && !state.bx_status.updating {
        let scripts_dir = config::scripts_dir();
        let should_update = !state.bx_status.installed
            || (state.config.auto_update_bx && bx_updater::auto_update_due(&scripts_dir));
        if should_update {
            spawn_bx_update(state, cdp, tx);
        }
    }

    send_host_event(cdp, state.session_id.as_deref(), &state.sync_event());

    if state.config.low_latency_flags != old_low_latency {
        let msg = tr(
            "Los flags GPU requieren reiniciar la app para aplicarse.",
            "Restart The Box to apply the GPU low-latency settings.",
            "Reinicie o The Box para aplicar as opções de GPU de baixa latência.",
        );
        send_toast(cdp, state.session_id.as_deref(), "warn", msg);
    }
}

fn handle_ipc_request(
    req: IpcRequest,
    state: &mut AppState,
    cdp: &mut CdpClient,
    tx: &Sender<AppEvent>,
) -> bool {
    match req {
        IpcRequest::Ready => {
            if state.is_streaming {
                state.is_streaming = false;
                state.sleep_inhibitor.set(false);
                sys_opt::set_browser_tree_priority(
                    state.browser_pid,
                    false,
                    state.config.process_priority,
                );
                let title_js = format!(
                    "document.title = {};",
                    serde_json::to_string(DEFAULT_WINDOW_TITLE)
                        .unwrap_or_else(|_| "\"The Box\"".into())
                );
                eval_page_js(cdp, state.session_id.as_deref(), &title_js);
            }
            send_host_event(cdp, state.session_id.as_deref(), &state.sync_event());
            spawn_memory_measure(state, tx, false, 0);
        }
        IpcRequest::GetState => {
            send_host_event(cdp, state.session_id.as_deref(), &state.sync_event());
            spawn_memory_measure(state, tx, false, 0);
        }
        IpcRequest::UpdateConfig { config, reload } => {
            apply_config_update(
                state,
                config,
                if reload {
                    PostConfigAction::Reload
                } else {
                    PostConfigAction::None
                },
                true,
                cdp,
                tx,
            );
        }
        IpcRequest::PingRegions => {
            if !state.ping_in_flight {
                state.ping_in_flight = true;
                let tx = tx.clone();
                thread::spawn(move || {
                    let results = regions::ping_all_regions(1200);
                    let _ = tx.send(AppEvent::PingDone(results));
                });
            }
        }
        IpcRequest::UpdateBetterXcloud => {
            spawn_bx_update(state, cdp, tx);
        }
        IpcRequest::ToggleFullscreen => {
            if let Some(target_id) = state.main_target_id.clone() {
                if let Ok(req_id) = cdp.send(
                    "Browser.getWindowForTarget",
                    json!({ "targetId": target_id }),
                ) {
                    state
                        .pending
                        .insert(req_id, PendingRequest::ToggleFullscreenWindow);
                }
            }
        }
        IpcRequest::TrimMemory => {
            if !state.trim_in_flight {
                state.trim_in_flight = true;
                if let Some(sid) = state.session_id.as_deref() {
                    let _ =
                        cdp.send_session(sid, "Memory.forciblyPurgeJavaScriptMemory", json!({}));
                }
                spawn_memory_measure(state, tx, true, 150);
            }
        }
        IpcRequest::GetMemoryStats => {
            spawn_memory_measure(state, tx, false, 0);
        }
        IpcRequest::Reload => {
            reload_page(state, cdp);
        }
        IpcRequest::Navigate { url } => {
            if is_allowed_navigation_url(&url) {
                navigate_page(state, cdp, &url);
            } else {
                send_toast(
                    cdp,
                    state.session_id.as_deref(),
                    "warn",
                    tr(
                        "URL bloqueada por seguridad",
                        "URL blocked for security reasons",
                        "URL bloqueada por segurança",
                    ),
                );
            }
        }
        IpcRequest::SaveScreenshot { name, data_base64 } => {
            if data_base64.len() > MAX_SCREENSHOT_B64_BYTES {
                send_toast(
                    cdp,
                    state.session_id.as_deref(),
                    "warn",
                    tr(
                        "Captura rechazada: excede el límite de 32 MB",
                        "Screenshot exceeds the 32 MB limit",
                        "A captura excede o limite de 32 MB",
                    ),
                );
                return false;
            }
            match ipc::decode_base64(&data_base64) {
                Ok(bytes) if !bytes.is_empty() => {
                    let path = sanitize_screenshot_path(name.as_deref());
                    if let Some(parent) = path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    match std::fs::write(&path, bytes) {
                        Ok(()) => send_toast(
                            cdp,
                            state.session_id.as_deref(),
                            "info",
                            format!(
                                "{}: {}",
                                tr("Captura guardada", "Screenshot saved", "Captura salva"),
                                path.display()
                            ),
                        ),
                        Err(err) => send_toast(
                            cdp,
                            state.session_id.as_deref(),
                            "error",
                            format!(
                                "{}: {err}",
                                tr(
                                    "Error al guardar captura",
                                    "Could not save screenshot",
                                    "Erro ao salvar a captura"
                                )
                            ),
                        ),
                    }
                }
                Ok(_) => send_toast(
                    cdp,
                    state.session_id.as_deref(),
                    "warn",
                    tr("Captura vacía", "Empty screenshot", "Captura vazia"),
                ),
                Err(err) => send_toast(
                    cdp,
                    state.session_id.as_deref(),
                    "error",
                    format!(
                        "{}: {err}",
                        tr("Captura inválida", "Invalid screenshot", "Captura inválida")
                    ),
                ),
            }
        }
        IpcRequest::DiscoveredRegions { regions } => {
            state.discovered_regions = regions;
            send_host_event(cdp, state.session_id.as_deref(), &state.sync_event());
        }
        IpcRequest::StreamStateChanged {
            active,
            title,
            mode,
        } => {
            state.is_streaming = active;
            state
                .sleep_inhibitor
                .set(active && state.config.prevent_sleep);
            sys_opt::set_browser_tree_priority(
                state.browser_pid,
                active && state.config.process_priority != ProcessPriority::Normal,
                state.config.process_priority,
            );

            let next_title = if !active {
                DEFAULT_WINDOW_TITLE.to_string()
            } else if let Some(game) = title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                format!("The Box — {game}")
            } else if mode.as_deref() == Some("remote_play") {
                "The Box — Remote Play".to_string()
            } else {
                "The Box — Jugando en la nube".to_string()
            };
            let title_js = format!(
                "document.title = {};",
                serde_json::to_string(&next_title).unwrap_or_else(|_| "\"The Box\"".into())
            );
            eval_page_js(cdp, state.session_id.as_deref(), &title_js);

            if !active {
                if let Some(sid) = state.session_id.as_deref() {
                    let _ =
                        cdp.send_session(sid, "Memory.forciblyPurgeJavaScriptMemory", json!({}));
                }
                spawn_memory_measure(state, tx, false, 150);
                if state.bx_reload_pending {
                    state.bx_reload_pending = false;
                    reload_page(state, cdp);
                }
            }
        }
        IpcRequest::BxNotification { level, message } => {
            send_toast(cdp, state.session_id.as_deref(), &level, message);
        }
        IpcRequest::GamepadShmReady { .. } | IpcRequest::GamepadRumble { .. } => {
            // Native Linux/Chrome Web Gamepad API handles controller input and dual-rumble.
        }
        IpcRequest::CloseApp => {
            let _ = cdp.send("Browser.close", json!({}));
            return true;
        }
    }
    false
}

fn attach_to_target(state: &mut AppState, cdp: &mut CdpClient, target_id: String) {
    if state.main_target_id.is_some() {
        return;
    }
    state.main_target_id = Some(target_id.clone());
    if let Ok(req_id) = cdp.send(
        "Target.attachToTarget",
        json!({ "targetId": target_id, "flatten": true }),
    ) {
        state
            .pending
            .insert(req_id, PendingRequest::AttachMainTarget);
    }
}

fn on_main_session_attached(
    state: &mut AppState,
    cdp: &mut CdpClient,
    tx: &Sender<AppEvent>,
    session_id: String,
) {
    state.session_id = Some(session_id.clone());

    let _ = cdp.send_session(&session_id, "Page.enable", json!({}));
    if let Ok(req_id) = cdp.send_session(&session_id, "Page.getFrameTree", json!({})) {
        state.pending.insert(req_id, PendingRequest::GetFrameTree);
    }
    let _ = cdp.send_session(&session_id, "Runtime.enable", json!({}));
    let _ = cdp.send_session(
        &session_id,
        "Runtime.addBinding",
        json!({ "name": "__theBoxIpc" }),
    );
    let _ = cdp.send_session(
        &session_id,
        "Fetch.enable",
        json!({ "patterns": net_rules::fetch_request_patterns() }),
    );

    // Grant clipboard and microphone permissions for the Xbox portals.
    for origin in ["https://play.xbox.com", "https://www.xbox.com"] {
        let _ = cdp.send(
            "Browser.grantPermissions",
            json!({
                "origin": origin,
                "permissions": ["clipboardReadWrite", "clipboardSanitizedWrite", "audioCapture"]
            }),
        );
    }

    let action = if state.startup_navigated {
        PostConfigAction::None
    } else {
        state.startup_navigated = true;
        PostConfigAction::NavigateTarget
    };
    register_document_bundle(state, cdp, action);

    if state.config.portal_mode == PortalMode::ClassicBetterXcloud {
        let scripts_dir = config::scripts_dir();
        if !state.bx_status.installed
            || (state.config.auto_update_bx && bx_updater::auto_update_due(&scripts_dir))
        {
            spawn_bx_update(state, cdp, tx);
        }
    }
}

fn handle_cdp_message(
    msg: CdpMessage,
    state: &mut AppState,
    cdp: &mut CdpClient,
    tx: &Sender<AppEvent>,
) -> bool {
    match msg {
        CdpMessage::Disconnected => return true,
        CdpMessage::Response { id, result, error } => {
            let Some(pending) = state.pending.remove(&id) else {
                return false;
            };
            match pending {
                PendingRequest::GetTargets => {
                    if let Some(infos) = result
                        .as_ref()
                        .and_then(|v| v.get("targetInfos"))
                        .and_then(Value::as_array)
                    {
                        for info in infos {
                            if info.get("type").and_then(Value::as_str) == Some("page") {
                                if let Some(tid) = info.get("targetId").and_then(Value::as_str) {
                                    attach_to_target(state, cdp, tid.to_string());
                                    break;
                                }
                            }
                        }
                    }
                }
                PendingRequest::AttachMainTarget => {
                    if let Some(sid) = result
                        .as_ref()
                        .and_then(|v| v.get("sessionId"))
                        .and_then(Value::as_str)
                    {
                        on_main_session_attached(state, cdp, tx, sid.to_string());
                    }
                }
                PendingRequest::GetFrameTree => {
                    if let Some(fid) = result
                        .as_ref()
                        .and_then(|v| v.get("frameTree"))
                        .and_then(|v| v.get("frame"))
                        .and_then(|v| v.get("id"))
                        .and_then(Value::as_str)
                    {
                        state.main_frame_id = Some(fid.to_string());
                    }
                }
                PendingRequest::RegisterBundle { action } => {
                    if let Some(script_id) = result
                        .as_ref()
                        .and_then(|v| v.get("identifier"))
                        .and_then(Value::as_str)
                    {
                        state.active_bundle_script_id = Some(script_id.to_string());
                    }
                    match action {
                        PostConfigAction::NavigateTarget => {
                            let url = state.config.target_url();
                            navigate_page(state, cdp, &url);
                        }
                        PostConfigAction::Reload => {
                            reload_page(state, cdp);
                        }
                        PostConfigAction::None => {}
                    }
                }
                PendingRequest::ToggleFullscreenWindow => {
                    if let (Some(window_id), Some(bounds)) = (
                        result
                            .as_ref()
                            .and_then(|v| v.get("windowId"))
                            .and_then(Value::as_i64),
                        result.as_ref().and_then(|v| v.get("bounds")),
                    ) {
                        let currently_fs = bounds
                            .get("windowState")
                            .and_then(Value::as_str)
                            .map(|s| s == "fullscreen")
                            .unwrap_or(state.is_fullscreen);
                        let target_fullscreen = !currently_fs;
                        let next_state = if target_fullscreen {
                            "fullscreen"
                        } else {
                            "normal"
                        };
                        if let Ok(req_id) = cdp.send(
                            "Browser.setWindowBounds",
                            json!({
                                "windowId": window_id,
                                "bounds": { "windowState": next_state }
                            }),
                        ) {
                            state.pending.insert(
                                req_id,
                                PendingRequest::SetFullscreenBounds { target_fullscreen },
                            );
                        }
                    } else {
                        eval_page_js(
                            cdp,
                            state.session_id.as_deref(),
                            "(document.fullscreenElement?document.exitFullscreen():document.documentElement.requestFullscreen()).catch(function(){});",
                        );
                    }
                }
                PendingRequest::SetFullscreenBounds { target_fullscreen } => {
                    if error.is_some() {
                        // Wayland compositors may reject Browser.setWindowBounds; use DOM Fullscreen API fallback.
                        eval_page_js(
                            cdp,
                            state.session_id.as_deref(),
                            "(document.fullscreenElement?document.exitFullscreen():document.documentElement.requestFullscreen()).catch(function(){});",
                        );
                    }
                    state.is_fullscreen = target_fullscreen;
                    send_host_event(cdp, state.session_id.as_deref(), &state.sync_event());
                }
            }
        }
        CdpMessage::Event {
            method,
            params,
            session_id,
        } => match method.as_str() {
            "Target.targetCreated" => {
                if state.main_target_id.is_none() {
                    if let Some(info) = params.get("targetInfo") {
                        if info.get("type").and_then(Value::as_str) == Some("page") {
                            if let Some(tid) = info.get("targetId").and_then(Value::as_str) {
                                attach_to_target(state, cdp, tid.to_string());
                            }
                        }
                    }
                }
            }
            "Target.targetDestroyed" => {
                if let Some(tid) = params.get("targetId").and_then(Value::as_str) {
                    if state.main_target_id.as_deref() == Some(tid) {
                        return true;
                    }
                }
            }
            "Page.frameNavigated" => {
                if session_id.as_deref() == state.session_id.as_deref() {
                    if let Some(frame) = params.get("frame") {
                        if frame.get("parentId").is_none() {
                            if let Some(fid) = frame.get("id").and_then(Value::as_str) {
                                state.main_frame_id = Some(fid.to_string());
                            }
                            if let Some(url) = frame.get("url").and_then(Value::as_str) {
                                state.current_top_url = url.to_string();
                            }
                        }
                    }
                }
            }
            "Page.navigatedWithinDocument" => {
                if session_id.as_deref() == state.session_id.as_deref() {
                    let is_main = match (
                        params.get("frameId").and_then(Value::as_str),
                        state.main_frame_id.as_deref(),
                    ) {
                        (Some(fid), Some(main)) => fid == main,
                        _ => true,
                    };
                    if is_main {
                        if let Some(url) = params.get("url").and_then(Value::as_str) {
                            state.current_top_url = url.to_string();
                        }
                    }
                }
            }
            "Runtime.executionContextCreated" => {
                if session_id.as_deref() == state.session_id.as_deref() {
                    if let Some(ctx) = params.get("context") {
                        let is_default = ctx
                            .get("auxData")
                            .and_then(|a| a.get("isDefault"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if is_default {
                            if let (Some(id), Some(origin)) = (
                                ctx.get("id").and_then(Value::as_i64),
                                ctx.get("origin").and_then(Value::as_str),
                            ) {
                                let frame_id = ctx
                                    .get("auxData")
                                    .and_then(|a| a.get("frameId"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                state
                                    .execution_contexts
                                    .insert(id, (origin.to_string(), frame_id));
                            }
                        }
                    }
                }
            }
            "Runtime.executionContextDestroyed" => {
                if session_id.as_deref() == state.session_id.as_deref() {
                    if let Some(id) = params.get("executionContextId").and_then(Value::as_i64) {
                        state.execution_contexts.remove(&id);
                    }
                }
            }
            "Runtime.executionContextsCleared" => {
                if session_id.as_deref() == state.session_id.as_deref() {
                    state.execution_contexts.clear();
                }
            }
            "Runtime.bindingCalled" => {
                if session_id.as_deref() != state.session_id.as_deref() {
                    return false;
                }
                if params.get("name").and_then(Value::as_str) != Some("__theBoxIpc") {
                    return false;
                }
                let ctx_id = params.get("executionContextId").and_then(Value::as_i64);
                let allowed = match ctx_id.and_then(|id| state.execution_contexts.get(&id)) {
                    Some((origin, frame_id)) => {
                        let frame_ok = state
                            .main_frame_id
                            .as_deref()
                            .map(|main| frame_id.is_empty() || frame_id == main)
                            .unwrap_or(true);
                        frame_ok && is_allowed_ipc_origin(origin)
                    }
                    None => is_allowed_ipc_origin(&state.current_top_url),
                };
                if !allowed {
                    return false;
                }
                if let Some(payload) = params.get("payload").and_then(Value::as_str) {
                    if let Ok(req) = serde_json::from_str::<IpcRequest>(payload) {
                        return handle_ipc_request(req, state, cdp, tx);
                    }
                }
            }
            "Fetch.requestPaused" => {
                let Some(sid) = session_id.as_deref() else {
                    return false;
                };
                let Some(request_id) = params.get("requestId").and_then(Value::as_str) else {
                    return false;
                };
                let request = params.get("request");
                let url = request
                    .and_then(|r| r.get("url"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let method = request
                    .and_then(|r| r.get("method"))
                    .and_then(Value::as_str)
                    .unwrap_or("GET");
                let resource_type = params
                    .get("resourceType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let is_main_frame = match (
                    params.get("frameId").and_then(Value::as_str),
                    state.main_frame_id.as_deref(),
                ) {
                    (Some(fid), Some(main)) => fid == main,
                    _ => resource_type == "Document",
                };
                let headers = net_rules::extract_headers(request.and_then(|r| r.get("headers")));

                match net_rules::decide_request(
                    &state.net_state,
                    &mut state.classic_redirects,
                    url,
                    method,
                    resource_type,
                    is_main_frame,
                    headers,
                ) {
                    FetchAction::AbortAndNavigateClassic(migration_url) => {
                        let _ = cdp.send_session(
                            sid,
                            "Fetch.failRequest",
                            json!({
                                "requestId": request_id,
                                "errorReason": "Aborted",
                            }),
                        );
                        let generation = state
                            .classic_migration_generation
                            .fetch_add(1, Ordering::SeqCst)
                            .wrapping_add(1);
                        let tx = tx.clone();
                        thread::spawn(move || {
                            thread::sleep(Duration::from_millis(CLASSIC_MIGRATION_DELAY_MS));
                            let _ = tx.send(AppEvent::ClassicMigration {
                                url: migration_url,
                                generation,
                            });
                        });
                    }
                    FetchAction::FulfillTelemetryBlock { headers, body_b64 } => {
                        let _ = cdp.send_session(
                            sid,
                            "Fetch.fulfillRequest",
                            json!({
                                "requestId": request_id,
                                "responseCode": 200,
                                "responsePhrase": "OK",
                                "responseHeaders": net_rules::headers_to_cdp(&headers),
                                "body": body_b64,
                            }),
                        );
                    }
                    FetchAction::ContinueWithHeaders(headers) => {
                        let _ = cdp.send_session(
                            sid,
                            "Fetch.continueRequest",
                            json!({
                                "requestId": request_id,
                                "headers": net_rules::headers_to_cdp(&headers),
                            }),
                        );
                    }
                    FetchAction::ContinueUnchanged => {
                        let _ = cdp.send_session(
                            sid,
                            "Fetch.continueRequest",
                            json!({ "requestId": request_id }),
                        );
                    }
                }
            }
            _ => {}
        },
    }
    false
}

struct CliArgs {
    check: bool,
    browser_override: Option<String>,
}

fn parse_cli() -> io::Result<Option<CliArgs>> {
    let mut args = env::args().skip(1);
    let mut check = false;
    let mut browser_override = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--version" => {
                println!("The Box {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--help" | "-h" => {
                println!(
                    "the-box [--check | --version | --browser <path>]\n\
                     \n\
                     Shortcuts: F9 / Ctrl+Shift+X (settings), F11 (fullscreen)\n\
                     Env:       THE_BOX_BROWSER=<path> to override Google Chrome / Chromium"
                );
                return Ok(None);
            }
            "--check" => check = true,
            "--browser" => {
                let value = args
                    .next()
                    .ok_or_else(|| io::Error::other("Missing value for --browser"))?;
                browser_override = Some(value);
            }
            other => {
                return Err(io::Error::other(format!(
                    "Unknown option '{other}'. See --help"
                )));
            }
        }
    }

    Ok(Some(CliArgs {
        check,
        browser_override,
    }))
}

fn profile_dir_for(browser: &BrowserInfo) -> PathBuf {
    config::app_data_dir().join(browser.profile_dir_name)
}

fn run_check(browser: &BrowserInfo) -> io::Result<()> {
    let version = browser::browser_version(browser)?;
    let profile = profile_dir_for(browser);
    let cfg_path = config::config_file_path();
    let scripts = config::scripts_dir();
    let inhibit = std::process::Command::new("systemd-inhibit")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());

    println!(
        "Browser:   {} ({})",
        browser.path.display(),
        browser.display_name
    );
    println!("Version:   {version}");
    println!("Profile:   {}", profile.display());
    println!("Config:    {}", cfg_path.display());
    println!("Scripts:   {}", scripts.display());
    println!(
        "Inhibit:   {}",
        if inhibit {
            "systemd-inhibit"
        } else {
            "unavailable"
        }
    );
    Ok(())
}

fn main() -> io::Result<()> {
    let Some(cli) = parse_cli()? else {
        return Ok(());
    };

    let browser_info = browser::discover_browser(cli.browser_override.as_deref())?;
    if cli.check {
        return run_check(&browser_info);
    }

    let initial_config = AppConfig::load();
    i18n::activate(initial_config.ui_language);
    sys_opt::apply_process_priority(initial_config.process_priority);

    let scripts_dir = config::scripts_dir();
    let bx_status = bx_updater::get_status(&scripts_dir);
    let bx_cached_raw = bx_updater::load_cached_script(&scripts_dir);

    let profile_dir = profile_dir_for(&browser_info);
    let splash_html = i18n::splash(SPLASH_HTML);
    let SpawnedBrowser {
        mut child,
        cdp_write,
        cdp_read,
    } = browser::spawn_with_cdp_pipe(&browser_info, &profile_dir, &initial_config, &splash_html)?;

    let browser_pid = child.id();
    let mut cdp_client = CdpClient::new(cdp_write);
    let (tx, rx): (Sender<AppEvent>, Receiver<AppEvent>) = mpsc::channel();

    let cdp_tx = tx.clone();
    cdp::spawn_reader(cdp_read, move |msg| {
        let _ = cdp_tx.send(AppEvent::Cdp(msg));
    });

    let wait_tx = tx.clone();
    thread::spawn(move || {
        let _ = child.wait();
        let _ = wait_tx.send(AppEvent::BrowserExited);
    });

    let classic_mode = initial_config.portal_mode == PortalMode::ClassicBetterXcloud;
    let mut state = AppState {
        net_state: NetInterceptState {
            block_telemetry: initial_config.block_telemetry,
            bypass_ip: initial_config.resolved_bypass_ip(),
            classic_mode,
            classic_migration_url: classic_mode.then(|| initial_config.classic_migration_url()),
        },
        is_fullscreen: initial_config.start_fullscreen,
        config: initial_config,
        browser_label: browser_info.display_name,
        browser_pid,
        bx_status,
        bx_cached_raw,
        discovered_regions: Vec::new(),
        last_memory: MemorySnapshot::default(),
        is_streaming: false,
        bx_reload_pending: false,
        measure_in_flight: false,
        ping_in_flight: false,
        trim_in_flight: false,
        classic_redirects: ClassicRedirectLimiter::default(),
        classic_migration_generation: Arc::new(AtomicU64::new(0)),
        sleep_inhibitor: SleepInhibitor::default(),
        main_target_id: None,
        session_id: None,
        main_frame_id: None,
        current_top_url: String::new(),
        execution_contexts: HashMap::new(),
        active_bundle_script_id: None,
        pending: HashMap::new(),
        startup_navigated: false,
    };

    let _ = cdp_client.send("Target.setDiscoverTargets", json!({ "discover": true }));
    if let Ok(req_id) = cdp_client.send("Target.getTargets", json!({})) {
        state.pending.insert(req_id, PendingRequest::GetTargets);
    }

    let debug = env::var_os("THE_BOX_DEBUG").is_some();
    while let Ok(event) = rx.recv() {
        match event {
            AppEvent::Cdp(msg) => {
                if debug {
                    match &msg {
                        CdpMessage::Disconnected => eprintln!("[the-box] CDP disconnected"),
                        CdpMessage::Response { id, error, .. } => {
                            if let Some(err) = error {
                                eprintln!("[the-box] CDP response id={id} error={err}");
                            } else {
                                eprintln!("[the-box] CDP response id={id} ok");
                            }
                        }
                        CdpMessage::Event { method, .. } => {
                            eprintln!("[the-box] CDP event {method}");
                        }
                    }
                }
                if handle_cdp_message(msg, &mut state, &mut cdp_client, &tx) {
                    if debug {
                        eprintln!("[the-box] exiting due to handle_cdp_message");
                    }
                    break;
                }
            }
            AppEvent::PingDone(results) => {
                state.ping_in_flight = false;
                send_host_event(
                    &mut cdp_client,
                    state.session_id.as_deref(),
                    &HostEvent::PingResults { results },
                );
            }
            AppEvent::BxUpdateDone(result) => match result {
                Ok(status) => {
                    let version_label = status.version.clone().unwrap_or_default();
                    state.bx_status = status;
                    state.bx_cached_raw = bx_updater::load_cached_script(&config::scripts_dir());
                    send_host_event(
                        &mut cdp_client,
                        state.session_id.as_deref(),
                        &HostEvent::BxStatus {
                            status: state.bx_status.clone(),
                        },
                    );
                    let notice = if version_label.is_empty() {
                        tr(
                            "Better xCloud actualizado",
                            "Better xCloud updated",
                            "Better xCloud atualizado",
                        )
                        .to_string()
                    } else {
                        format!(
                            "{} ({version_label})",
                            tr(
                                "Better xCloud actualizado",
                                "Better xCloud updated",
                                "Better xCloud atualizado",
                            )
                        )
                    };
                    send_toast(&mut cdp_client, state.session_id.as_deref(), "info", notice);

                    if state.config.portal_mode == PortalMode::ClassicBetterXcloud {
                        if state.is_streaming {
                            state.bx_reload_pending = true;
                            register_document_bundle(
                                &mut state,
                                &mut cdp_client,
                                PostConfigAction::None,
                            );
                        } else {
                            register_document_bundle(
                                &mut state,
                                &mut cdp_client,
                                PostConfigAction::Reload,
                            );
                        }
                    }
                }
                Err(err) => {
                    state.bx_status.updating = false;
                    state.bx_status.last_error = Some(err.clone());
                    send_host_event(
                        &mut cdp_client,
                        state.session_id.as_deref(),
                        &HostEvent::BxStatus {
                            status: state.bx_status.clone(),
                        },
                    );
                    send_toast(
                        &mut cdp_client,
                        state.session_id.as_deref(),
                        "error",
                        format!(
                            "{}: {err}",
                            tr(
                                "Error al actualizar Better xCloud",
                                "Could not update Better xCloud",
                                "Erro ao atualizar o Better xCloud"
                            )
                        ),
                    );
                }
            },
            AppEvent::MemoryMeasured {
                snapshot,
                notify_trim,
            } => {
                state.measure_in_flight = false;
                if notify_trim {
                    state.trim_in_flight = false;
                }
                state.last_memory = snapshot.clone();
                send_host_event(
                    &mut cdp_client,
                    state.session_id.as_deref(),
                    &HostEvent::MemoryStats { memory: snapshot },
                );
                if notify_trim {
                    send_toast(
                        &mut cdp_client,
                        state.session_id.as_deref(),
                        "info",
                        tr("Memoria optimizada", "Memory trimmed", "Memória otimizada"),
                    );
                }
            }
            AppEvent::ClassicMigration { url, generation } => {
                if state.config.portal_mode == PortalMode::ClassicBetterXcloud
                    && state.classic_migration_generation.load(Ordering::SeqCst) == generation
                {
                    let Some(sid) = state.session_id.as_deref() else {
                        continue;
                    };
                    let _ = cdp_client.send_session(sid, "Page.navigate", json!({ "url": url }));
                }
            }
            AppEvent::BrowserExited => {
                if debug {
                    eprintln!("[the-box] browser exited");
                }
                break;
            }
        }
    }

    state.sleep_inhibitor.release();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_bundle_includes_all_scripts_and_adapts_labels() {
        let cfg = AppConfig::default();
        let bundle = build_document_bundle(&cfg, None, "Chrome");
        assert!(bundle.contains("window.__theBoxIpc"));
        assert!(bundle.contains("window.__THE_BOX_CONFIG__"));
        assert!(bundle.contains("window.__THE_BOX_DEFAULTS__"));
        assert!(bundle.contains("window.__THE_BOX_SYSTEM_LANG__"));
        assert!(bundle.contains("Chrome"));
        assert!(!bundle.contains("__THE_BOX_LINUX__.prepare"));
    }

    #[test]
    fn document_bundle_includes_better_xcloud_only_in_classic_mode() {
        let mut cfg = AppConfig::default();
        let fake_bx = "// Better xCloud test payload\nwindow.__TEST_BX__ = 1;";

        let modern = build_document_bundle(&cfg, Some(fake_bx), "Chrome");
        assert!(!modern.contains("window.__TEST_BX__"));

        cfg.portal_mode = PortalMode::ClassicBetterXcloud;
        let classic = build_document_bundle(&cfg, Some(fake_bx), "Chrome");
        assert!(classic.contains("window.__TEST_BX__"));
        assert!(classic.contains("deviceType = 'windows'"));
    }

    #[test]
    fn allowed_ipc_and_navigation_hosts_match_windows() {
        assert!(is_allowed_ipc_origin("https://play.xbox.com/es-es"));
        assert!(is_allowed_ipc_origin("https://www.xbox.com/es-ES/play"));
        assert!(!is_allowed_ipc_origin("https://evil.com/play.xbox.com"));
        assert!(is_allowed_navigation_url(
            "https://login.live.com/oauth20_authorize.srf"
        ));
        assert!(!is_allowed_navigation_url("http://play.xbox.com/es-es"));
    }
}
