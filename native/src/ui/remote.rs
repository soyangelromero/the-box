//! Consoles: each linked Xbox drawn as it is, with its state and one action.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{
    pango, Align, Box as GtkBox, Button, Label, Orientation, PolicyType, ScrolledWindow, Stack,
};

use super::art::{ConsoleArt, ConsoleModel, Icon};
use super::icons;
use super::layout::Message;
use crate::i18n::tr;
use crate::types::ConsoleInfo;

/// Normalized console power state derived from the xHome payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsolePowerKind {
    On,
    Standby,
    Off,
    Unknown,
}

/// Classifies a raw xHome `powerState` string.
pub fn classify_power_state(raw: &str) -> ConsolePowerKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" => ConsolePowerKind::On,
        "connectedstandby" | "standby" => ConsolePowerKind::Standby,
        "off" => ConsolePowerKind::Off,
        _ => ConsolePowerKind::Unknown,
    }
}

/// Returns the display name for a console, falling back to its server id or a
/// localized generic Xbox console label.
pub fn display_console_name(console: &ConsoleInfo) -> String {
    let name = console.device_name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    let server_id = console.server_id.trim();
    if !server_id.is_empty() {
        return server_id.to_string();
    }
    tr("Consola Xbox", "Xbox Console", "Console Xbox").to_string()
}

/// Turns a raw xHome console type into its product name.
pub fn prettify_console_type(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed {
        "XboxSeriesS" => "Xbox Series S",
        "XboxSeriesX" => "Xbox Series X",
        "XboxOne" => "Xbox One",
        "XboxOneS" => "Xbox One S",
        "XboxOneX" => "Xbox One X",
        other => other,
    }
    .to_string()
}

/// Which page of the console stack applies.
fn content_state(loading: bool, has_error: bool, total: usize) -> &'static str {
    // Consoles already on screen stay there while they reload.
    if loading && total == 0 {
        "loading"
    } else if has_error {
        "error"
    } else if total > 0 {
        "list"
    } else {
        "empty"
    }
}

pub fn power_state_label(kind: ConsolePowerKind) -> &'static str {
    match kind {
        ConsolePowerKind::On => tr("Encendida", "On", "Ligado"),
        ConsolePowerKind::Standby => tr("En reposo", "Asleep", "Em repouso"),
        ConsolePowerKind::Off => tr("Apagada", "Off", "Desligado"),
        ConsolePowerKind::Unknown => {
            tr("Estado desconocido", "Unknown state", "Estado desconhecido")
        }
    }
}

/// What the main button does for a console in this state.
pub fn console_action_label(kind: ConsolePowerKind) -> &'static str {
    match kind {
        ConsolePowerKind::On | ConsolePowerKind::Unknown => tr("Conectar", "Connect", "Conectar"),
        ConsolePowerKind::Standby => tr(
            "Encender y conectar",
            "Wake and connect",
            "Ligar e conectar",
        ),
        ConsolePowerKind::Off => tr("Volver a mirar", "Check again", "Verificar de novo"),
    }
}

/// The one thing worth knowing before connecting; empty when all is well.
pub fn console_sentence(console: &ConsoleInfo) -> &'static str {
    if classify_power_state(&console.power_state) == ConsolePowerKind::Off {
        tr(
            "Está apagada del todo. Enciéndela, o déjala en modo Reposo para poder despertarla desde aquí.",
            "It is fully off. Turn it on, or use Sleep mode so it can be woken from here.",
            "Está totalmente desligado. Ligue-o ou use o modo Repouso para poder ativá-lo daqui.",
        )
    } else if console.out_of_home_warning {
        tr(
            "Estás fuera de casa: la imagen dependerá de las dos conexiones.",
            "You are away from home: quality depends on both connections.",
            "Você está fora de casa: a imagem depende das duas conexões.",
        )
    } else if console.wireless_warning {
        tr(
            "La consola usa Wi-Fi. Con cable irá más fina.",
            "The console is on Wi-Fi. A cable makes it smoother.",
            "O console usa Wi-Fi. Com cabo fica mais fluido.",
        )
    } else {
        ""
    }
}

