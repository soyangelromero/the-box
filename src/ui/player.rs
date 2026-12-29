//! Player: connection screen, error screen, video, statistics and toolbar.
//!
//! The connection lifecycle is driven exclusively by typed [`ConnectStage`]
//! events through [`ConnectionStepperModel`]; human-readable strings only feed
//! labels and never change its state.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk4::prelude::*;
use gtk4::{gdk, glib};
use gtk4::{
    Align, Box as GtkBox, Button, ContentFit, EventControllerKey, EventControllerMotion, Expander,
    GestureClick, Label, Orientation, Overlay, Picture, PolicyType, Revealer,
    RevealerTransitionType, ScrolledWindow, Stack,
};

use super::art::{Icon, ProgressLine};
use super::home::hero_label;
use super::hud::Hud;
use super::icons;
use crate::i18n::tr;
use crate::types::{
    ConnectStage, DmabufFrame, FramePixels, StreamFailure, StreamKind, StreamStats, VideoFrame,
    VoiceState,
};

const ELAPSED_TICK: Duration = Duration::from_secs(1);
const TOOLBAR_TICK_MS: u64 = 500;
const TOOLBAR_IDLE_MS: u64 = 2500;
/// Longer grace period while the pointer rests on the toolbar. It is bounded
/// so a mouse parked there while playing with a gamepad never pins it open.
const TOOLBAR_HOVER_IDLE_MS: u64 = 6000;
const TOOLBAR_ANIMATION_MS: u32 = 180;
/// Minimum pointer travel, in logical pixels, that counts as user activity.
const POINTER_DEADBAND_PX: f64 = 4.0;
/// Height of the strip at the top of the player that reveals the toolbar.
const TOP_EDGE_REVEAL_PX: f64 = 8.0;

/// User intents emitted by the player view to the coordinator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerAction {
    Cancel,
    Retry,
    Back,
    OpenLog,
    CopyLog,
    ToggleHud,
    ToggleMicrophone,
    WriteToConsole,
    ToggleFullscreen,
    Settings,
    Keyframe,
    Disconnect,
}

fn stage_index(stage: ConnectStage) -> usize {
    match stage {
        ConnectStage::Session => 0,
        ConnectStage::Console => 1,
        ConnectStage::Sdp => 2,
        ConnectStage::Ice => 3,
        ConnectStage::Channels => 4,
        ConnectStage::Video => 5,
    }
}

/// Pure, monotonic state machine of the connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionStepperModel {
    kind: StreamKind,
    stage: ConnectStage,
    connected: bool,
    failed: Option<ConnectStage>,
}

impl ConnectionStepperModel {
    pub fn new(kind: StreamKind) -> Self {
        Self {
            kind,
            stage: ConnectStage::Session,
            connected: false,
            failed: None,
        }
    }

    pub fn begin(&mut self, kind: StreamKind) {
        self.kind = kind;
        self.stage = ConnectStage::Session;
        self.connected = false;
        self.failed = None;
    }

    /// Advances monotonically while connecting. Stale or out-of-order events
    /// after connection or failure are ignored.
    pub fn advance(&mut self, stage: ConnectStage) {
        if self.connected || self.failed.is_some() {
            return;
        }
        if stage_index(stage) > stage_index(self.stage) {
            self.stage = stage;
        }
    }

    /// Returns `true` only for the call that makes the transition, so repeated
    /// notifications for the same connection can be ignored.
    pub fn mark_connected(&mut self) -> bool {
        let newly_connected = !self.connected;
        self.connected = true;
        self.stage = ConnectStage::Video;
        self.failed = None;
        newly_connected
    }

    pub fn mark_failed(&mut self, stage: ConnectStage) {
        self.connected = false;
        self.stage = stage;
        self.failed = Some(stage);
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    pub fn kind(&self) -> StreamKind {
        self.kind
    }

    pub fn stage(&self) -> ConnectStage {
        self.stage
    }

    /// How far along the connection is, always leaving room for what is next.
    pub fn fraction(&self) -> f32 {
        if self.connected {
            1.0
        } else {
            (stage_index(self.stage) + 1) as f32 / 7.0
        }
    }
}

/// What is happening, said the way a person would.
fn stage_detail(stage: ConnectStage, kind: StreamKind) -> &'static str {
    let cloud = kind == StreamKind::Cloud;
    match stage {
        ConnectStage::Session => tr(
            "Hablando con Xbox…",
            "Talking to Xbox…",
            "Falando com o Xbox…",
        ),
        ConnectStage::Console if cloud => tr(
            "Buscando un sitio para ti en la nube…",
            "Finding you a spot in the cloud…",
            "Procurando um lugar para você na nuvem…",
        ),
        ConnectStage::Console => tr(
            "Despertando tu consola…",
            "Waking your console…",
            "Acordando seu console…",
        ),
        ConnectStage::Sdp | ConnectStage::Ice => tr(
            "Buscando el mejor camino por la red…",
            "Finding the best way through the network…",
            "Procurando o melhor caminho pela rede…",
        ),
        ConnectStage::Channels => tr(
            "Conectando el mando…",
            "Connecting the controller…",
            "Conectando o controle…",
        ),
        ConnectStage::Video => tr(
            "Ya casi. Falta la primera imagen…",
            "Almost there. Waiting for the first picture…",
            "Quase lá. Falta a primeira imagem…",
        ),
    }
}

