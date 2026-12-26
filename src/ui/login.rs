//! Sign-in: one sentence, one button, and the Microsoft code when it is needed.
//!
//! A one-second weak-referenced timer drives the countdown and clears the code
//! when it expires.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{glib, Align, Box as GtkBox, Button, Label, Orientation, PolicyType, ScrolledWindow};

use super::art::{Icon, Mark};
use super::home::hero_label;
use super::icons;
use crate::i18n::tr;
use crate::types::DeviceCodePrompt;

/// User actions emitted by the login view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginAction {
    Start,
    Cancel,
    OpenBrowser,
    CopyCode,
    Restore,
}

/// Formats a remaining duration as `M:SS`.
pub fn format_countdown(remaining_secs: u64) -> String {
    let minutes = remaining_secs / 60;
    let seconds = remaining_secs % 60;
    format!("{minutes}:{seconds:02}")
}

/// The page shows its own progress only while no device-code panel is up.
fn busy_row_visible(busy: bool, panel_visible: bool) -> bool {
    busy && !panel_visible
}

/// Pure countdown state with explicit start, tick, expiry and reset
/// semantics so it can be unit-tested without initializing GTK.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LoginCountdownState {
    pub remaining_secs: u64,
    pub active: bool,
    pub expired: bool,
}