fn refresh_label() -> &'static str {
    tr("Actualizar", "Refresh", "Atualizar")
}

fn retry_label() -> &'static str {
    tr("Reintentar", "Try again", "Tentar novamente")
}

struct RemoteInner {
    root: GtkBox,
    refresh_button: Button,
    refresh_text: Label,
    retry_buttons: [Button; 2],
    content_stack: Stack,
    loading: Label,
    error_message: Message,
    empty_message: Message,
    row: GtkBox,
    consoles: RefCell<Vec<ConsoleInfo>>,
    is_loading: Cell<bool>,
    error: RefCell<Option<String>>,
    offering_unavailable: Cell<bool>,
    offering_guidance: RefCell<Option<String>>,
    on_connect: Rc<dyn Fn(ConsoleInfo)>,
    on_refresh: Rc<dyn Fn()>,
}

impl RemoteInner {
    fn build_console(&self, console: &ConsoleInfo) -> GtkBox {
        let kind = classify_power_state(&console.power_state);
        let column = GtkBox::new(Orientation::Vertical, 0);
        column.add_css_class("console");
        column.set_width_request(270);

        let art = ConsoleArt::new(
            ConsoleModel::from_type(&console.console_type),
            kind == ConsolePowerKind::On,
        );
        art.set_size_request(230, 250);
        art.set_halign(Align::Center);
        if kind == ConsolePowerKind::Off {
            art.set_opacity(0.45);
        }
        column.append(&art);

        let centered = |class: &str, text: &str| {
            let label = Label::new(Some(text));
            label.add_css_class(class);
            label.set_justify(gtk4::Justification::Center);
            label.set_wrap(true);
            label.set_max_width_chars(30);
            label
        };
        let name = centered("console-name", &display_console_name(console));
        name.set_wrap(false);
        name.set_ellipsize(pango::EllipsizeMode::End);
        name.set_max_width_chars(20);
        column.append(&name);

        let kind_name = prettify_console_type(&console.console_type);
        let state = power_state_label(kind);
        let meta = if kind_name.is_empty() {
            state.to_string()
        } else {
            format!("{kind_name}  ·  {state}")
        };
        column.append(&centered("console-meta", &meta));

        let button = Button::with_label(console_action_label(kind));
        button.set_halign(Align::Center);
        if kind == ConsolePowerKind::Off {
            button.add_css_class("secondary");
            let on_refresh = Rc::clone(&self.on_refresh);
            button.connect_clicked(move |_| on_refresh());
        } else {
            button.add_css_class("primary");
            button.set_sensitive(!self.offering_unavailable.get());
            let on_connect = Rc::clone(&self.on_connect);
            let console = console.clone();
            button.connect_clicked(move |_| on_connect(console.clone()));
        }
        column.append(&button);

        let sentence = console_sentence(console);
        if !sentence.is_empty() {
            column.append(&centered("console-note", sentence));
        }
        column
    }

    fn rebuild(&self) {
        while let Some(child) = self.row.first_child() {
            self.row.remove(&child);
        }
        for console in self.consoles.borrow().iter() {
            self.row.append(&self.build_console(console));
        }
    }

    fn refresh_view(&self) {
        let error = self.error.borrow().clone();
        self.error_message.set(
            tr(
                "No pudimos ver tus consolas",
                "We could not see your consoles",
                "Não conseguimos ver seus consoles",
            ),
            error.as_deref().unwrap_or_default(),
        );
        let guidance = self.offering_guidance.borrow().clone();
        if self.offering_unavailable.get() {
            self.empty_message.set(
                tr(
                    "Esta cuenta no puede usar Remote Play",
                    "This account cannot use Remote Play",
                    "Esta conta não pode usar o Remote Play",
                ),
                guidance.as_deref().unwrap_or_default(),
            );
        } else {
            self.empty_message.set(
                tr(
                    "No vemos ninguna Xbox tuya",
                    "We cannot see any of your Xbox consoles",
                    "Não vemos nenhum Xbox seu",
                ),
                tr(
                    "Enciéndela y activa las funciones remotas en Configuración > Dispositivos y conexiones > Funciones remotas.",
                    "Turn it on and enable remote features in Settings > Devices & connections > Remote features.",
                    "Ligue-o e ative os recursos remotos em Configurações > Dispositivos e conexões > Recursos remotos.",
                ),
            );
        }
        self.content_stack.set_visible_child_name(content_state(
            self.is_loading.get(),
            error.is_some(),
            self.consoles.borrow().len(),
        ));
    }

