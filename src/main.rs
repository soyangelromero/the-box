#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! The Box — Ultra-optimized Dual-Mode Xbox Cloud Gaming & Remote Play client.
//!
//! # Structure
//!
//! The binary is a thin native host around a WebView2 instance:
//!
//! * [`config`] persists user settings and resolves the data directories.
//! * [`webview_net`] installs the WebView2 network/permission hooks and owns
//!   the document-start script bundle and the shared gamepad buffer.
//! * [`gamepad`] polls XInput on a background thread and publishes snapshots
//!   directly into that shared buffer (zero-IPC during gameplay).
//! * [`ipc`] defines the JSON messages exchanged with the injected scripts.
//! * [`regions`] measures TCP latency against the Xbox streaming regions.
//! * [`bx_updater`] downloads and caches the Better xCloud userscript.
//! * [`tray`] and [`win_opt`] provide the Windows tray menu and OS-level
//!   optimisation helpers.
//!
//! # Event loop
//!
//! `tao` drives a single UI thread. WebView2 IPC callbacks, tray menu events
//! and worker threads (region ping, Better xCloud update, memory trimming)
//! post [`UserEvent`] values into the loop; the loop updates [`AppState`] and
//! then talks back to the page through the IPC bridge or WebView2 messages.
//!
//! # Threading
//!
//! Only the UI thread touches the window, the WebView2 controller and the
//! configuration. The XInput thread receives a raw view of the shared buffer
//! and a proxy for non-hot-path notifications; it is shut down before the
//! buffer is released. Network and memory helpers use short-lived threads and
//! return their results through the event proxy.

mod app_update;
mod atomic_file;
mod bx_updater;
mod config;
mod gamepad;
mod i18n;
mod ipc;
mod regions;
mod tray;
mod webview_net;
mod win_opt;

use crate::i18n::tr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::platform::windows::WindowExtWindows;
use tao::window::{Fullscreen, WindowBuilder};
use tray_icon::menu::{MenuEvent, MenuId};
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows};

use crate::config::{AppConfig, PortalMode, ProcessPriority};
use crate::ipc::{BxScriptStatus, DiscoveredRegion, HostEvent, IpcRequest, MemorySnapshot};
use crate::tray::{AppTray, TrayAction};
use crate::webview_net::{NetInterceptState, WebViewNetController};

const BX_BRIDGE_JS: &str = include_str!("../assets/js/bx_bridge.js");
const I18N_JS: &str = include_str!("../assets/js/i18n.js");
const THE_BOX_CORE_JS: &str = include_str!("../assets/js/the_box_core.js");
const OVERLAY_UI_JS: &str = include_str!("../assets/js/overlay_ui.js");
const SPLASH_HTML: &str = include_str!("../assets/splash.html");

/// Delay before following the classic-portal `/migration/clear` redirect.
///
/// Navigating there in the same instant the `play.xbox.com` bounce is
/// cancelled leaves the request stalled for ~60 s in WebView2. Letting the
/// cancellation settle first makes the whole redirect chain finish in ~3 s.
const CLASSIC_MIGRATION_DELAY_MS: u64 = 500;

const MAX_SCREENSHOT_B64_BYTES: usize = 32 * 1024 * 1024;
const DEFAULT_WINDOW_TITLE: &str = "The Box — Xbox Cloud Gaming & Remote Play";

/// Events routed into the main `tao` event loop from IPC, tray, and worker threads.
enum UserEvent {
    Ipc(String),
    TrayMenu(MenuId),
    AppUpdated(Result<Option<app_update::Download>, String>),
    PingDone(Vec<regions::RegionPingResult>),
    BxUpdateDone(Result<BxScriptStatus, String>),
    MemoryMeasured(MemorySnapshot),
    GamepadMsg(gamepad::GamepadMessage),
    TrimDone {
        trimmed_root: bool,
        memory: MemorySnapshot,
        notify: bool,
    },
    NavigateTarget(String),
    ClassicMigration {
        url: String,
        generation: u64,
    },
    SuspendResult {
        generation: u64,
        ok: bool,
    },
    StartupWatchdog,
    ReloadPage,
}

struct AppState {
    config: AppConfig,
    bx_status: BxScriptStatus,
    bx_cached_raw: Option<String>,
    discovered_regions: Vec<DiscoveredRegion>,
    last_memory: MemorySnapshot,
    is_fullscreen: bool,
    is_streaming: bool,
    is_window_visible: bool,
    is_webview_suspended: bool,
    has_loaded_portal: bool,
    bx_reload_pending: bool,
    startup_watchdog_fired: bool,
    measure_in_flight: bool,
    suspend_requested: bool,
    suspend_generation: u64,
    startup_notice: Option<String>,
    ping_in_flight: bool,
    trim_in_flight: bool,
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
}