/// Formats an elapsed duration as `M:SS`.
pub fn format_elapsed(secs: u64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// A short, localized explanation for a typed stream failure code.
pub fn failure_text(code: &str) -> &'static str {
    match code {
        "video_stalled" => tr(
            "El vídeo dejó de llegar. Revisa tu conexión y vuelve a intentarlo.",
            "Video stopped arriving. Check your connection and try again.",
            "O vídeo parou de chegar. Verifique sua conexão e tente novamente.",
        ),
        "host_disconnected" => tr(
            "Xbox finalizó la transmisión.",
            "Xbox ended the stream.",
            "O Xbox encerrou a transmissão.",
        ),
        "decoder_failed" => tr(
            "Falló el decodificador de vídeo. Al reintentar se usará una alternativa.",
            "The video decoder failed. Retrying will use a fallback.",
            "O decodificador de vídeo falhou. Ao tentar novamente será usada uma alternativa.",
        ),
        "missing_msal_lpt" => tr(
            "No se pudo autorizar la transmisión. Vuelve a iniciar sesión.",
            "The stream could not be authorized. Sign in again.",
            "Não foi possível autorizar a transmissão. Entre novamente.",
        ),
        "channels_closed" => tr(
            "Se cerró el canal de control o de entrada. Vuelve a conectar.",
            "The control or input channel closed. Connect again.",
            "O canal de controle ou de entrada foi fechado. Conecte novamente.",
        ),
        "channels_timeout" => tr(
            "Los canales de datos no se abrieron a tiempo.",
            "The data channels did not open in time.",
            "Os canais de dados não abriram a tempo.",
        ),
        "no_video_pad" | "no_video_frame" => tr(
            "La conexión se abrió, pero no llegó vídeo.",
            "The connection opened, but no video arrived.",
            "A conexão foi aberta, mas o vídeo não chegou.",
        ),
        "console_timeout" => tr(
            "El servidor o la consola no respondió a tiempo. Comprueba que esté disponible.",
            "The server or console did not respond in time. Check that it is available.",
            "O servidor ou console não respondeu a tempo. Verifique se está disponível.",
        ),
        "connection_closed" => tr(
            "La conexión se cerró de forma inesperada.",
            "The connection closed unexpectedly.",
            "A conexão foi encerrada inesperadamente.",
        ),
        "queue_timeout" => tr(
            "La cola tardó demasiado. Prueba más tarde.",
            "The queue took too long. Try again later.",
            "A fila demorou demais. Tente mais tarde.",
        ),
        "start_session_failed" => tr(
            "Xbox no pudo crear la sesión.",
            "Xbox could not create the session.",
            "O Xbox não conseguiu criar a sessão.",
        ),
        "session_state_failed" => tr(
            "No se pudo consultar el estado de la sesión. Revisa tu conexión y vuelve a intentarlo.",
            "The session status could not be checked. Check your connection and try again.",
            "Não foi possível verificar o estado da sessão. Verifique sua conexão e tente novamente.",
        ),
        _ if code.starts_with("session_") => tr(
            "Xbox cerró la sesión antes de empezar.",
            "Xbox closed the session before it started.",
            "O Xbox encerrou a sessão antes de começar.",
        ),
        "msal_connect_failed" | "control_auth_failed" => tr(
            "No se pudo autorizar la conexión.",
            "The connection could not be authorized.",
            "Não foi possível autorizar a conexão.",
        ),
        _ if code.starts_with("pipeline_") => tr(
            "Falló el reproductor de vídeo.",
            "The video player failed.",
            "O reprodutor de vídeo falhou.",
        ),
        _ if code.starts_with("sdp_") => tr(
            "No se pudo negociar la conexión con Xbox.",
            "The connection could not be negotiated with Xbox.",
            "Não foi possível negociar a conexão com o Xbox.",
        ),
        _ if code.starts_with("ice_") || code == "peer_connection_failed" => tr(
            "No se pudo establecer la conexión de red. Revisa tu red, VPN o cortafuegos.",
            "A network connection could not be established. Check your network, VPN or firewall.",
            "Não foi possível estabelecer a conexão de rede. Verifique sua rede, VPN ou firewall.",
        ),
        _ if code.starts_with("keepalive_") => tr(
            "No se pudo mantener la sesión: caducó o Xbox dejó de responder.",
            "The session could not be kept alive: it expired or Xbox stopped responding.",
            "Não foi possível manter a sessão: ela expirou ou o Xbox parou de responder.",
        ),
        _ if code.starts_with("auth_") => tr(
            "No se pudo renovar tu sesión de Xbox.",
            "Your Xbox session could not be renewed.",
            "Não foi possível renovar sua sessão do Xbox.",
        ),
        _ => tr(
            "Algo salió mal con la transmisión. Vuelve a intentarlo.",
            "Something went wrong with the stream. Try again.",
            "Algo deu errado na transmissão. Tente novamente.",
        ),
    }
}

/// Failures raised by the UI carry an already meaningful, localized detail.
fn detail_is_user_facing(code: &str) -> bool {
    matches!(
        code,
        "api_unavailable" | "auth_refresh_failed" | "stream_start_failed" | "stream_error"
    )
}

/// Keeps the HUD below the toolbar while it is open.
fn hud_top_margin(toolbar_open: bool) -> i32 {
    if toolbar_open {
        72
    } else {
        20
    }
}

fn fullscreen_tooltip(fullscreen: bool) -> &'static str {
    if fullscreen {
        tr(
            "Salir de pantalla completa (F11)",
            "Exit fullscreen (F11)",
            "Sair da tela cheia (F11)",
        )
    } else {
        tr(
            "Pantalla completa (F11)",
            "Fullscreen (F11)",
            "Tela cheia (F11)",
        )
    }
}

/// Whether the floating toolbar must collapse after inactivity.
pub fn should_collapse_toolbar(
    inactivity_ms: u64,
    has_focus: bool,
    hovered: bool,
    settings_open: bool,
    is_streaming: bool,
) -> bool {
    let idle_limit_ms = if hovered {
        TOOLBAR_HOVER_IDLE_MS
    } else {
        TOOLBAR_IDLE_MS
    };
    is_streaming && !has_focus && !settings_open && inactivity_ms >= idle_limit_ms
}

/// What a `motion` event over the player means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PointerMotion {
    /// No real movement; must not have any effect.
    Synthetic,
    /// Movement over the video: shows the cursor but not the toolbar.
    Cursor,
    /// Movement at the top edge or over the open toolbar.
    Toolbar,
}

/// Classifies a pointer position against the last accepted one.
///
/// GTK re-sends `motion` with unchanged coordinates on every relayout,
/// including each frame of the toolbar animation, so only real travel counts.
/// Comparing with the last accepted position lets slow movement add up, and
/// crossing into the top edge counts however short the last step was.
fn classify_pointer_motion(
    last: Option<(f64, f64)>,
    current: (f64, f64),
    toolbar_hovered: bool,
) -> PointerMotion {
    let at_top_edge = current.1 <= TOP_EDGE_REVEAL_PX;
    let moved = match last {
        Some((x, y)) => {
            (current.0 - x).hypot(current.1 - y) >= POINTER_DEADBAND_PX
                || (at_top_edge && y > TOP_EDGE_REVEAL_PX)
        }
        None => true,
    };
    if !moved {
        PointerMotion::Synthetic
    } else if at_top_edge || toolbar_hovered {
        PointerMotion::Toolbar
    } else {
        PointerMotion::Cursor
    }
}