impl LoginCountdownState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a fresh countdown. Zero seconds is immediately expired.
    pub fn start(&mut self, seconds: u64) {
        self.reset();
        self.remaining_secs = seconds;
        if seconds == 0 {
            self.expired = true;
        } else {
            self.active = true;
        }
    }

    /// Advances the countdown by one second. Returns `true` while still active.
    pub fn tick(&mut self) -> bool {
        if !self.active {
            return false;
        }
        if self.remaining_secs > 0 {
            self.remaining_secs -= 1;
        }
        if self.remaining_secs == 0 {
            self.active = false;
            self.expired = true;
        }
        self.active
    }

    /// Clears every countdown field, including active/expired flags.
    pub fn reset(&mut self) {
        self.remaining_secs = 0;
        self.active = false;
        self.expired = false;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusMode {
    Waiting,
    Expired,
    Custom,
}

struct LoginInner {
    root: GtkBox,
    headline: Label,
    subtitle_label: Label,
    start_button: Button,
    busy_label: Label,
    restore_button: Button,
    device_panel: GtkBox,
    step_label: Label,
    open_browser_button: Button,
    uri_label: Label,
    code_row: GtkBox,
    device_code_label: Label,
    copy_button: Button,
    countdown_label: Label,
    cancel_button: Button,
    status_label: Label,
    error_label: Label,
    busy: Cell<bool>,
    countdown: RefCell<LoginCountdownState>,
    countdown_timer: RefCell<Option<glib::SourceId>>,
    status_mode: Cell<StatusMode>,
    on_action: Rc<dyn Fn(LoginAction)>,
}

impl LoginInner {
    fn cancel_timer(&self) {
        if let Some(id) = self.countdown_timer.borrow_mut().take() {
            id.remove();
        }
    }

    fn update_countdown_label(&self) {
        let remaining = self.countdown.borrow().remaining_secs;
        self.countdown_label.set_text(&format_countdown(remaining));
    }

    fn apply_status_mode(&self) {
        let text = match self.status_mode.get() {
            StatusMode::Waiting => waiting_status_text(),
            StatusMode::Expired => expired_status_text(),
            StatusMode::Custom => return,
        };
        self.status_label.set_text(text);
        self.status_label.set_visible(true);
    }

    fn refresh_busy_row(&self) {
        let panel_visible = self.device_panel.get_visible();
        let visible = busy_row_visible(self.busy.get(), panel_visible);
        self.busy_label.set_visible(visible);
        if visible {
            self.start_button.set_visible(false);
        } else if !panel_visible {
            self.start_button.set_visible(true);
        }
    }

    fn refresh_sensitivity(&self) {
        let enabled = !self.busy.get();
        self.start_button.set_sensitive(enabled);
        // An expired prompt has no page worth opening.
        let expired = self.countdown.borrow().expired;
        self.open_browser_button.set_sensitive(enabled && !expired);
        self.copy_button.set_sensitive(enabled);
        // Cancellation must remain reachable even while the prompt is busy.
        self.cancel_button.set_sensitive(true);
    }

    fn on_countdown_expired(&self) {
        self.device_code_label.set_text("");
        self.code_row.set_visible(false);
        self.open_browser_button.set_sensitive(false);
        self.countdown_label.set_text(&format_countdown(0));
        self.status_mode.set(StatusMode::Expired);
        self.apply_status_mode();
        self.start_button.set_visible(true);
    }

    fn start_timer(&self, weak: Weak<LoginInner>) {
        self.cancel_timer();
        let id = glib::timeout_add_local(Duration::from_secs(1), move || {
            let Some(inner) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let still_active = inner.countdown.borrow_mut().tick();
            inner.update_countdown_label();
            if still_active {
                return glib::ControlFlow::Continue;
            }
            let expired = inner.countdown.borrow().expired;
            let _ = inner.countdown_timer.borrow_mut().take();
            if expired {
                inner.on_countdown_expired();
            }
            glib::ControlFlow::Break
        });
        *self.countdown_timer.borrow_mut() = Some(id);
    }

    fn show_prompt(&self, prompt: &DeviceCodePrompt, weak: Weak<LoginInner>) {
        self.cancel_timer();
        self.error_label.set_text("");
        self.error_label.set_visible(false);
        self.device_panel.set_visible(true);
        let _ = self.open_browser_button.grab_focus();
        self.subtitle_label.set_visible(false);
        self.start_button.set_visible(false);
        self.uri_label
            .set_text(&readable_uri(&prompt.verification_uri));
        self.device_code_label.set_text(prompt.user_code.trim());
        self.code_row.set_visible(true);
        self.status_mode.set(StatusMode::Waiting);
        self.apply_status_mode();
        self.countdown.borrow_mut().start(prompt.expires_in);
        self.update_countdown_label();

        let (active, expired) = {
            let countdown = self.countdown.borrow();
            (countdown.active, countdown.expired)
        };
        if expired || !active {
            self.on_countdown_expired();
        } else {
            self.start_timer(weak);
        }
        self.refresh_sensitivity();
        self.busy_label.set_visible(false);
        if self.code_row.is_visible() {
            self.copy_button.grab_focus();
        }
    }

    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.refresh_busy_row();
        self.refresh_sensitivity();
    }

    fn set_status(&self, status: &str) {
        if busy_row_visible(self.busy.get(), self.device_panel.get_visible()) {
            self.busy_label.set_text(status.trim());
            return;
        }
        if status.trim().is_empty() {
            self.status_mode.set(StatusMode::Waiting);
            self.apply_status_mode();
        } else {
            self.status_mode.set(StatusMode::Custom);
            self.status_label.set_text(status);
            self.status_label.set_visible(true);
        }
    }

    fn show_error(&self, message: &str) {
        let trimmed = message.trim();
        if trimmed.is_empty() {
            self.error_label.set_text("");
            self.error_label.set_visible(false);
        } else {
            self.error_label.set_text(trimmed);
            self.error_label.set_visible(true);
        }
    }

    fn reset(&self) {
        self.cancel_timer();
        self.countdown.borrow_mut().reset();
        self.device_code_label.set_text("");
        self.uri_label.set_text("");
        self.device_panel.set_visible(false);
        self.subtitle_label.set_visible(true);
        self.busy_label.set_text("");
        self.restore_button.set_visible(false);
        self.error_label.set_text("");
        self.error_label.set_visible(false);
        self.countdown_label.set_text(&format_countdown(0));
        self.status_mode.set(StatusMode::Waiting);
        self.apply_status_mode();
        self.busy.set(false);
        self.refresh_busy_row();
        self.refresh_sensitivity();
    }

    fn apply_static_labels(&self) {
        self.headline.set_text(headline_text());
        self.subtitle_label.set_text(subtitle_text());
        self.start_button.set_label(start_label());
        self.restore_button.set_label(retry_label());
        self.step_label.set_text(step_text());
        self.open_browser_button.set_label(open_browser_label());
        self.copy_button.set_tooltip_text(Some(copy_label()));
        self.copy_button
            .update_property(&[gtk4::accessible::Property::Label(copy_label())]);
        self.cancel_button.set_label(cancel_label());
        let mode = self.status_mode.get();
        if mode != StatusMode::Custom {
            self.apply_status_mode();
        }
        self.update_countdown_label();
    }
}

/// `https://www.microsoft.com/link` is easier to type without its prefix.
fn readable_uri(uri: &str) -> String {
    let uri = uri.trim();
    uri.trim_start_matches("https://")
        .trim_start_matches("www.")
        .trim_end_matches('/')
        .to_string()
}

fn headline_text() -> &'static str {
    tr(
        "Tus juegos de Xbox, en tu escritorio.",
        "Your Xbox games, on your desktop.",
        "Seus jogos do Xbox, no seu computador.",
    )
}

fn subtitle_text() -> &'static str {
    tr(
        "Juega en la nube o desde tu propia consola.",
        "Play from the cloud or from your own console.",
        "Jogue na nuvem ou do seu próprio console.",
    )
}