fn build_document_bundle(config: &AppConfig, bx_cached_raw: Option<&str>) -> String {
    let include_bx = config.portal_mode == PortalMode::ClassicBetterXcloud;
    let wrapped_bx = if include_bx {
        bx_cached_raw.map(bx_updater::wrap_better_xcloud_for_webview)
    } else {
        None
    };
    let mut out = ipc::config_bootstrap_script(config);
    out.push('\n');
    out.push_str("window.__THE_BOX_DEFAULTS__ = ");
    out.push_str(&serde_json::to_string(&AppConfig::default()).expect("serialize defaults"));
    out.push_str(";\n");
    out.push_str("window.__THE_BOX_SYSTEM_LANG__ = ");
    out.push_str(&serde_json::to_string(&i18n::system()).expect("serialize language"));
    out.push_str(";\n");
    out.reserve(
        I18N_JS.len()
            + BX_BRIDGE_JS.len()
            + THE_BOX_CORE_JS.len()
            + OVERLAY_UI_JS.len()
            + 2 // Bridge and core separators.
            + wrapped_bx.as_ref().map_or(0, |script| script.len() + 1),
    );
    out.push_str(I18N_JS);
    out.push_str(BX_BRIDGE_JS);
    out.push('\n');
    out.push_str(THE_BOX_CORE_JS);
    out.push('\n');
    if let Some(script) = wrapped_bx {
        out.push_str(&script);
        out.push('\n');
    }
    out.push_str(OVERLAY_UI_JS);
    out
}

fn send_host_event(webview: &WebView, event: &HostEvent) {
    let js = ipc::host_event_to_js(event);
    let _ = webview.evaluate_script(&js);
}

fn send_toast(webview: &WebView, level: &str, message: impl Into<String>) {
    send_host_event(
        webview,
        &HostEvent::Toast {
            level: level.to_string(),
            message: message.into(),
        },
    );
}

fn spawn_memory_measure(state: &mut AppState, proxy: EventLoopProxy<UserEvent>) {
    if state.measure_in_flight {
        return;
    }
    state.measure_in_flight = true;
    std::thread::spawn(move || {
        let snapshot = win_opt::measure_memory_tree();
        let _ = proxy.send_event(UserEvent::MemoryMeasured(snapshot));
    });
}

fn spawn_memory_trim(state: &mut AppState, proxy: EventLoopProxy<UserEvent>, notify: bool) {
    if state.trim_in_flight {
        return;
    }
    state.trim_in_flight = true;
    std::thread::spawn(move || {
        let trimmed_root = win_opt::trim_working_set();
        let memory = win_opt::measure_memory_tree();
        let _ = proxy.send_event(UserEvent::TrimDone {
            trimmed_root,
            memory,
            notify,
        });
    });
}

fn request_webview_suspend(
    state: &mut AppState,
    net_controller: &WebViewNetController,
    proxy: &EventLoopProxy<UserEvent>,
) {
    if state.is_streaming || state.is_webview_suspended || state.suspend_requested {
        return;
    }
    state.suspend_requested = true;
    state.suspend_generation = state.suspend_generation.wrapping_add(1);
    let generation = state.suspend_generation;
    let proxy = proxy.clone();
    net_controller.try_suspend_then(move |ok| {
        let _ = proxy.send_event(UserEvent::SuspendResult { generation, ok });
    });
}

fn resume_webview(state: &mut AppState, net_controller: &WebViewNetController) {
    state.suspend_generation = state.suspend_generation.wrapping_add(1);
    state.suspend_requested = false;
    state.is_webview_suspended = false;
    net_controller.resume();
}