fn elapsed_ms(since: Option<Instant>) -> u64 {
    since
        .map(|instant| instant.elapsed().as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(u64::MAX)
}

fn sanitize_detail(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return tr(
            "Sin detalles disponibles.",
            "No details available.",
            "Sem detalhes disponíveis.",
        )
        .to_string();
    }
    trimmed
        .chars()
        .map(|ch| {
            if ch.is_control() && ch != '\n' && ch != '\t' {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

fn sanitize_log(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return tr(
            "Sin registro de diagnóstico disponible.",
            "No diagnostic log available.",
            "Nenhum registro de diagnóstico disponível.",
        )
        .to_string();
    }
    trimmed
        .chars()
        .map(|ch| {
            if ch.is_control() && ch != '\n' && ch != '\t' {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

fn stop_timer(slot: &RefCell<Option<glib::SourceId>>) {
    if let Some(source_id) = slot.borrow_mut().take() {
        source_id.remove();
    }
}

struct PlayerInner {
    /// Turn of the screen that draws the last picture given.
    drawing: Cell<i64>,
    root: Overlay,
    picture: Picture,
    /// Connection and error screens, over the artwork of the game.
    stage_stack: Stack,
    connecting_title: Label,
    progress_line: ProgressLine,
    status_detail: Label,
    detail_is_default: Cell<bool>,
    timer_label: Label,
    cancel_label: Label,
    error_title: Label,
    error_meta: Label,
    error_detail: Label,
    retry_button: Button,
    open_log_button: Button,
    copy_log_button: Button,
    back_button: Button,
    diagnostic_expander: Expander,
    diagnostic_label: Label,
    toolbar_revealer: Revealer,
    toolbar_box: GtkBox,
    toolbar_target: Label,
    toolbar_buttons: Vec<Button>,
    hud_button: Button,
    microphone_button: Button,
    /// Only on the player's own console, which never asks for a text.
    write_button: Button,
    microphone_icon: Icon,
    /// Says that the microphone is open, also while the bar is hidden.
    voice_badge: GtkBox,
    voice: Cell<VoiceState>,
    microphone_shortcut: RefCell<String>,
    keyframe_button: Button,
    settings_button: Button,
    fullscreen_button: Button,
    fullscreen_icon: Icon,
    disconnect_button: Button,
    hud: Hud,
    reconnect_pill: Label,
    had_video: Cell<bool>,
    model: RefCell<ConnectionStepperModel>,
    target: RefCell<String>,
    failure: RefCell<Option<StreamFailure>>,
    diagnostic_log: RefCell<String>,
    hud_visible: Cell<bool>,
    settings_open: Cell<bool>,
    elapsed_secs: Cell<u64>,
    connecting_started: RefCell<Option<Instant>>,
    /// Last action that keeps the toolbar open.
    last_activity: Cell<Option<Instant>>,
    /// Last real pointer movement, which keeps the cursor visible.
    last_pointer_move: Cell<Option<Instant>>,
    cursor_hidden: Cell<bool>,
    fullscreen: Cell<bool>,
    last_pointer_pos: Cell<Option<(f64, f64)>>,
    toolbar_hovered: Cell<bool>,
    connecting_timer: RefCell<Option<glib::SourceId>>,
    toolbar_timer: RefCell<Option<glib::SourceId>>,
}

impl PlayerInner {
    fn stop_connecting_timer(&self) {
        stop_timer(&self.connecting_timer);
    }

    fn stop_toolbar_timer(&self) {
        stop_timer(&self.toolbar_timer);
    }

    fn tick_connecting(&self) {
        if let Some(started) = *self.connecting_started.borrow() {
            let secs = started.elapsed().as_secs();
            self.elapsed_secs.set(secs);
            self.timer_label.set_text(&format_elapsed(secs));
        }
    }

    fn toolbar_has_focus(&self) -> bool {
        self.toolbar_box.has_focus() || self.toolbar_buttons.iter().any(|button| button.has_focus())
    }

    /// Moves keyboard focus to the video, so no toolbar button holds it.
    fn focus_video(&self) {
        self.picture.set_focusable(true);
        let _ = self.picture.grab_focus();
    }

    fn show_cursor(&self) {
        self.last_pointer_move.set(Some(Instant::now()));
        if self.cursor_hidden.replace(false) {
            self.root.set_cursor_from_name(None);
        }
    }

    fn hide_idle_cursor(&self) {
        if !self.settings_open.get()
            && elapsed_ms(self.last_pointer_move.get()) >= TOOLBAR_IDLE_MS
            && !self.cursor_hidden.replace(true)
        {
            self.root.set_cursor_from_name(Some("none"));
        }
    }

    fn show_toolbar(&self) {
        self.last_activity.set(Some(Instant::now()));
        self.show_cursor();
        if self.model.borrow().is_connected() {
            self.toolbar_revealer.set_visible(true);
            self.toolbar_revealer.set_can_target(true);
            self.toolbar_revealer.set_reveal_child(true);
            self.set_top_margin(true);
        }
    }

    /// Stops the toolbar from taking input at once; the widget itself is hidden
    /// when the slide-up animation ends.
    fn collapse_toolbar(&self) {
        self.toolbar_hovered.set(false);
        self.toolbar_revealer.set_can_target(false);
        self.toolbar_revealer.set_reveal_child(false);
        self.hide_collapsed_toolbar();
    }

    fn hide_collapsed_toolbar(&self) {
        let revealer = &self.toolbar_revealer;
        if !revealer.reveals_child() && !revealer.is_child_revealed() {
            revealer.set_visible(false);
            self.set_top_margin(false);
        }
    }

    fn set_top_margin(&self, toolbar_open: bool) {
        let margin = hud_top_margin(toolbar_open);
        self.hud.widget().set_margin_top(margin);
        self.voice_badge.set_margin_top(margin);
    }

    fn render_voice(&self) {
        let voice = self.voice.get();
        let on = matches!(voice, VoiceState::Opening | VoiceState::On { .. });
        let class = |widget: &gtk4::Widget, name: &str, wanted: bool| {
            if wanted {
                widget.add_css_class(name);
            } else {
                widget.remove_css_class(name);
            }
        };
        self.microphone_icon
            .set_path(if on { icons::MIC } else { icons::MIC_OFF });
        class(self.microphone_button.upcast_ref(), "voice-on", on);
        class(
            self.voice_badge.upcast_ref(),
            "speaking",
            voice == VoiceState::On { speaking: true },
        );
        self.voice_badge.set_visible(on);
        let text = if on {
            tr(
                "Cerrar el micrófono",
                "Turn the microphone off",
                "Desligar o microfone",
            )
        } else {
            tr(
                "Abrir el micrófono",
                "Turn the microphone on",
                "Ligar o microfone",
            )
        };
        let text = format!("{text} ({})", self.microphone_shortcut.borrow());
        self.microphone_button.set_tooltip_text(Some(&text));
        self.microphone_button
            .update_property(&[gtk4::accessible::Property::Label(&text)]);
    }

    fn tick_toolbar(&self) {
        if !self.model.borrow().is_connected() {
            return;
        }
        if !self.toolbar_revealer.reveals_child() {
            self.hide_idle_cursor();
            return;
        }
        let collapse = should_collapse_toolbar(
            elapsed_ms(self.last_activity.get()),
            self.toolbar_has_focus(),
            self.toolbar_hovered.get(),
            self.settings_open.get(),
            true,
        );
        if collapse {
            // The window may be inactive with a toolbar button as focus widget.
            if self.toolbar_buttons.iter().any(|button| button.is_focus()) {
                self.focus_video();
            }
            self.collapse_toolbar();
            self.hide_idle_cursor();
        }
    }

    fn on_motion(&self, x: f64, y: f64) {
        let motion = classify_pointer_motion(
            self.last_pointer_pos.get(),
            (x, y),
            self.toolbar_hovered.get(),
        );
        match motion {
            PointerMotion::Synthetic => return,
            PointerMotion::Cursor => {
                self.show_cursor();
                // Back to the mouse: leftover keyboard focus must not pin it.
                if self.toolbar_has_focus() {
                    self.focus_video();
                }
            }
            PointerMotion::Toolbar => self.show_toolbar(),
        }
        self.last_pointer_pos.set(Some((x, y)));
    }

    fn on_pointer_leave(&self) {
        self.last_pointer_pos.set(None);
    }

    fn update_hud_visibility(&self) {
        let streaming = self.model.borrow().is_connected();
        self.hud
            .widget()
            .set_visible(self.hud_visible.get() && streaming);
    }

    fn update_title(&self) {
        let target = self.target.borrow();
        let title = match target.trim() {
            "" => "Xbox",
            name => name,
        };
        self.connecting_title.set_text(title);
        self.toolbar_target.set_text(title);
    }

    fn update_progress(&self) {
        self.progress_line
            .set_fraction(self.model.borrow().fraction());
    }

    /// Black behind the video, the artwork behind everything else.
    fn set_live(&self, live: bool) {
        if live {
            self.root.add_css_class("live");
        } else {
            self.root.remove_css_class("live");
        }
    }

    fn apply_failure_labels(&self) {
        let failure = self.failure.borrow().clone();
        let Some(failure) = failure else {
            return;
        };
        let title = if self.had_video.get() {
            tr(
                "Se cortó la partida",
                "The game was cut off",
                "A partida foi interrompida",
            )
        } else {
            tr(
                "No pudimos conectar",
                "We could not connect",
                "Não conseguimos conectar",
            )
        };
        self.error_title.set_label(title);
        let target = self.target.borrow();
        let trimmed = target.trim();
        let target_text = if trimmed.is_empty() {
            tr("Transmisión", "Stream", "Transmissão")
        } else {
            trimmed
        };
        // For whoever reads the technical details, next to the log.
        let meta = format!(
            "{target_text} · {:?} · {} · {} s",
            failure.stage,
            failure.code,
            self.elapsed_secs.get()
        );
        self.error_meta.set_label(&meta);
        let detail = sanitize_detail(&failure.detail);
        if detail_is_user_facing(failure.code) {
            self.error_detail
                .set_label(&format!("{}\n{detail}", failure_text(failure.code)));
        } else {
            self.error_detail.set_label(failure_text(failure.code));
        }
        self.error_detail.set_tooltip_text(Some(&detail));
        // Always offered; emphasized only when retrying is likely to help.
        self.retry_button.set_visible(true);
        if failure.retryable {
            self.retry_button.remove_css_class("secondary");
            self.retry_button.add_css_class("primary");
        } else {
            self.retry_button.remove_css_class("primary");
            self.retry_button.add_css_class("secondary");
        }
    }

    fn render_diagnostic(&self) {
        let text = sanitize_log(self.diagnostic_log.borrow().as_str());
        self.diagnostic_label.set_label(&text);
    }
}

fn start_connecting_timer(inner: &Rc<PlayerInner>) {
    if inner.connecting_timer.borrow().is_some() {
        return;
    }
    let weak = Rc::downgrade(inner);
    let source_id = glib::timeout_add_local(ELAPSED_TICK, move || {
        let Some(inner) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        inner.tick_connecting();
        glib::ControlFlow::Continue
    });
    *inner.connecting_timer.borrow_mut() = Some(source_id);
}

fn start_toolbar_timer(inner: &Rc<PlayerInner>) {
    if inner.toolbar_timer.borrow().is_some() {
        return;
    }
    let weak = Rc::downgrade(inner);
    let source_id = glib::timeout_add_local(Duration::from_millis(TOOLBAR_TICK_MS), move || {
        let Some(inner) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        inner.tick_toolbar();
        glib::ControlFlow::Continue
    });
    *inner.toolbar_timer.borrow_mut() = Some(source_id);
}

/// Wraps frames the decoder left on the GPU. The texture keeps the buffer until
/// the display stops reading it.
fn dmabuf_texture(frame: DmabufFrame, width: u32, height: u32) -> Result<gdk::Texture, String> {
    let display = gdk::Display::default().ok_or("no display")?;
    // Same colours as the CPU path: sRGB transfer, BT.709 unless told otherwise.
    let cicp = gdk::CicpParams::new();
    cicp.set_color_primaries(1);
    cicp.set_transfer_function(13);
    cicp.set_matrix_coefficients(if frame.bt601 { 6 } else { 1 });
    cicp.set_range(if frame.full_range {
        gdk::CicpRange::Full
    } else {
        gdk::CicpRange::Narrow
    });
    let color_state = cicp.build_color_state().map_err(|err| err.to_string())?;
    let mut builder = gdk::DmabufTextureBuilder::new()
        .set_display(&display)
        .set_width(width)
        .set_height(height)
        .set_fourcc(frame.fourcc)
        .set_modifier(frame.modifier)
        .set_n_planes(frame.planes.len() as u32)
        .set_color_state(Some(&color_state));
    for (index, plane) in (0..).zip(&frame.planes) {
        // SAFETY: `frame.owner` owns the descriptor and moves into the
        // release function, which runs once the texture no longer uses it.
        builder = unsafe { builder.set_fd(index, plane.fd) }
            .set_offset(index, plane.offset)
            .set_stride(index, plane.stride);
    }
    let owner = frame.owner;
    // SAFETY: the descriptors outlive the texture, as explained above.
    unsafe { builder.build_with_release_func(move || drop(owner)) }.map_err(|err| err.to_string())
}

fn icon_button(icon: &Icon, class: &str) -> Button {
    let button = Button::new();
    button.add_css_class(class);
    button.set_child(Some(icon));
    button
}

/// GTK4 player page combining the video surface, the connection and error
/// screens, the statistics and the auto-hiding toolbar.
pub struct PlayerView {
    inner: Rc<PlayerInner>,
}

impl Drop for PlayerView {
    fn drop(&mut self) {
        self.inner.stop_connecting_timer();
        self.inner.stop_toolbar_timer();
    }
}

impl PlayerView {
    pub fn new(on_action: Rc<dyn Fn(PlayerAction)>) -> Self {
        let root = Overlay::new();
        root.add_css_class("stream-page");
        root.set_hexpand(true);
        root.set_vexpand(true);

        let picture = Picture::new();
        picture.add_css_class("stream-video");
        picture.set_content_fit(ContentFit::Contain);
        picture.set_can_shrink(true);
        picture.set_hexpand(true);
        picture.set_vexpand(true);
        picture.set_halign(Align::Fill);
        picture.set_valign(Align::Fill);
        root.set_child(Some(&picture));

        // Same place and type as Home, so launching feels like staying there.
        let connecting = GtkBox::new(Orientation::Vertical, 0);
        connecting.add_css_class("hero");
        connecting.set_halign(Align::Start);
        connecting.set_valign(Align::End);
        let connecting_title = hero_label("hero-title", 2, 26);
        let status_detail = hero_label("hero-status", 2, 60);
        let progress_line = ProgressLine::default();
        progress_line.set_halign(Align::Start);
        progress_line.add_css_class("progress-line");
        let timer_label = Label::new(Some("0:00"));
        timer_label.add_css_class("hero-note");
        let cancel_label = Label::new(None);
        let cancel_button = Button::new();
        cancel_button.add_css_class("quiet");
        cancel_button.set_child(Some(&cancel_label));
        {
            let on_action = Rc::clone(&on_action);
            cancel_button.connect_clicked(move |_| on_action(PlayerAction::Cancel));
        }
        let connecting_foot = GtkBox::new(Orientation::Horizontal, 18);
        connecting_foot.append(&timer_label);
        connecting_foot.append(&cancel_button);
        connecting.append(&connecting_title);
        connecting.append(&status_detail);
        connecting.append(&progress_line);
        connecting.append(&connecting_foot);

        let error_box = GtkBox::new(Orientation::Vertical, 0);
        error_box.add_css_class("hero");
        error_box.set_halign(Align::Start);
        error_box.set_valign(Align::End);
        let error_title = hero_label("hero-title", 2, 26);
        let error_detail = hero_label("hero-text", 5, 68);
        let error_meta = Label::new(None);
        error_meta.add_css_class("log");
        error_meta.set_xalign(0.0);
        error_meta.set_wrap(true);
        error_meta.set_selectable(true);

        let action_button = |class: &str, action: PlayerAction| {
            let button = Button::new();
            button.add_css_class(class);
            let on_action = Rc::clone(&on_action);
            button.connect_clicked(move |_| on_action(action));
            button
        };
        let retry_button = action_button("primary", PlayerAction::Retry);
        let back_button = action_button("secondary", PlayerAction::Back);
        let open_log_button = action_button("quiet", PlayerAction::OpenLog);
        let copy_log_button = action_button("quiet", PlayerAction::CopyLog);
        let action_row = GtkBox::new(Orientation::Horizontal, 10);
        action_row.add_css_class("hero-actions");
        action_row.append(&retry_button);
        action_row.append(&back_button);

        let diagnostic_label = Label::new(Some(""));
        diagnostic_label.add_css_class("log");
        diagnostic_label.set_wrap(true);
        diagnostic_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        diagnostic_label.set_selectable(true);
        diagnostic_label.set_xalign(0.0);
        let diagnostic_scroll = ScrolledWindow::new();
        diagnostic_scroll.set_policy(PolicyType::Never, PolicyType::Automatic);
        diagnostic_scroll.set_min_content_height(130);
        diagnostic_scroll.set_child(Some(&diagnostic_label));
        let log_actions = GtkBox::new(Orientation::Horizontal, 4);
        log_actions.append(&copy_log_button);
        log_actions.append(&open_log_button);
        let diagnostic_box = GtkBox::new(Orientation::Vertical, 6);
        diagnostic_box.add_css_class("log-box");
        diagnostic_box.append(&error_meta);
        diagnostic_box.append(&diagnostic_scroll);
        diagnostic_box.append(&log_actions);
        let diagnostic_expander = Expander::new(None);
        diagnostic_expander.set_child(Some(&diagnostic_box));
        // GTK would offer focus to the contents even while they are folded away.
        diagnostic_expander
            .bind_property("expanded", &diagnostic_box, "can-focus")
            .sync_create()
            .build();

        error_box.append(&error_title);
        error_box.append(&error_detail);
        error_box.append(&action_row);
        error_box.append(&diagnostic_expander);

        let stage_stack = Stack::new();
        stage_stack.set_vhomogeneous(false);
        stage_stack.set_hhomogeneous(false);
        stage_stack.add_named(&connecting, Some("connecting"));
        stage_stack.add_named(&error_box, Some("error"));
        stage_stack.set_visible(false);

        let hud = Hud::new();
        hud.widget().set_margin_top(hud_top_margin(false));
        hud.widget().set_margin_start(20);

        let voice_badge = GtkBox::new(Orientation::Horizontal, 0);
        voice_badge.add_css_class("voice-badge");
        voice_badge.append(&Icon::new(icons::MIC, 16));
        voice_badge.set_halign(Align::End);
        voice_badge.set_valign(Align::Start);
        voice_badge.set_margin_top(hud_top_margin(false));
        voice_badge.set_margin_end(20);
        voice_badge.set_can_target(false);
        voice_badge.set_visible(false);

        let toolbar_box = GtkBox::new(Orientation::Horizontal, 2);
        toolbar_box.add_css_class("stream-bar");
        let toolbar_target = Label::new(None);
        toolbar_target.add_css_class("stream-name");
        toolbar_target.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        toolbar_target.set_hexpand(true);
        toolbar_target.set_xalign(0.0);
        toolbar_box.append(&toolbar_target);

        let toolbar_button = |icon: &Icon, action: PlayerAction| {
            let button = icon_button(icon, "icon");
            button.set_valign(Align::Center);
            // A clicked button must not keep focus, or the bar never hides.
            button.set_focus_on_click(false);
            let on_action = Rc::clone(&on_action);
            button.connect_clicked(move |_| on_action(action));
            toolbar_box.append(&button);
            button
        };
        let fullscreen_icon = Icon::new(icons::MAXIMIZE, 20);
        let hud_button = toolbar_button(&Icon::new(icons::STATS, 20), PlayerAction::ToggleHud);
        let microphone_icon = Icon::new(icons::MIC_OFF, 20);
        let microphone_button = toolbar_button(&microphone_icon, PlayerAction::ToggleMicrophone);
        let write_button = toolbar_button(
            &Icon::new(icons::KEYBOARD, 20),
            PlayerAction::WriteToConsole,
        );
        write_button.set_visible(false);
        let keyframe_button =
            toolbar_button(&Icon::new(icons::REFRESH_IMAGE, 20), PlayerAction::Keyframe);
        let settings_button =
            toolbar_button(&Icon::new(icons::SETTINGS, 20), PlayerAction::Settings);
        let fullscreen_button = toolbar_button(&fullscreen_icon, PlayerAction::ToggleFullscreen);
        let disconnect_button =
            toolbar_button(&Icon::new(icons::DISCONNECT, 20), PlayerAction::Disconnect);
        let toolbar_buttons = vec![
            hud_button.clone(),
            microphone_button.clone(),
            write_button.clone(),
            keyframe_button.clone(),
            settings_button.clone(),
            fullscreen_button.clone(),
            disconnect_button.clone(),
        ];

        let toolbar_revealer = Revealer::new();
        toolbar_revealer.set_transition_type(RevealerTransitionType::SlideDown);
        toolbar_revealer.set_transition_duration(TOOLBAR_ANIMATION_MS);
        toolbar_revealer.set_halign(Align::Fill);
        toolbar_revealer.set_valign(Align::Start);
        toolbar_revealer.set_reveal_child(false);
        toolbar_revealer.set_can_target(false);
        toolbar_revealer.set_visible(false);
        toolbar_revealer.set_child(Some(&toolbar_box));

        let reconnect_pill = Label::new(None);
        reconnect_pill.add_css_class("toast");
        reconnect_pill.set_halign(Align::Center);
        reconnect_pill.set_valign(Align::End);
        reconnect_pill.set_margin_bottom(76);
        reconnect_pill.set_can_target(false);
        reconnect_pill.set_visible(false);

        root.add_overlay(hud.widget());
        root.add_overlay(&voice_badge);
        root.add_overlay(&reconnect_pill);
        root.add_overlay(&toolbar_revealer);
        root.add_overlay(&stage_stack);

        let motion = EventControllerMotion::new();
        root.add_controller(motion.clone());
        let toolbar_motion = EventControllerMotion::new();
        toolbar_box.add_controller(toolbar_motion.clone());
        let video_click = GestureClick::new();
        video_click.set_button(0);
        picture.add_controller(video_click.clone());
        let video_keys = EventControllerKey::new();
        picture.add_controller(video_keys.clone());

        let inner = Rc::new(PlayerInner {
            root,
            picture,
            stage_stack,
            connecting_title,
            progress_line,
            status_detail,
            detail_is_default: Cell::new(true),
            timer_label,
            cancel_label,
            error_title,
            error_meta,
            error_detail,
            retry_button,
            open_log_button,
            copy_log_button,
            back_button,
            diagnostic_expander,
            diagnostic_label,
            toolbar_revealer,
            toolbar_box,
            toolbar_target,
            toolbar_buttons,
            hud_button,
            microphone_button,
            write_button,
            microphone_icon,
            voice_badge,
            voice: Cell::new(VoiceState::Off),
            microphone_shortcut: RefCell::default(),
            keyframe_button,
            settings_button,
            fullscreen_button,
            fullscreen_icon,
            disconnect_button,
            hud,
            reconnect_pill,
            had_video: Cell::new(false),
            model: RefCell::new(ConnectionStepperModel::new(StreamKind::Cloud)),
            target: RefCell::new(String::new()),
            failure: RefCell::new(None),
            diagnostic_log: RefCell::new(String::new()),
            drawing: Cell::new(-1),
            hud_visible: Cell::new(false),
            settings_open: Cell::new(false),
            elapsed_secs: Cell::new(0),
            connecting_started: RefCell::new(None),
            last_activity: Cell::new(None),
            last_pointer_move: Cell::new(None),
            cursor_hidden: Cell::new(false),
            fullscreen: Cell::new(false),
            last_pointer_pos: Cell::new(None),
            toolbar_hovered: Cell::new(false),
            connecting_timer: RefCell::new(None),
            toolbar_timer: RefCell::new(None),
        });

        {
            let weak = Rc::downgrade(&inner);
            motion.connect_motion(move |_, x, y| {
                if let Some(inner) = weak.upgrade() {
                    inner.on_motion(x, y);
                }
            });
        }
        {
            let weak = Rc::downgrade(&inner);
            motion.connect_leave(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.on_pointer_leave();
                }
            });
        }
        {
            let weak = Rc::downgrade(&inner);
            toolbar_motion.connect_enter(move |_, _, _| {
                if let Some(inner) = weak.upgrade() {
                    inner.toolbar_hovered.set(true);
                }
            });
        }
        {
            let weak = Rc::downgrade(&inner);
            toolbar_motion.connect_leave(move |_| {
                if let Some(inner) = weak.upgrade() {
                    // A full idle delay starts when the pointer moves away.
                    if inner.toolbar_hovered.replace(false) {
                        inner.last_activity.set(Some(Instant::now()));
                    }
                }
            });
        }
        {
            let weak = Rc::downgrade(&inner);
            video_click.connect_pressed(move |_, _, _, _| {
                if let Some(inner) = weak.upgrade() {
                    if inner.model.borrow().is_connected() {
                        inner.focus_video();
                    }
                }
            });
        }
        {
            // The collapsed toolbar is not focusable, so Tab has to reveal it.
            let weak = Rc::downgrade(&inner);
            video_keys.connect_key_pressed(move |_, key, _, modifiers| {
                let Some(inner) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                let button = match key {
                    gdk::Key::Tab => &inner.hud_button,
                    gdk::Key::ISO_Left_Tab => &inner.disconnect_button,
                    _ => return glib::Propagation::Proceed,
                };
                if modifiers
                    .intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK)
                    || !inner.model.borrow().is_connected()
                {
                    return glib::Propagation::Proceed;
                }
                inner.show_toolbar();
                let _ = button.grab_focus();
                glib::Propagation::Stop
            });
        }
        {
            let weak = Rc::downgrade(&inner);
            inner
                .toolbar_revealer
                .connect_child_revealed_notify(move |_| {
                    // Deferred: this fires from inside the animation tick.
                    let weak = weak.clone();
                    glib::idle_add_local_once(move || {
                        if let Some(inner) = weak.upgrade() {
                            inner.hide_collapsed_toolbar();
                        }
                    });
                });
        }

        let view = Self { inner };
        view.refresh_labels();
        view
    }

    pub fn root(&self) -> &Overlay {
        &self.inner.root
    }

    pub fn begin(&self, kind: StreamKind, target: &str) {
        let inner = &self.inner;
        inner.stop_toolbar_timer();
        inner.model.borrow_mut().begin(kind);
        inner.write_button.set_visible(kind == StreamKind::Home);
        *inner.target.borrow_mut() = target.trim().to_string();
        *inner.failure.borrow_mut() = None;
        inner.had_video.set(false);
        self.set_voice(VoiceState::Off);
        inner.reconnect_pill.set_visible(false);
        inner.elapsed_secs.set(0);
        *inner.connecting_started.borrow_mut() = Some(Instant::now());
        inner.detail_is_default.set(true);
        inner.status_detail.set_label(stage_detail(
            inner.model.borrow().stage(),
            inner.model.borrow().kind(),
        ));
        inner.timer_label.set_text(&format_elapsed(0));
        inner.stage_stack.set_visible_child_name("connecting");
        inner.stage_stack.set_visible(true);
        inner.set_live(false);
        inner.picture.set_focusable(false);
        inner.collapse_toolbar();
        inner.show_cursor();
        inner.last_activity.set(None);
        inner.picture.set_paintable(None::<&gtk4::gdk::Texture>);
        inner.update_title();
        inner.update_progress();
        inner.update_hud_visibility();
        start_connecting_timer(inner);
    }

    pub fn progress(&self, stage: ConnectStage) {
        let inner = &self.inner;
        inner.model.borrow_mut().advance(stage);
        inner.update_progress();
        if inner.detail_is_default.get() {
            let model = inner.model.borrow();
            inner
                .status_detail
                .set_label(stage_detail(model.stage(), model.kind()));
        }
    }

    /// Replaces the default sentence. This never changes the connection state.
    pub fn set_status_detail(&self, detail: &str) {
        self.inner.detail_is_default.set(false);
        self.inner.status_detail.set_label(detail);
        if self.is_streaming() && !detail.trim().is_empty() {
            self.inner.reconnect_pill.set_label(detail);
            self.inner.reconnect_pill.set_visible(true);
        }
    }

    pub fn set_connected(&self) {
        let inner = &self.inner;
        // Both the first frame and `StreamEvent::Connected` end up here.
        let newly_connected = inner.model.borrow_mut().mark_connected();
        if !newly_connected {
            return;
        }
        inner.stop_connecting_timer();
        let _ = inner.connecting_started.borrow_mut().take();
        inner.had_video.set(true);
        inner.set_live(true);
        inner.reconnect_pill.set_visible(false);
        // Before hiding the focused Cancel button. The settings overlay keeps
        // its own focus; closing it hands focus to the video.
        if !inner.settings_open.get() {
            inner.focus_video();
        }
        inner.stage_stack.set_visible(false);
        inner.update_progress();
        inner.update_title();
        inner.update_hud_visibility();
        inner.show_toolbar();
        start_toolbar_timer(inner);
    }

    pub fn show_error(&self, failure: &StreamFailure) {
        let inner = &self.inner;
        inner.stop_connecting_timer();
        inner.stop_toolbar_timer();
        let secs = inner
            .connecting_started
            .borrow()
            .map(|started| started.elapsed().as_secs())
            .unwrap_or_else(|| inner.elapsed_secs.get());
        let _ = inner.connecting_started.borrow_mut().take();
        inner.elapsed_secs.set(secs);
        inner.timer_label.set_text(&format_elapsed(secs));
        inner.reconnect_pill.set_visible(false);
        self.set_voice(VoiceState::Off);
        inner.model.borrow_mut().mark_failed(failure.stage);
        *inner.failure.borrow_mut() = Some(failure.clone());
        inner.update_progress();
        inner.apply_failure_labels();
        inner.set_live(false);
        inner.picture.set_paintable(None::<&gdk::Texture>);
        inner.diagnostic_expander.set_expanded(false);
        inner.stage_stack.set_visible_child_name("error");
        inner.stage_stack.set_visible(true);
        let stream_had_focus = inner.picture.is_focus()
            || inner.toolbar_buttons.iter().any(|button| button.is_focus());
        inner.picture.set_focusable(false);
        if stream_had_focus && !inner.settings_open.get() {
            let _ = inner.retry_button.grab_focus();
        }
        inner.collapse_toolbar();
        inner.show_cursor();
        inner.update_hud_visibility();
    }

    pub fn set_diagnostic_log(&self, text: &str) {
        *self.inner.diagnostic_log.borrow_mut() = text.to_string();
        self.inner.render_diagnostic();
    }

    /// Whether the screen has not taken the last picture yet.
    pub fn is_drawing(&self, on_turn: bool) -> bool {
        let Some(clock) = self.inner.picture.frame_clock() else {
            return false;
        };
        // On its turn, the screen has yet to draw what is there.
        clock.frame_counter() < self.inner.drawing.get() + i64::from(on_turn)
    }

    /// Shows a decoded frame. An error means the display rejected GPU memory.
    pub fn show_frame(&self, frame: VideoFrame, on_turn: bool) -> Result<(), String> {
        let (width, height) = (frame.width, frame.height);
        let (number, arrived) = (frame.number, frame.arrived);
        let texture: gdk::Texture = match frame.pixels {
            FramePixels::Bgrx { stride, bytes } => gdk::MemoryTexture::new(
                width as i32,
                height as i32,
                gdk::MemoryFormat::B8g8r8x8,
                &bytes,
                stride,
            )
            .upcast(),
            FramePixels::Dmabuf(dmabuf) => dmabuf_texture(dmabuf, width, height)?,
        };
        let clock = self.inner.picture.frame_clock();
        if let Some(clock) = clock {
            // The turn of the screen in which it will be drawn.
            let turn = clock.frame_counter() + i64::from(!on_turn);
            let previous = self.inner.drawing.replace(turn);
            crate::smooth::note_shown(u32::try_from(turn - previous).unwrap_or(0));
            self.inner.hud.picture_shown(&clock, turn, number, arrived);
        }
        self.inner.picture.set_paintable(Some(&texture));
        self.inner.reconnect_pill.set_visible(false);
        if !self.is_streaming() {
            self.set_connected();
        }
        Ok(())
    }

    pub fn set_stats(&self, stats: &StreamStats, app_rss_mb: f64) {
        self.inner.hud.update(stats, app_rss_mb);
    }

    /// The region the game runs in, for the statistics.
    pub fn set_server(&self, server: &str) {
        self.inner.hud.set_server(server);
    }

    pub fn voice(&self) -> VoiceState {
        self.inner.voice.get()
    }

    /// Shown by the button from the next [`PlayerView::refresh_labels`] on.
    pub fn set_microphone_shortcut(&self, label: String) {
        self.inner.microphone_shortcut.replace(label);
    }

    pub fn set_voice(&self, voice: VoiceState) {
        self.inner.voice.set(voice);
        self.inner.render_voice();
    }

    pub fn set_hud_visible(&self, visible: bool) {
        self.inner.hud_visible.set(visible);
        self.inner.update_hud_visibility();
    }

    pub fn set_settings_open(&self, open: bool) {
        self.inner.settings_open.set(open);
        if open {
            self.reveal_toolbar();
        } else {
            self.inner.last_activity.set(Some(Instant::now()));
        }
    }

    pub fn reveal_toolbar(&self) {
        self.inner.show_toolbar();
    }

    /// Gives keyboard focus to the video while streaming. Returns `false` when
    /// there is no active stream.
    pub fn focus_video(&self) -> bool {
        let streaming = self.is_streaming();
        if streaming {
            self.inner.focus_video();
        }
        streaming
    }

    /// Opens the bar and moves the keyboard focus to it.
    pub fn focus_toolbar(&self) {
        self.reveal_toolbar();
        // The buttons take focus once the bar has started to slide in.
        let weak = Rc::downgrade(&self.inner);
        let frames = Cell::new(0);
        self.inner.root.add_tick_callback(move |_, _| {
            let Some(inner) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            frames.set(frames.get() + 1);
            let streaming = inner.model.borrow().is_connected();
            if !streaming || frames.get() > 30 || inner.toolbar_buttons[0].grab_focus() {
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    pub fn toolbar_is_focused(&self) -> bool {
        self.inner
            .toolbar_buttons
            .iter()
            .any(|button| button.is_focus())
    }

    pub fn is_streaming(&self) -> bool {
        self.inner.model.borrow().is_connected()
    }

    pub fn reset(&self) {
        let inner = &self.inner;
        inner.stop_connecting_timer();
        inner.stop_toolbar_timer();
        let kind = inner.model.borrow().kind();
        inner.model.borrow_mut().begin(kind);
        inner.target.borrow_mut().clear();
        *inner.failure.borrow_mut() = None;
        inner.had_video.set(false);
        self.set_voice(VoiceState::Off);
        inner.reconnect_pill.set_visible(false);
        inner.diagnostic_log.borrow_mut().clear();
        inner.hud.clear();
        inner.hud_visible.set(false);
        inner.settings_open.set(false);
        inner.elapsed_secs.set(0);
        let _ = inner.connecting_started.borrow_mut().take();
        inner.last_activity.set(None);
        inner.timer_label.set_text(&format_elapsed(0));
        inner.error_title.set_label("");
        inner.error_meta.set_label("");
        inner.error_detail.set_label("");
        inner.status_detail.set_label("");
        inner.detail_is_default.set(true);
        inner.stage_stack.set_visible(false);
        inner.set_live(false);
        inner.picture.set_focusable(false);
        inner.collapse_toolbar();
        inner.show_cursor();
        inner.picture.set_paintable(None::<&gtk4::gdk::Texture>);
        inner.update_title();
        inner.update_progress();
        inner.render_diagnostic();
        inner.update_hud_visibility();
    }

    /// Mirrors the window state, including changes made by the compositor.
    pub fn set_fullscreen(&self, fullscreen: bool) {
        let inner = &self.inner;
        inner.fullscreen.set(fullscreen);
        inner.fullscreen_icon.set_path(if fullscreen {
            icons::MINIMIZE
        } else {
            icons::MAXIMIZE
        });
        inner
            .fullscreen_button
            .set_tooltip_text(Some(fullscreen_tooltip(fullscreen)));
    }

    pub fn refresh_labels(&self) {
        let inner = &self.inner;
        inner
            .cancel_label
            .set_text(tr("Cancelar  (Esc)", "Cancel  (Esc)", "Cancelar  (Esc)"));
        inner
            .retry_button
            .set_label(tr("Reintentar", "Try again", "Tentar novamente"));
        inner.back_button.set_label(tr("Volver", "Back", "Voltar"));
        inner
            .open_log_button
            .set_label(tr("Abrir archivo", "Open file", "Abrir arquivo"));
        inner
            .copy_log_button
            .set_label(tr("Copiar", "Copy", "Copiar"));
        inner.diagnostic_expander.set_label(Some(tr(
            "Detalles técnicos",
            "Technical details",
            "Detalhes técnicos",
        )));
        for (button, text) in [
            (
                &inner.hud_button,
                tr(
                    "Estadísticas (Ctrl+Shift+S)",
                    "Statistics (Ctrl+Shift+S)",
                    "Estatísticas (Ctrl+Shift+S)",
                ),
            ),
            (
                &inner.keyframe_button,
                tr(
                    "Refrescar la imagen si se ve mal",
                    "Refresh the picture if it looks broken",
                    "Atualizar a imagem se estiver ruim",
                ),
            ),
            (
                &inner.write_button,
                tr(
                    "Escribir en la consola (Ctrl+Shift+T)",
                    "Type on the console (Ctrl+Shift+T)",
                    "Escrever no console (Ctrl+Shift+T)",
                ),
            ),
            (
                &inner.settings_button,
                tr("Ajustes (F9)", "Settings (F9)", "Ajustes (F9)"),
            ),
            (
                &inner.fullscreen_button,
                fullscreen_tooltip(inner.fullscreen.get()),
            ),
            (
                &inner.disconnect_button,
                tr("Desconectar", "Disconnect", "Desconectar"),
            ),
        ] {
            button.set_tooltip_text(Some(text));
            button.update_property(&[gtk4::accessible::Property::Label(text)]);
        }
        inner.render_voice();
        inner.update_title();
        inner.update_progress();
        if inner.detail_is_default.get() {
            let model = inner.model.borrow();
            inner
                .status_detail
                .set_label(stage_detail(model.stage(), model.kind()));
        }
        inner
            .timer_label
            .set_text(&format_elapsed(inner.elapsed_secs.get()));
        inner.apply_failure_labels();
        inner.render_diagnostic();
        inner.hud.render();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_elapsed_as_minutes_and_seconds() {
        assert_eq!(format_elapsed(0), "0:00");
        assert_eq!(format_elapsed(5), "0:05");
        assert_eq!(format_elapsed(65), "1:05");
        assert_eq!(format_elapsed(3599), "59:59");
        assert_eq!(format_elapsed(3600), "60:00");
    }

    #[test]
    fn progress_is_monotonic_and_survives_late_events() {
        let mut model = ConnectionStepperModel::new(StreamKind::Cloud);
        let start = model.fraction();
        assert!(start > 0.0);

        model.advance(ConnectStage::Ice);
        let ice = model.fraction();
        assert!(ice > start && ice < 1.0);
        // Stale lower stages are ignored while connecting.
        model.advance(ConnectStage::Sdp);
        assert_eq!(model.stage(), ConnectStage::Ice);
        model.advance(ConnectStage::Video);
        assert!(model.fraction() < 1.0);

        model.mark_connected();
        assert_eq!(model.fraction(), 1.0);
        model.advance(ConnectStage::Session);
        assert!(model.is_connected());
        assert_eq!(model.fraction(), 1.0);
    }

    #[test]
    fn a_failure_stops_progress_until_the_next_attempt() {
        let mut model = ConnectionStepperModel::new(StreamKind::Home);
        model.mark_failed(ConnectStage::Channels);
        assert!(!model.is_connected());
        model.advance(ConnectStage::Video);
        assert_eq!(model.stage(), ConnectStage::Channels);

        model.begin(StreamKind::Cloud);
        assert_eq!(model.kind(), StreamKind::Cloud);
        assert_eq!(model.stage(), ConnectStage::Session);
        model.advance(ConnectStage::Console);
        assert_eq!(model.stage(), ConnectStage::Console);
    }

    #[test]
    fn stages_are_explained_without_jargon() {
        for kind in [StreamKind::Cloud, StreamKind::Home] {
            for stage in [
                ConnectStage::Session,
                ConnectStage::Console,
                ConnectStage::Sdp,
                ConnectStage::Ice,
                ConnectStage::Channels,
                ConnectStage::Video,
            ] {
                let text = stage_detail(stage, kind);
                assert!(!["SDP", "ICE", "WebRTC"]
                    .iter()
                    .any(|word| text.contains(word)));
            }
        }
    }

    #[test]
    fn failure_text_covers_known_codes() {
        let fallback = failure_text("something_unknown");
        for code in [
            "sdp_timeout",
            "sdp_server_error",
            "ice_failed",
            "ice_timeout",
            "video_stalled",
            "host_disconnected",
            "decoder_failed",
            "keepalive_failed",
            "keepalive_rejected",
            "auth_refresh_failed",
            "missing_msal_lpt",
            "channels_timeout",
            "channels_closed",
            "no_video_pad",
            "no_video_frame",
            "console_timeout",
            "connection_closed",
            "queue_timeout",
            "start_session_failed",
            "session_failed",
            "session_disconnected",
            "session_closed",
            "session_cancelled",
            "session_timed_out",
            "session_state_failed",
            "msal_connect_failed",
            "control_auth_failed",
            "peer_connection_failed",
            "pipeline_error",
            "pipeline_missing",
            "pipeline_failed",
            "pipeline_ready_failed",
            "pipeline_playing_failed",
        ] {
            assert_ne!(failure_text(code), fallback, "missing text for {code}");
        }
    }

    #[test]
    fn hud_moves_below_the_open_toolbar() {
        assert!(hud_top_margin(true) > hud_top_margin(false) + 44);
    }

    #[test]
    fn fullscreen_tooltip_reflects_state() {
        assert_ne!(fullscreen_tooltip(true), fullscreen_tooltip(false));
    }

    #[test]
    fn toolbar_collapses_only_when_streaming_idle_and_unfocused() {
        assert!(should_collapse_toolbar(2500, false, false, false, true));
        assert!(should_collapse_toolbar(5000, false, false, false, true));
        assert!(!should_collapse_toolbar(2499, false, false, false, true));
        assert!(!should_collapse_toolbar(60_000, true, false, false, true));
        assert!(!should_collapse_toolbar(60_000, false, false, true, true));
        assert!(!should_collapse_toolbar(60_000, false, false, false, false));
    }

    #[test]
    fn hovering_delays_toolbar_collapse_without_pinning_it() {
        assert!(!should_collapse_toolbar(2500, false, true, false, true));
        assert!(!should_collapse_toolbar(5999, false, true, false, true));
        assert!(should_collapse_toolbar(6000, false, true, false, true));
        assert!(!should_collapse_toolbar(60_000, true, true, false, true));
        assert!(!should_collapse_toolbar(60_000, false, true, true, true));
    }

    #[test]
    fn mid_screen_motion_never_reveals_the_toolbar() {
        let last = Some((640.0, 360.0));
        for y in [400.0, 100.0, 30.0, TOP_EDGE_REVEAL_PX + 0.1] {
            assert_eq!(
                classify_pointer_motion(last, (640.0, y), false),
                PointerMotion::Cursor
            );
        }
        // Also the first event after entering the window.
        assert_eq!(
            classify_pointer_motion(None, (640.0, 360.0), false),
            PointerMotion::Cursor
        );
    }

    #[test]
    fn touching_the_top_edge_reveals_the_toolbar() {
        let last = Some((640.0, 360.0));
        for y in [0.0, 1.0, TOP_EDGE_REVEAL_PX] {
            assert_eq!(
                classify_pointer_motion(last, (640.0, y), false),
                PointerMotion::Toolbar
            );
        }
        // Entering the window through the top edge.
        assert_eq!(
            classify_pointer_motion(None, (640.0, 0.0), false),
            PointerMotion::Toolbar
        );
        // Crossing the threshold counts even below the deadband.
        assert_eq!(
            classify_pointer_motion(Some((640.0, 9.0)), (640.0, 7.0), false),
            PointerMotion::Toolbar
        );
        // Real movement along the edge.
        assert_eq!(
            classify_pointer_motion(Some((640.0, 0.0)), (650.0, 0.0), false),
            PointerMotion::Toolbar
        );
    }

    #[test]
    fn synthetic_motion_is_ignored_everywhere() {
        for position in [(640.0, 0.0), (640.0, 30.0), (640.0, 360.0)] {
            for hovered in [false, true] {
                assert_eq!(
                    classify_pointer_motion(Some(position), position, hovered),
                    PointerMotion::Synthetic
                );
            }
        }
        // Sub-deadband jitter, including around the edge threshold.
        for (last, current) in [
            ((640.0, 0.0), (640.4, 0.3)),
            ((640.0, 7.9), (640.0, 8.1)),
            ((640.0, 360.0), (643.9, 360.0)),
        ] {
            assert_eq!(
                classify_pointer_motion(Some(last), current, false),
                PointerMotion::Synthetic
            );
        }
    }

    #[test]
    fn moving_over_the_open_toolbar_keeps_it_active() {
        assert_eq!(
            classify_pointer_motion(Some((640.0, 30.0)), (650.0, 30.0), true),
            PointerMotion::Toolbar
        );
        // Away from the toolbar the same movement lets it time out.
        assert_eq!(
            classify_pointer_motion(Some((640.0, 30.0)), (650.0, 30.0), false),
            PointerMotion::Cursor
        );
    }

    #[test]
    fn slow_pointer_movement_accumulates() {
        let mut last = Some((100.0, 100.0));
        let mut accepted = 0;
        for step in 1..=8 {
            let current = (100.0 + f64::from(step), 100.0);
            if classify_pointer_motion(last, current, false) == PointerMotion::Cursor {
                last = Some(current);
                accepted += 1;
            }
        }
        assert_eq!(accepted, 2);
    }

    #[test]
    fn mark_connected_reports_only_the_first_transition() {
        let mut model = ConnectionStepperModel::new(StreamKind::Home);
        assert!(model.mark_connected());
        assert!(!model.mark_connected());
        assert!(model.is_connected());

        model.mark_failed(ConnectStage::Video);
        assert!(model.mark_connected());

        model.begin(StreamKind::Cloud);
        assert!(model.mark_connected());
        assert!(!model.mark_connected());
    }
}