fn start_label() -> &'static str {
    tr("Iniciar sesión", "Sign in", "Entrar")
}

fn retry_label() -> &'static str {
    tr("Reintentar", "Try again", "Tentar novamente")
}

fn step_text() -> &'static str {
    tr(
        "Entra en esta página y escribe el código:",
        "Go to this page and type the code:",
        "Acesse esta página e digite o código:",
    )
}

fn open_browser_label() -> &'static str {
    tr("Abrir la página", "Open the page", "Abrir a página")
}

fn copy_label() -> &'static str {
    tr("Copiar el código", "Copy the code", "Copiar o código")
}

fn waiting_status_text() -> &'static str {
    tr(
        "Esperando a que lo confirmes…",
        "Waiting for you to confirm…",
        "Esperando sua confirmação…",
    )
}

fn expired_status_text() -> &'static str {
    tr(
        "Ese código ya caducó. Pide otro.",
        "That code has expired. Get a new one.",
        "Esse código já expirou. Peça outro.",
    )
}

fn cancel_label() -> &'static str {
    tr("Cancelar", "Cancel", "Cancelar")
}

/// Sign-in page with the start button and the device-code panel.
pub struct LoginView {
    inner: Rc<LoginInner>,
}

impl LoginView {
    pub fn new(on_action: Rc<dyn Fn(LoginAction)>) -> Self {
        let inner = Rc::new_cyclic(|weak: &Weak<LoginInner>| {
            let root = GtkBox::new(Orientation::Vertical, 0);
            root.set_hexpand(true);
            root.set_vexpand(true);

            let content = GtkBox::new(Orientation::Vertical, 0);
            content.add_css_class("login");
            content.set_halign(Align::Start);
            content.set_valign(Align::Center);
            content.append(&Mark::new(44));
            let headline = hero_label("login-title", 3, 20);
            content.append(&headline);
            let subtitle_label = hero_label("login-text", 2, 46);
            content.append(&subtitle_label);

            let action_button = |class: &str, action: LoginAction| {
                let button = Button::new();
                button.add_css_class(class);
                button.set_halign(Align::Start);
                let weak = weak.clone();
                button.connect_clicked(move |_| {
                    if let Some(inner) = weak.upgrade() {
                        if action == LoginAction::Cancel {
                            inner.reset();
                        }
                        (inner.on_action)(action);
                    }
                });
                button
            };

            let device_panel = GtkBox::new(Orientation::Vertical, 0);
            device_panel.add_css_class("device");
            device_panel.set_visible(false);
            let step_label = hero_label("login-text", 2, 46);
            let uri_label = Label::new(None);
            uri_label.add_css_class("device-uri");
            uri_label.set_halign(Align::Start);
            let device_code_label = Label::new(None);
            device_code_label.add_css_class("device-code");
            let copy_button = action_button("icon", LoginAction::CopyCode);
            copy_button.set_child(Some(&Icon::new(icons::COPY, 20)));
            copy_button.set_valign(Align::Center);
            let code_row = GtkBox::new(Orientation::Horizontal, 14);
            code_row.add_css_class("device-row");
            code_row.append(&device_code_label);
            code_row.append(&copy_button);
            let open_browser_button = action_button("primary", LoginAction::OpenBrowser);
            let cancel_button = action_button("quiet", LoginAction::Cancel);
            let device_actions = GtkBox::new(Orientation::Horizontal, 10);
            device_actions.append(&open_browser_button);
            device_actions.append(&cancel_button);
            let status_label = Label::new(None);
            status_label.add_css_class("hero-note");
            status_label.set_wrap(true);
            let countdown_label = Label::new(None);
            countdown_label.add_css_class("hero-note");
            let status_row = GtkBox::new(Orientation::Horizontal, 12);
            status_row.add_css_class("device-status");
            status_row.append(&status_label);
            status_row.append(&countdown_label);
            device_panel.append(&step_label);
            device_panel.append(&uri_label);
            device_panel.append(&code_row);
            device_panel.append(&device_actions);
            device_panel.append(&status_row);
            content.append(&device_panel);

            let busy_label = Label::new(None);
            busy_label.add_css_class("hero-note");
            busy_label.set_halign(Align::Start);
            busy_label.set_visible(false);
            content.append(&busy_label);
            let start_button = action_button("primary", LoginAction::Start);
            content.append(&start_button);
            let restore_button = action_button("secondary", LoginAction::Restore);
            restore_button.set_visible(false);
            content.append(&restore_button);
            let error_label = hero_label("problem", 5, 52);
            error_label.set_visible(false);
            content.append(&error_label);

            let scroll = ScrolledWindow::new();
            scroll.set_policy(PolicyType::Never, PolicyType::Automatic);
            scroll.set_hexpand(true);
            scroll.set_vexpand(true);
            scroll.set_child(Some(&content));
            root.append(&scroll);

            LoginInner {
                root,
                headline,
                subtitle_label,
                start_button,
                busy_label,
                restore_button,
                device_panel,
                step_label,
                open_browser_button,
                uri_label,
                code_row,
                device_code_label,
                copy_button,
                countdown_label,
                cancel_button,
                status_label,
                error_label,
                busy: Cell::new(false),
                countdown: RefCell::new(LoginCountdownState::new()),
                countdown_timer: RefCell::new(None),
                status_mode: Cell::new(StatusMode::Waiting),
                on_action,
            }
        });

        let view = Self { inner };
        view.inner.apply_static_labels();
        view.inner.refresh_sensitivity();
        view
    }