fn spawn_bx_update(state: &mut AppState, webview: &WebView, proxy: EventLoopProxy<UserEvent>) {
    if state.bx_status.updating {
        return;
    }
    state.bx_status.updating = true;
    state.bx_status.last_error = None;
    send_host_event(
        webview,
        &HostEvent::BxStatus {
            status: state.bx_status.clone(),
        },
    );

    let scripts_dir = config::scripts_dir();
    std::thread::spawn(move || {
        let result = bx_updater::download_or_update(&scripts_dir);
        let _ = proxy.send_event(UserEvent::BxUpdateDone(result));
    });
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

fn is_allowed_auth_or_xbox_popup(url: &str) -> bool {
    if url == "about:blank" {
        return true;
    }
    let Some(host) = extract_https_host(url) else {
        return false;
    };
    is_allowed_host(
        &host,
        &[
            "xbox.com",
            "live.com",
            "microsoftonline.com",
            "microsoft.com",
            "msftauth.net",
            "msauth.net",
        ],
    )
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

/// Navigation performed once the updated document bundle finishes registering.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PostConfigAction {
    None,
    Reload,
    NavigateTarget,
}

fn apply_config_update(
    state: &mut AppState,
    new_config: AppConfig,
    action: PostConfigAction,
    announce_saved: bool,
    webview: &WebView,
    net_controller: &mut WebViewNetController,
    proxy: &EventLoopProxy<UserEvent>,
) {
    let old_config = state.config.clone();
    let old_mode = old_config.portal_mode;
    let old_locale = old_config.sanitized_locale();
    let old_low_latency = old_config.low_latency_flags;

    if let Err(err) = new_config.save() {
        send_toast(
            webview,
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
            webview,
            "info",
            tr(
                "Configuración guardada",
                "Settings saved",
                "Configurações salvas",
            ),
        );
    }

    // Toggling only the stats HUD needs no reload, cookie reset or bundle
    // rebuild; just push the new state to the page.
    let mut old_without_hud = old_config.clone();
    old_without_hud.show_stats_hud = state.config.show_stats_hud;
    if old_without_hud == state.config {
        send_host_event(webview, &state.sync_event());
        return;
    }

    // Changing the interface should never navigate or interrupt a session.
    old_without_hud.ui_language = state.config.ui_language;
    if old_without_hud == state.config {
        let bundle = build_document_bundle(&state.config, state.bx_cached_raw.as_deref());
        net_controller.set_document_bundle_then(&bundle, None);
        send_host_event(webview, &state.sync_event());
        return;
    }

    if state.config.bypass_country == crate::config::BypassCountry::Custom
        && state.config.resolved_bypass_ip().is_none()
    {
        send_toast(
            webview,
            "warn",
            tr(
                "IP de bypass personalizada inválida: bypass desactivado.",
                "Invalid custom IP. Country override disabled.",
                "IP personalizado inválido. Substituição de país desativada.",
            ),
        );
    }

    win_opt::apply_process_priority(state.config.process_priority);
    win_opt::set_webview_child_priority(
        state.is_streaming && state.config.process_priority != ProcessPriority::Normal,
    );
    if state.is_streaming {
        win_opt::set_prevent_sleep(state.config.prevent_sleep);
    }

    net_controller.update_net_state(
        state.config.block_telemetry,
        state.config.resolved_bypass_ip(),
        state.config.portal_mode == PortalMode::ClassicBetterXcloud,
        Some(state.config.classic_migration_url()),
    );

    // A bypass/locale change must not keep the territory resolved from the
    // previous cookie; clear it before the reload/navigation happens.
    let territory_changed = state.config.bypass_country != old_config.bypass_country
        || state.config.custom_bypass_ip != old_config.custom_bypass_ip
        || state.config.site_locale != old_config.site_locale
        || state.config.portal_mode != old_config.portal_mode;
    if territory_changed {
        net_controller.clear_territory_cookie();
    }

    let target_changed =
        state.config.portal_mode != old_mode || state.config.sanitized_locale() != old_locale;
    if target_changed {
        state.has_loaded_portal = false;
    }

    if state.config.portal_mode == PortalMode::ClassicBetterXcloud && state.bx_cached_raw.is_none()
    {
        state.bx_cached_raw = bx_updater::load_cached_script(&config::scripts_dir());
    }

    let bundle = build_document_bundle(&state.config, state.bx_cached_raw.as_deref());
    let nav_proxy = proxy.clone();
    let next_url = state.config.target_url();
    let effective_action = if target_changed {
        PostConfigAction::NavigateTarget
    } else {
        action
    };
    let on_bundle_ready: Option<Box<dyn FnOnce()>> = match effective_action {
        PostConfigAction::NavigateTarget => Some(Box::new(move || {
            let _ = nav_proxy.send_event(UserEvent::NavigateTarget(next_url));
        })),
        PostConfigAction::Reload => Some(Box::new(move || {
            let _ = nav_proxy.send_event(UserEvent::ReloadPage);
        })),
        PostConfigAction::None => None,
    };
    net_controller.set_document_bundle_then(&bundle, on_bundle_ready);

    let _ = webview.evaluate_script(&ipc::config_bootstrap_script(&state.config));

    if state.config.portal_mode == PortalMode::ClassicBetterXcloud && !state.bx_status.updating {
        let scripts_dir = config::scripts_dir();
        let should_update = !state.bx_status.installed
            || (state.config.auto_update_bx && bx_updater::auto_update_due(&scripts_dir));
        if should_update {
            spawn_bx_update(state, webview, proxy.clone());
        }
    }

    send_host_event(webview, &state.sync_event());

    if state.config.low_latency_flags != old_low_latency {
        send_toast(
            webview,
            "warn",
            tr(
                "Los flags GPU de WebView2 requieren reiniciar la app para aplicarse.",
                "Restart The Box to apply the WebView2 GPU settings.",
                "Reinicie o The Box para aplicar as opções de GPU do WebView2.",
            ),
        );
    }
}

fn switch_portal(
    state: &mut AppState,
    mode: PortalMode,
    webview: &WebView,
    net_controller: &mut WebViewNetController,
    proxy: &EventLoopProxy<UserEvent>,
) {
    let mut next = state.config.clone();
    next.portal_mode = mode;
    apply_config_update(
        state,
        next,
        PostConfigAction::NavigateTarget,
        false,
        webview,
        net_controller,
        proxy,
    );
}

fn quit_app(gamepad_bridge: &gamepad::GamepadBridge, control_flow: &mut ControlFlow) {
    gamepad_bridge.shutdown();
    win_opt::set_prevent_sleep(false);
    *control_flow = ControlFlow::Exit;
}

fn toggle_fullscreen(state: &mut AppState, window: &tao::window::Window, webview: &WebView) {
    state.is_fullscreen = !state.is_fullscreen;
    if state.is_fullscreen {
        window.set_fullscreen(Some(Fullscreen::Borderless(None)));
    } else {
        window.set_fullscreen(None);
    }
    send_host_event(webview, &state.sync_event());
}

fn download_update(sender: EventLoopProxy<UserEvent>) {
    std::thread::spawn(move || {
        let _ = sender.send_event(UserEvent::AppUpdated(app_update::download()));
    });
}

fn main() {
    // Preserve the existing configuration, login session and cached script
    // when upgrading from the pre-rename data directory.
    config::migrate_legacy_data_dir();

    let initial_config = AppConfig::load();
    i18n::activate(initial_config.ui_language);
    win_opt::apply_process_priority(initial_config.process_priority);

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title(DEFAULT_WINDOW_TITLE)
        .with_inner_size(LogicalSize::new(1280.0, 720.0))
        .with_min_inner_size(LogicalSize::new(800.0, 500.0))
        .build(&event_loop)
        .unwrap_or_else(|err| {
            panic!(
                "{}: {err}",
                tr(
                    "No se pudo crear la ventana principal",
                    "Could not create the main window",
                    "Não foi possível criar a janela principal",
                )
            )
        });

    if initial_config.start_fullscreen {
        window.set_fullscreen(Some(Fullscreen::Borderless(None)));
    }
    let mut web_context = WebContext::new(Some(config::webview_data_dir()));
    let ipc_proxy = proxy.clone();
    let chromium_args = webview_net::build_chromium_args(initial_config.low_latency_flags);

    let webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_html(i18n::splash(SPLASH_HTML))
        .with_additional_browser_args(chromium_args)
        .with_devtools(cfg!(debug_assertions))
        .with_background_color((15, 17, 21, 255))
        .with_ipc_handler(move |request| {
            let origin = request.uri().to_string();
            if !is_allowed_ipc_origin(&origin) {
                return;
            }
            let _ = ipc_proxy.send_event(UserEvent::Ipc(request.into_body()));
        })
        .with_new_window_req_handler(|url, _features| {
            if is_allowed_auth_or_xbox_popup(&url) {
                NewWindowResponse::Allow
            } else {
                NewWindowResponse::Deny
            }
        })
        .build(&window)
        .unwrap_or_else(|err| {
            panic!(
                "{}: {err}",
                tr(
                    "No se pudo inicializar WebView2",
                    "Could not start WebView2",
                    "Não foi possível iniciar o WebView2",
                )
            )
        });

    let classic_migration_generation = Arc::new(AtomicU64::new(0));
    let redirect_proxy = proxy.clone();
    let sink_generation = classic_migration_generation.clone();
    let mut net_controller = webview_net::attach_webview2_hooks(
        &webview,
        NetInterceptState {
            block_telemetry: initial_config.block_telemetry,
            bypass_ip: initial_config.resolved_bypass_ip(),
            classic_mode: initial_config.portal_mode == PortalMode::ClassicBetterXcloud,
            classic_migration_url: Some(initial_config.classic_migration_url()),
        },
        Arc::new(move |url: String| {
            if url.contains("/migration/clear") {
                // Navigating to /migration/clear in the same instant the
                // play.xbox.com navigation is cancelled leaves the request
                // stalled for ~60 s in WebView2. Letting the cancel settle
                // first makes the redirect complete in milliseconds.
                let generation = sink_generation.fetch_add(1, Ordering::SeqCst) + 1;
                let delayed = redirect_proxy.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(
                        CLASSIC_MIGRATION_DELAY_MS,
                    ));
                    let _ = delayed.send_event(UserEvent::ClassicMigration { url, generation });
                });
            } else {
                let _ = redirect_proxy.send_event(UserEvent::NavigateTarget(url));
            }
        }),
    )
    .unwrap_or_else(|err| {
        panic!(
            "{}: {err}",
            tr(
                "No se pudieron registrar los hooks nativos de WebView2",
                "Could not register native WebView2 hooks",
                "Não foi possível registrar os hooks nativos do WebView2",
            )
        )
    });

    // Declared AFTER `net_controller` on purpose: Rust drops locals in reverse
    // declaration order, so the gamepad thread stops before the shared buffer
    // owned by `net_controller` is released.
    let gp_shm = net_controller
        .gamepad_shm_ptr()
        .map(|ptr| unsafe { gamepad::GamepadShmView::from_raw(ptr) });
    let gp_proxy = proxy.clone();
    let gamepad_bridge = gamepad::GamepadBridge::start(window.hwnd(), gp_shm, move |msg| {
        let _ = gp_proxy.send_event(UserEvent::GamepadMsg(msg));
    });

    let scripts_dir = config::scripts_dir();
    let bx_status = bx_updater::get_status(&scripts_dir);
    let bx_cached_raw = if initial_config.portal_mode == PortalMode::ClassicBetterXcloud {
        bx_updater::load_cached_script(&scripts_dir)
    } else {
        None
    };

    let initial_bundle = build_document_bundle(&initial_config, bx_cached_raw.as_deref());
    let initial_url = initial_config.target_url();
    let startup_proxy = proxy.clone();
    net_controller.set_document_bundle_then(
        &initial_bundle,
        Some(Box::new(move || {
            let _ = startup_proxy.send_event(UserEvent::NavigateTarget(initial_url));
        })),
    );

    let mut state = AppState {
        is_fullscreen: initial_config.start_fullscreen,
        config: initial_config,
        bx_status,
        bx_cached_raw,
        discovered_regions: Vec::new(),
        last_memory: MemorySnapshot::default(),
        is_streaming: false,
        is_window_visible: true,
        is_webview_suspended: false,
        has_loaded_portal: false,
        bx_reload_pending: false,
        startup_watchdog_fired: false,
        measure_in_flight: false,
        suspend_requested: false,
        suspend_generation: 0,
        startup_notice: None,
        ping_in_flight: false,
        trim_in_flight: false,
    };

    if state.config.portal_mode == PortalMode::ClassicBetterXcloud && !state.bx_status.updating {
        let should_update = !state.bx_status.installed
            || (state.config.auto_update_bx && bx_updater::auto_update_due(&scripts_dir));
        if should_update {
            spawn_bx_update(&mut state, &webview, proxy.clone());
        }
    }

    // Only the native tray can enable executable updates. Keep this outside
    // AppConfig so a web page cannot opt the user in via update_config.
    let update_flag = config::app_data_dir().join("auto-update.enabled");
    let automatic = update_flag.is_file();
    let app_tray = match AppTray::new(automatic) {
        Ok(tray) => Some(tray),
        Err(err) => {
            state.startup_notice = Some(format!(
                "{}: {err}",
                tr(
                    "No se pudo crear la bandeja",
                    "Could not create the tray menu",
                    "Não foi possível criar o menu da bandeja"
                )
            ));
            None
        }
    };
    let tray_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
        let _ = tray_proxy.send_event(UserEvent::TrayMenu(event.id));
    })));

    let mut updating_app = automatic;
    let mut startup_check = automatic;
    if automatic {
        download_update(proxy.clone());
    }
    let watchdog_proxy = proxy.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(10));
        let _ = watchdog_proxy.send_event(UserEvent::StartupWatchdog);
    });

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                quit_app(&gamepad_bridge, control_flow);
            }
            // Suspend WebView2 while minimized to save CPU/RAM at idle, but
            // never while streaming, and resume it when the window is restored.
            // Note: tao 0.38 `Window::is_minimized` returns `bool` directly.
            Event::WindowEvent {
                event: WindowEvent::Resized(_),
                ..
            } => {
                let minimized = window.is_minimized();
                if minimized {
                    request_webview_suspend(&mut state, &net_controller, &proxy);
                } else if state.is_webview_suspended || state.suspend_requested {
                    resume_webview(&mut state, &net_controller);
                }
            }
            // Focus loss is only a memory hint; do not suspend on it.
            Event::WindowEvent {
                event: WindowEvent::Focused(focused),
                ..
            } => {
                if state.is_streaming {
                    net_controller.set_low_memory_mode(false);
                } else {
                    net_controller.set_low_memory_mode(!focused);
                }
            }
            Event::UserEvent(user_event) => match user_event {
                UserEvent::GamepadMsg(msg) => {
                    net_controller.post_web_message(&msg.to_wire_message());
                }
                UserEvent::NavigateTarget(url) => {
                    classic_migration_generation.fetch_add(1, Ordering::SeqCst);
                    let _ = webview.load_url(&url);
                }
                UserEvent::ClassicMigration { url, generation } => {
                    if state.config.portal_mode == PortalMode::ClassicBetterXcloud
                        && classic_migration_generation.load(Ordering::SeqCst) == generation
                    {
                        let _ = webview.load_url(&url);
                    }
                }
                UserEvent::SuspendResult { generation, ok } => {
                    if generation != state.suspend_generation {
                        // A stale success may have completed after a resume;
                        // undo it if the window should currently be visible.
                        if ok
                            && !state.suspend_requested
                            && !state.is_webview_suspended
                            && state.is_window_visible
                            && !window.is_minimized()
                        {
                            net_controller.resume();
                        }
                        return;
                    }
                    state.suspend_requested = false;
                    state.is_webview_suspended = ok;
                    if ok {
                        spawn_memory_trim(&mut state, proxy.clone(), false);
                    }
                }
                UserEvent::StartupWatchdog => {
                    if !state.has_loaded_portal && !state.startup_watchdog_fired {
                        state.startup_watchdog_fired = true;
                        let _ = webview.load_url(&state.config.target_url());
                    }
                }
                UserEvent::ReloadPage => {
                    classic_migration_generation.fetch_add(1, Ordering::SeqCst);
                    let _ = webview.evaluate_script("location.reload();");
                }
                UserEvent::Ipc(raw) => {
                    let Ok(req) = serde_json::from_str::<IpcRequest>(&raw) else {
                        return;
                    };
                    match req {
                        IpcRequest::Ready => {
                            state.has_loaded_portal = true;
                            if state.is_streaming {
                                state.is_streaming = false;
                                win_opt::set_prevent_sleep(false);
                                win_opt::set_webview_child_priority(false);
                                window.set_title(DEFAULT_WINDOW_TITLE);
                                gamepad_bridge.set_streaming(false);
                                gamepad_bridge.stop_all_rumble();
                                net_controller.set_low_memory_mode(false);
                            }
                            if state.is_webview_suspended || state.suspend_requested {
                                resume_webview(&mut state, &net_controller);
                            }
                            let posted = net_controller.post_gamepad_shared_buffer();
                            gamepad_bridge.set_shm_ready(posted);
                            gamepad_bridge.resync_all();
                            send_host_event(&webview, &state.sync_event());
                            if let Some(notice) = state.startup_notice.take() {
                                send_toast(&webview, "warn", notice);
                            }
                            spawn_memory_measure(&mut state, proxy.clone());
                        }
                        IpcRequest::GetState => {
                            send_host_event(&webview, &state.sync_event());
                            spawn_memory_measure(&mut state, proxy.clone());
                        }
                        IpcRequest::UpdateConfig { config, reload } => {
                            let previous = state.config.ui_language;
                            apply_config_update(
                                &mut state,
                                config,
                                if reload {
                                    PostConfigAction::Reload
                                } else {
                                    PostConfigAction::None
                                },
                                true,
                                &webview,
                                &mut net_controller,
                                &proxy,
                            );
                            if previous != state.config.ui_language {
                                if let Some(tray) = &app_tray {
                                    tray.refresh_language();
                                }
                            }
                            if !state.config.enable_vibration {
                                gamepad_bridge.stop_all_rumble();
                            }
                        }
                        IpcRequest::PingRegions => {
                            if !state.ping_in_flight {
                                state.ping_in_flight = true;
                                let ping_proxy = proxy.clone();
                                std::thread::spawn(move || {
                                    let results = regions::ping_all_regions(1200);
                                    let _ = ping_proxy.send_event(UserEvent::PingDone(results));
                                });
                            }
                        }
                        IpcRequest::UpdateBetterXcloud => {
                            spawn_bx_update(&mut state, &webview, proxy.clone());
                        }
                        IpcRequest::ToggleFullscreen => {
                            toggle_fullscreen(&mut state, &window, &webview);
                        }
                        IpcRequest::TrimMemory => {
                            spawn_memory_trim(&mut state, proxy.clone(), true);
                        }
                        IpcRequest::GetMemoryStats => {
                            spawn_memory_measure(&mut state, proxy.clone());
                        }
                        IpcRequest::Reload => {
                            classic_migration_generation.fetch_add(1, Ordering::SeqCst);
                            let _ = webview.evaluate_script("location.reload();");
                        }
                        IpcRequest::Navigate { url } => {
                            if is_allowed_navigation_url(&url) {
                                classic_migration_generation.fetch_add(1, Ordering::SeqCst);
                                let _ = webview.load_url(&url);
                            } else {
                                send_toast(
                                    &webview,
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
                                    &webview,
                                    "warn",
                                    tr(
                                        "Captura rechazada: excede el límite de 32 MB",
                                        "Screenshot exceeds the 32 MB limit",
                                        "A captura excede o limite de 32 MB",
                                    ),
                                );
                                return;
                            }
                            match ipc::decode_base64(&data_base64) {
                                Ok(bytes) if !bytes.is_empty() => {
                                    let path = sanitize_screenshot_path(name.as_deref());
                                    if let Some(parent) = path.parent() {
                                        let _ = std::fs::create_dir_all(parent);
                                    }
                                    match std::fs::write(&path, bytes) {
                                        Ok(()) => send_toast(
                                            &webview,
                                            "info",
                                            format!(
                                                "{}: {}",
                                                tr(
                                                    "Captura guardada",
                                                    "Screenshot saved",
                                                    "Captura salva"
                                                ),
                                                path.display()
                                            ),
                                        ),
                                        Err(err) => send_toast(
                                            &webview,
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
                                    &webview,
                                    "warn",
                                    tr("Captura vacía", "Empty screenshot", "Captura vazia"),
                                ),
                                Err(err) => send_toast(
                                    &webview,
                                    "error",
                                    format!(
                                        "{}: {err}",
                                        tr(
                                            "Captura inválida",
                                            "Invalid screenshot",
                                            "Captura inválida"
                                        )
                                    ),
                                ),
                            }
                        }
                        IpcRequest::DiscoveredRegions { regions } => {
                            state.discovered_regions = regions;
                            send_host_event(&webview, &state.sync_event());
                        }
                        IpcRequest::StreamStateChanged {
                            active,
                            title,
                            mode,
                        } => {
                            state.is_streaming = active;
                            net_controller.set_low_memory_mode(!active);
                            win_opt::set_prevent_sleep(active && state.config.prevent_sleep);
                            win_opt::set_webview_child_priority(
                                active && state.config.process_priority != ProcessPriority::Normal,
                            );
                            gamepad_bridge.set_streaming(active);
                            if !active {
                                gamepad_bridge.stop_all_rumble();
                                if state.bx_reload_pending {
                                    state.bx_reload_pending = false;
                                    let reload_proxy = proxy.clone();
                                    let _ = reload_proxy.send_event(UserEvent::ReloadPage);
                                }
                            }
                            let next_title = if !active {
                                DEFAULT_WINDOW_TITLE.to_string()
                            } else if let Some(game) =
                                title.as_deref().map(str::trim).filter(|s| !s.is_empty())
                            {
                                format!("The Box — {game}")
                            } else if mode.as_deref() == Some("remote_play") {
                                "The Box — Remote Play".to_string()
                            } else {
                                "The Box — Jugando en la nube".to_string()
                            };
                            window.set_title(&next_title);
                            if !active {
                                spawn_memory_trim(&mut state, proxy.clone(), false);
                            }
                        }
                        IpcRequest::BxNotification { level, message } => {
                            send_toast(&webview, &level, message);
                        }
                        IpcRequest::GamepadShmReady { ready } => {
                            gamepad_bridge.set_shm_ready(ready);
                        }
                        IpcRequest::GamepadRumble {
                            index,
                            strong,
                            weak,
                            duration_ms,
                            start_delay_ms,
                        } => {
                            if state.config.enable_vibration {
                                gamepad_bridge.set_rumble(
                                    index,
                                    strong,
                                    weak,
                                    duration_ms,
                                    start_delay_ms,
                                );
                            } else {
                                gamepad_bridge.stop_all_rumble();
                            }
                        }
                        IpcRequest::CloseApp => {
                            quit_app(&gamepad_bridge, control_flow);
                        }
                    }
                }
                UserEvent::AppUpdated(result) => {
                    updating_app = false;
                    let silent = std::mem::take(&mut startup_check);
                    if silent && !update_flag.is_file() {
                        return;
                    }
                    match result.and_then(|item| item.map(app_update::finish).transpose()) {
                        Ok(Some(version)) => send_toast(
                            &webview,
                            "info",
                            format!(
                                "The Box {version} · {}",
                                tr(
                                    "Instalado. Se activará al volver a abrir la aplicación.",
                                    "Installed. Restart the app to use it.",
                                    "Instalado. Reabra o aplicativo para usar a nova versão."
                                )
                            ),
                        ),
                        Ok(None) if silent => {}
                        Ok(None) => send_toast(
                            &webview,
                            "info",
                            tr(
                                "The Box está al día",
                                "The Box is up to date",
                                "O The Box está atualizado",
                            ),
                        ),
                        Err(err) => send_toast(
                            &webview,
                            "error",
                            format!(
                                "{}: {err}",
                                tr(
                                    "No se pudo actualizar The Box",
                                    "Could not update The Box",
                                    "Não foi possível atualizar o The Box"
                                )
                            ),
                        ),
                    }
                }
                UserEvent::TrayMenu(menu_id) => {
                    let Some(action) = app_tray
                        .as_ref()
                        .and_then(|tray| tray.match_menu_id(&menu_id))
                    else {
                        return;
                    };
                    match action {
                        TrayAction::ToggleWindow => {
                            state.is_window_visible = !state.is_window_visible;
                            window.set_visible(state.is_window_visible);
                            if state.is_window_visible {
                                resume_webview(&mut state, &net_controller);
                                window.set_focus();
                            } else {
                                request_webview_suspend(&mut state, &net_controller, &proxy);
                            }
                        }
                        TrayAction::TogglePanel => {
                            if !state.is_window_visible || window.is_minimized() {
                                state.is_window_visible = true;
                                window.set_minimized(false);
                                window.set_visible(true);
                                resume_webview(&mut state, &net_controller);
                                window.set_focus();
                            } else if state.is_webview_suspended || state.suspend_requested {
                                resume_webview(&mut state, &net_controller);
                            }
                            send_host_event(&webview, &HostEvent::TogglePanel);
                        }
                        TrayAction::SwitchToPlayXbox | TrayAction::SwitchToClassicBx => {
                            let mode = if action == TrayAction::SwitchToPlayXbox {
                                PortalMode::PlayXbox
                            } else {
                                PortalMode::ClassicBetterXcloud
                            };
                            switch_portal(&mut state, mode, &webview, &mut net_controller, &proxy);
                        }
                        TrayAction::ToggleFullscreen => {
                            toggle_fullscreen(&mut state, &window, &webview);
                        }
                        TrayAction::TrimMemory => {
                            spawn_memory_trim(&mut state, proxy.clone(), false);
                        }
                        TrayAction::Reload => {
                            classic_migration_generation.fetch_add(1, Ordering::SeqCst);
                            let _ = webview.evaluate_script("location.reload();");
                        }
                        TrayAction::UpdateApp => {
                            if !updating_app {
                                updating_app = true;
                                send_toast(
                                    &webview,
                                    "info",
                                    tr(
                                        "Buscando actualizaciones de The Box…",
                                        "Checking for The Box updates…",
                                        "Procurando atualizações do The Box…",
                                    ),
                                );
                                download_update(proxy.clone());
                            }
                        }
                        TrayAction::ToggleUpdates => {
                            if let Some(tray) = &app_tray {
                                let enabled = tray.auto_updates.is_checked();
                                let saved = if enabled {
                                    std::fs::write(&update_flag, [])
                                } else {
                                    std::fs::remove_file(&update_flag)
                                };
                                if let Err(error) = saved {
                                    tray.auto_updates.set_checked(update_flag.is_file());
                                    send_toast(
                                        &webview,
                                        "error",
                                        format!(
                                            "{}: {error}",
                                            tr(
                                                "No se pudo guardar la preferencia",
                                                "Could not save preference",
                                                "Não foi possível salvar a preferência"
                                            )
                                        ),
                                    );
                                }
                            }
                        }
                        TrayAction::Quit => {
                            quit_app(&gamepad_bridge, control_flow);
                        }
                    }
                }
                UserEvent::PingDone(results) => {
                    state.ping_in_flight = false;
                    send_host_event(&webview, &HostEvent::PingResults { results });
                }
                UserEvent::BxUpdateDone(result) => match result {
                    Ok(status) => {
                        state.bx_status = status;
                        state.bx_cached_raw =
                            bx_updater::load_cached_script(&config::scripts_dir());
                        let bundle =
                            build_document_bundle(&state.config, state.bx_cached_raw.as_deref());

                        let ver = state
                            .bx_status
                            .version
                            .as_deref()
                            .unwrap_or("latest")
                            .to_string();

                        let on_done: Option<Box<dyn FnOnce()>> =
                            if state.config.portal_mode == PortalMode::ClassicBetterXcloud {
                                if state.is_streaming {
                                    state.bx_reload_pending = true;
                                    None
                                } else {
                                    let reload_proxy = proxy.clone();
                                    if !state.has_loaded_portal {
                                        let next_url = state.config.target_url();
                                        Some(Box::new(move || {
                                            let _ = reload_proxy
                                                .send_event(UserEvent::NavigateTarget(next_url));
                                        }))
                                    } else {
                                        Some(Box::new(move || {
                                            let _ = reload_proxy.send_event(UserEvent::ReloadPage);
                                        }))
                                    }
                                }
                            } else {
                                None
                            };
                        net_controller.set_document_bundle_then(&bundle, on_done);

                        send_host_event(
                            &webview,
                            &HostEvent::BxStatus {
                                status: state.bx_status.clone(),
                            },
                        );
                        send_toast(
                            &webview,
                            "info",
                            format!("Better xCloud {ver} · {}", tr("Listo", "Ready", "Pronto")),
                        );
                    }
                    Err(err) => {
                        state.bx_status.updating = false;
                        state.bx_status.last_error = Some(err.clone());
                        send_host_event(
                            &webview,
                            &HostEvent::BxStatus {
                                status: state.bx_status.clone(),
                            },
                        );
                        send_toast(&webview, "error", err);
                    }
                },
                UserEvent::MemoryMeasured(memory) => {
                    state.measure_in_flight = false;
                    state.last_memory = memory.clone();
                    send_host_event(&webview, &HostEvent::MemoryStats { memory });
                }
                UserEvent::TrimDone {
                    trimmed_root,
                    memory,
                    notify,
                } => {
                    state.trim_in_flight = false;
                    state.last_memory = memory.clone();
                    send_host_event(&webview, &HostEvent::MemoryStats { memory });
                    if notify {
                        let msg = if trimmed_root {
                            format!(
                                "{}: {:.0} MB",
                                tr(
                                    "RAM optimizada · uso actual",
                                    "Memory trimmed · current usage",
                                    "RAM otimizada · uso atual"
                                ),
                                state.last_memory.total_mb
                            )
                        } else {
                            tr(
                                "Se intentó liberar RAM del árbol de procesos",
                                "Tried to free memory across app processes",
                                "Tentativa de liberar memória dos processos do aplicativo",
                            )
                            .to_string()
                        };
                        send_toast(&webview, "info", msg);
                    }
                }
            },
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_allowlist_rejects_backslash_and_spoofed_domains() {
        assert!(!is_allowed_auth_or_xbox_popup(
            r"https://evil.com\@xbox.com/x"
        ));
        assert!(!is_allowed_navigation_url(
            r"https://evil.com\@play.xbox.com/es-ES/play"
        ));
        assert!(!is_allowed_auth_or_xbox_popup(
            "https://evil-xbox.com/login"
        ));
        assert!(!is_allowed_navigation_url("javascript:alert(1)"));
        assert!(!is_allowed_navigation_url(
            "http://play.xbox.com/es-ES/play"
        ));

        assert!(is_allowed_auth_or_xbox_popup("about:blank"));
        assert!(is_allowed_auth_or_xbox_popup(
            "https://login.live.com/oauth20_authorize.srf"
        ));
        assert!(is_allowed_navigation_url(
            "https://play.xbox.com/es-ES/play"
        ));
        assert!(is_allowed_navigation_url("https://www.xbox.com/es-ES/play"));
    }

    #[test]
    fn ipc_origin_allows_only_https_xbox_portals() {
        assert!(is_allowed_ipc_origin("https://play.xbox.com/es-ES/play"));
        assert!(is_allowed_ipc_origin("https://www.xbox.com/en-US/play"));
        assert!(!is_allowed_ipc_origin("https://login.live.com/oauth20"));
        assert!(!is_allowed_ipc_origin("https://evil.com/play"));
        assert!(!is_allowed_ipc_origin(r"https://evil.com\@play.xbox.com/"));
        assert!(!is_allowed_ipc_origin("http://play.xbox.com/es-ES/play"));
    }

    #[test]
    fn screenshot_path_strips_traversal() {
        let path = sanitize_screenshot_path(Some("../../evil/name?.png"));
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(!name.contains('/'));
        assert!(!name.contains('\\'));
        assert!(name.ends_with(".png"));
    }
}