    fn apply_static_labels(&self) {
        self.refresh_text.set_text(refresh_label());
        for button in &self.retry_buttons {
            button.set_label(retry_label());
        }
        self.loading.set_text(tr(
            "Buscando tus consolas…",
            "Looking for your consoles…",
            "Procurando seus consoles…",
        ));
    }
}

pub struct RemoteView {
    inner: Rc<RemoteInner>,
}

impl RemoteView {
    pub fn new(on_connect: Rc<dyn Fn(ConsoleInfo)>, on_refresh: Rc<dyn Fn()>) -> Self {
        let root = GtkBox::new(Orientation::Vertical, 0);
        root.add_css_class("page");
        root.set_hexpand(true);
        root.set_vexpand(true);

        let refresh_text = Label::new(None);
        let refresh_content = GtkBox::new(Orientation::Horizontal, 8);
        refresh_content.append(&Icon::new(icons::REFRESH, 16));
        refresh_content.append(&refresh_text);
        let refresh_button = Button::new();
        refresh_button.add_css_class("quiet");
        refresh_button.set_child(Some(&refresh_content));
        refresh_button.set_halign(Align::End);
        let retry_buttons = std::array::from_fn(|_| {
            let button = Button::new();
            button.add_css_class("secondary");
            button
        });
        for button in retry_buttons.iter().chain([&refresh_button]) {
            let on_refresh = Rc::clone(&on_refresh);
            button.connect_clicked(move |_| on_refresh());
        }
        root.append(&refresh_button);

        let row = GtkBox::new(Orientation::Horizontal, 48);
        row.set_halign(Align::Center);
        row.set_valign(Align::Center);
        let scroll = ScrolledWindow::new();
        scroll.set_policy(PolicyType::Automatic, PolicyType::Automatic);
        scroll.set_hexpand(true);
        scroll.set_vexpand(true);
        scroll.set_child(Some(&row));

        let loading = Label::new(None);
        loading.add_css_class("message-text");
        let error_message = Message::new(Some(&retry_buttons[0]));
        let empty_message = Message::new(Some(&retry_buttons[1]));
        let content_stack = Stack::new();
        content_stack.set_hexpand(true);
        content_stack.set_vexpand(true);
        content_stack.add_named(&scroll, Some("list"));
        content_stack.add_named(&loading, Some("loading"));
        content_stack.add_named(&error_message.root, Some("error"));
        content_stack.add_named(&empty_message.root, Some("empty"));
        root.append(&content_stack);

        let inner = Rc::new(RemoteInner {
            root,
            refresh_button,
            refresh_text,
            retry_buttons,
            content_stack,
            loading,
            error_message,
            empty_message,
            row,
            consoles: RefCell::default(),
            is_loading: Cell::new(false),
            error: RefCell::default(),
            offering_unavailable: Cell::new(false),
            offering_guidance: RefCell::default(),
            on_connect,
            on_refresh,
        });
        let view = Self { inner };
        view.refresh_labels();
        view
    }

    /// First console, or the retry button of a notice.
    pub fn focus_first(&self) -> bool {
        match self.inner.content_stack.visible_child() {
            Some(child) => child.child_focus(gtk4::DirectionType::TabForward),
            None => false,
        }
    }

    pub fn root(&self) -> &GtkBox {
        &self.inner.root
    }

    pub fn set_consoles(&self, consoles: Vec<ConsoleInfo>) {
        // Rebuilding an unchanged list would drop the keyboard focus.
        if *self.inner.consoles.borrow() != consoles {
            self.inner.consoles.replace(consoles);
            self.inner.rebuild();
        }
        self.inner.refresh_view();
    }