    pub fn root(&self) -> &GtkBox {
        &self.inner.root
    }

    pub fn show_prompt(&self, prompt: &DeviceCodePrompt) {
        self.inner.show_prompt(prompt, Rc::downgrade(&self.inner));
    }

    pub fn set_busy(&self, busy: bool) {
        self.inner.set_busy(busy);
    }

    pub fn set_status(&self, status: &str) {
        self.inner.set_status(status);
    }

    pub fn show_error(&self, message: &str) {
        self.inner.show_error(message);
    }

    /// Offers another restore attempt with the tokens still on disk.
    pub fn set_restore_available(&self, available: bool) {
        self.inner.restore_button.set_visible(available);
    }

    pub fn reset(&self) {
        self.inner.reset();
    }

    pub fn refresh_labels(&self) {
        self.inner.apply_static_labels();
    }
}

impl Drop for LoginView {
    fn drop(&mut self) {
        self.inner.cancel_timer();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_row_hides_behind_the_device_panel() {
        assert!(busy_row_visible(true, false));
        assert!(!busy_row_visible(true, true));
        assert!(!busy_row_visible(false, false));
        assert!(!busy_row_visible(false, true));
    }

    #[test]
    fn the_address_is_easy_to_type() {
        assert_eq!(
            readable_uri(" https://www.microsoft.com/link "),
            "microsoft.com/link"
        );
    }

    #[test]
    fn countdown_formatting_is_m_ss() {
        assert_eq!(format_countdown(0), "0:00");
        assert_eq!(format_countdown(5), "0:05");
        assert_eq!(format_countdown(59), "0:59");
        assert_eq!(format_countdown(60), "1:00");
        assert_eq!(format_countdown(61), "1:01");
        assert_eq!(format_countdown(900), "15:00");
    }

    #[test]
    fn countdown_expires_once_and_reaches_zero() {
        let mut state = LoginCountdownState::new();
        state.start(2);
        assert!(state.active);
        assert!(!state.expired);
        assert_eq!(state.remaining_secs, 2);

        assert!(state.tick());
        assert_eq!(state.remaining_secs, 1);
        assert!(state.active);
        assert!(!state.expired);

        assert!(!state.tick());
        assert_eq!(state.remaining_secs, 0);
        assert!(!state.active);
        assert!(state.expired);

        assert!(!state.tick());
        assert_eq!(state.remaining_secs, 0);
        assert!(state.expired);
    }

    #[test]
    fn zero_duration_starts_expired() {
        let mut state = LoginCountdownState::new();
        state.start(0);
        assert_eq!(state.remaining_secs, 0);
        assert!(!state.active);
        assert!(state.expired);
        assert!(!state.tick());
    }

    #[test]
    fn reset_and_retry_clear_stale_expiry_state() {
        let mut state = LoginCountdownState::new();
        state.start(3);
        state.tick();
        state.tick();
        state.tick();
        assert!(state.expired);

        state.reset();
        assert_eq!(
            state,
            LoginCountdownState {
                remaining_secs: 0,
                active: false,
                expired: false,
            }
        );

        state.start(5);
        assert_eq!(state.remaining_secs, 5);
        assert!(state.active);
        assert!(!state.expired);
    }

    #[test]
    fn cancellation_stops_countdown_cleanly() {
        let mut state = LoginCountdownState::new();
        state.start(10);
        state.tick();
        assert_eq!(state.remaining_secs, 9);

        state.reset();
        assert_eq!(state.remaining_secs, 0);
        assert!(!state.active);
        assert!(!state.expired);
        assert!(!state.tick());
        assert!(!state.expired);

        state.start(4);
        assert_eq!(state.remaining_secs, 4);
        assert!(state.active);
    }
}