    pub fn set_loading(&self, loading: bool) {
        self.inner.is_loading.set(loading);
        self.inner.refresh_button.set_sensitive(!loading);
        self.inner.refresh_view();
    }

    pub fn set_error(&self, error: Option<&str>) {
        self.inner.error.replace(
            error
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string),
        );
        self.inner.refresh_view();
    }

    pub fn set_offering_unavailable(&self, unavailable: bool, guidance: Option<&str>) {
        self.inner
            .offering_guidance
            .replace(guidance.map(|text| text.trim().to_string()));
        if self.inner.offering_unavailable.replace(unavailable) != unavailable {
            self.inner.rebuild();
        }
        self.inner.refresh_view();
    }

    pub fn refresh_labels(&self) {
        self.inner.apply_static_labels();
        self.inner.rebuild();
        self.inner.refresh_view();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn console(
        device_name: &str,
        server_id: &str,
        power_state: &str,
        console_type: &str,
    ) -> ConsoleInfo {
        ConsoleInfo {
            device_name: device_name.to_string(),
            server_id: server_id.to_string(),
            power_state: power_state.to_string(),
            console_type: console_type.to_string(),
            play_path: String::new(),
            out_of_home_warning: false,
            wireless_warning: false,
            is_dev_kit: false,
        }
    }

    #[test]
    fn classifies_all_power_states() {
        assert_eq!(classify_power_state("on"), ConsolePowerKind::On);
        assert_eq!(classify_power_state(" ON "), ConsolePowerKind::On);
        assert_eq!(
            classify_power_state("ConnectedStandby"),
            ConsolePowerKind::Standby
        );
        assert_eq!(classify_power_state("standby"), ConsolePowerKind::Standby);
        assert_eq!(classify_power_state("off"), ConsolePowerKind::Off);
        assert_eq!(classify_power_state("OFF"), ConsolePowerKind::Off);
        assert_eq!(classify_power_state(""), ConsolePowerKind::Unknown);
        assert_eq!(classify_power_state("sleeping"), ConsolePowerKind::Unknown);
    }

    #[test]
    fn display_name_falls_back_to_server_id_then_generic_label() {
        let named = console("  Living Room  ", "srv-1", "on", "Xbox Series X");
        assert_eq!(display_console_name(&named), "Living Room");

        let no_name = console("   ", "srv-2", "on", "Xbox Series S");
        assert_eq!(display_console_name(&no_name), "srv-2");

        let anonymous = console("", "   ", "off", "");
        assert_eq!(
            display_console_name(&anonymous),
            tr("Consola Xbox", "Xbox Console", "Console Xbox")
        );
    }

    #[test]
    fn console_type_is_humanized() {
        assert_eq!(prettify_console_type("XboxSeriesS"), "Xbox Series S");
        assert_eq!(prettify_console_type("XboxSeriesX"), "Xbox Series X");
        assert_eq!(prettify_console_type("XboxOne"), "Xbox One");
        assert_eq!(prettify_console_type("XboxOneS"), "Xbox One S");
        assert_eq!(prettify_console_type("XboxOneX"), "Xbox One X");
        assert_eq!(
            prettify_console_type("  Project Scarlett "),
            "Project Scarlett"
        );
    }

    #[test]
    fn the_console_page_keeps_the_list_while_reloading() {
        assert_eq!(content_state(false, false, 0), "empty");
        assert_eq!(content_state(true, false, 0), "loading");
        assert_eq!(content_state(true, false, 2), "list");
        assert_eq!(content_state(false, true, 0), "error");
    }

    #[test]
    fn a_console_only_explains_what_matters() {
        let mut item = console("Sala", "srv", "On", "XboxSeriesS");
        assert!(console_sentence(&item).is_empty());
        item.wireless_warning = true;
        let wireless = console_sentence(&item);
        item.out_of_home_warning = true;
        assert_ne!(console_sentence(&item), wireless);
        item.power_state = "Off".to_string();
        assert!(console_sentence(&item).contains("Sleep"));
    }
}
