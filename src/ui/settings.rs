//! Settings sheet (F9).
//!
//! Form state is kept in live GTK widgets so switching categories preserves
//! edits. Saving always merges the exposed form fields over the latest base
//! [`AppConfig`], leaving unexposed fields untouched.

use std::cell::{Cell, RefCell};
use std::net::IpAddr;
use std::rc::{Rc, Weak};

use gtk4::prelude::*;
use gtk4::{
    gdk, Align, Box as GtkBox, Button, DropDown, Entry, EventControllerFocus, Label, Orientation,
    PolicyType, ScrolledWindow, SpinButton, Stack, StringList, Switch,
};

use super::art::Icon;
use super::dictation::{engine_in_use, Dictation, DictationChoice, News, Phase};
use super::shortcut::Shortcut;
use super::{icons, layout};
use crate::config::{
    AppConfig, BypassCountry, CodecProfile, DictationEngine, DictationLanguage, ProcessPriority,
    StreamResolution,
};
use crate::i18n::{tr, Language};
use crate::regions::{RegionPingResult, AZURE_REGIONS};
use crate::smooth;
use crate::speech::{self, ModelState};
use crate::types::MemorySnapshot;
use crate::types::PluginDiagnostics;
use crate::voice::MicrophoneInfo;

const SETTINGS_CATEGORIES: [SettingsCategory; 6] = [
    SettingsCategory::General,
    SettingsCategory::Network,
    SettingsCategory::Video,
    SettingsCategory::Gamepad,
    SettingsCategory::Voice,
    SettingsCategory::System,
];

/// User intents emitted by the Settings modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsAction {
    Save(AppConfig),
    Cancel,
    /// Header close button: like `Cancel`, but warns about unsaved changes first.
    Close,
    Ping,
    CancelPing,
    RescanGamepads,
    RefreshMemory,
    OpenLog,
    CopyLog,
    /// Gets the model The Box dictates with.
    DownloadDictation,
}

/// Sidebar categories of the Settings modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsCategory {
    General,
    Network,
    Video,
    Gamepad,
    Voice,
    System,
}

/// Pure form state exposed by the Settings modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsDraft {
    pub ui_language: Language,
    pub site_locale: String,
    pub start_fullscreen: bool,
    pub bypass_country: BypassCountry,
    pub custom_bypass_ip: String,
    pub preferred_region: String,
    pub prefer_ipv6: bool,
    pub remote_play_prefer_ipv6: bool,
    pub stream_resolution: StreamResolution,
    pub remote_play_resolution: StreamResolution,
    pub max_video_bitrate_kbps: u32,
    pub codec_profile: CodecProfile,
    pub show_stats_hud: bool,
    pub enable_vibration: bool,
    pub type_on_computer: bool,
    pub microphone_device: String,
    pub microphone_cleanup: bool,
    pub enhance_call_audio: bool,
    pub microphone_shortcut: String,
    pub dictation_engine: DictationEngine,
    pub dictation_language: DictationLanguage,
    pub prevent_sleep: bool,
    pub process_priority: ProcessPriority,
    /// Kept apart from the rest, which is shared with the other The Box.
    pub extra_smoothness: bool,
}

impl SettingsDraft {
    pub fn from_config(config: &AppConfig) -> Self {
        Self {
            ui_language: config.ui_language,
            site_locale: config.site_locale.clone(),
            start_fullscreen: config.start_fullscreen,
            bypass_country: config.bypass_country,
            custom_bypass_ip: config.custom_bypass_ip.clone(),
            preferred_region: config.preferred_region.clone(),
            prefer_ipv6: config.prefer_ipv6,
            remote_play_prefer_ipv6: config.remote_play_prefer_ipv6,
            stream_resolution: config.stream_resolution,
            remote_play_resolution: config.remote_play_resolution,
            max_video_bitrate_kbps: config.max_video_bitrate_kbps,
            codec_profile: config.codec_profile,
            show_stats_hud: config.show_stats_hud,
            enable_vibration: config.enable_vibration,
            type_on_computer: config.type_on_computer,
            microphone_device: config.microphone_device.clone(),
            microphone_cleanup: config.microphone_cleanup,
            enhance_call_audio: config.enhance_call_audio,
            microphone_shortcut: Shortcut::microphone(&config.microphone_shortcut).to_text(),
            dictation_engine: config.dictation_engine,
            dictation_language: config.dictation_language,
            prevent_sleep: config.prevent_sleep,
            process_priority: config.process_priority,
            extra_smoothness: smooth::is_enabled(),
        }
    }
}

/// Field-level validation error produced when saving the form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsValidationError {
    pub field: &'static str,
    pub message: String,
}

/// Validates the site locale: 2 to 16 ASCII alphanumeric characters or `-`.
pub fn validate_site_locale(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    let valid = (2..=16).contains(&trimmed.len())
        && trimmed
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    if valid {
        Ok(trimmed.to_string())
    } else {
        Err(tr(
            "Escribe un idioma como es-ES: solo letras, números y guiones.",
            "Write a language like en-US: letters, digits and hyphens only.",
            "Escreva um idioma como pt-BR: só letras, números e hífens.",
        ))
    }
}

/// Validates the custom bypass IP only when the custom country is selected.
pub fn validate_custom_ip(country: BypassCountry, raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if country != BypassCountry::Custom {
        return Ok(trimmed.to_string());
    }
    match trimmed.parse::<IpAddr>() {
        Ok(ip) => Ok(ip.to_string()),
        Err(_) => Err(tr(
            "Esa dirección IP no es válida.",
            "That IP address is not valid.",
            "Esse endereço IP não é válido.",
        )),
    }
}

/// Unchanged forms close at once; changed ones only after a warning about
/// exactly those changes.
fn discard_decision(dirty: bool, warned: Option<&SettingsDraft>, current: &SettingsDraft) -> bool {
    !dirty || warned == Some(current)
}

/// Category that shows the form field named by a validation error.
fn category_for_field(field: &str) -> SettingsCategory {
    match field {
        "custom_bypass_ip" => SettingsCategory::Network,
        _ => SettingsCategory::General,
    }
}

/// Whether the account may play in a region. Xbox does not always say.
fn region_is_offered(id: &str, offered: &[String]) -> bool {
    let is = |name: &str, id: &str| name.trim().eq_ignore_ascii_case(id);
    let understood = offered
        .iter()
        .any(|name| AZURE_REGIONS.iter().any(|region| is(name, region.id)));
    !understood || offered.iter().any(|name| is(name, id))
}

/// Returns the offered region with the lowest successful latency, if any.
pub fn fastest_region_id(results: &[RegionPingResult], offered: &[String]) -> Option<String> {
    results
        .iter()
        .filter(|result| region_is_offered(&result.id, offered))
        .filter_map(|result| {
            result
                .latency_ms
                .map(|latency| (latency, result.id.as_str()))
        })
        .min_by_key(|(latency, _)| *latency)
        .map(|(_, id)| id.to_string())
}

/// Merges the exposed form fields over `base`, preserving every untouched field.
pub fn apply_form_to_config(
    base: &AppConfig,
    draft: &SettingsDraft,
) -> Result<AppConfig, SettingsValidationError> {
    let site_locale =
        validate_site_locale(&draft.site_locale).map_err(|message| SettingsValidationError {
            field: "site_locale",
            message: message.to_string(),
        })?;
    let custom_bypass_ip = validate_custom_ip(draft.bypass_country, &draft.custom_bypass_ip)
        .map_err(|message| SettingsValidationError {
            field: "custom_bypass_ip",
            message: message.to_string(),
        })?;

    let mut config = base.clone();
    config.ui_language = draft.ui_language;
    config.site_locale = site_locale;
    config.start_fullscreen = draft.start_fullscreen;
    config.bypass_country = draft.bypass_country;
    config.custom_bypass_ip = custom_bypass_ip;
    let preferred = draft.preferred_region.trim();
    config.preferred_region = if preferred.is_empty() {
        "default".to_string()
    } else {
        preferred.to_string()
    };
    config.prefer_ipv6 = draft.prefer_ipv6;
    config.remote_play_prefer_ipv6 = draft.remote_play_prefer_ipv6;
    config.stream_resolution = draft.stream_resolution;
    config.remote_play_resolution = draft.remote_play_resolution;
    config.max_video_bitrate_kbps = draft.max_video_bitrate_kbps;
    config.codec_profile = draft.codec_profile;
    config.show_stats_hud = draft.show_stats_hud;
    config.enable_vibration = draft.enable_vibration;
    config.type_on_computer = draft.type_on_computer;
    config.microphone_device = draft.microphone_device.clone();
    config.microphone_cleanup = draft.microphone_cleanup;
    config.enhance_call_audio = draft.enhance_call_audio;
    config.microphone_shortcut = draft.microphone_shortcut.clone();
    config.dictation_engine = draft.dictation_engine;
    config.dictation_language = draft.dictation_language;
    config.prevent_sleep = draft.prevent_sleep;
    config.process_priority = draft.process_priority;
    Ok(config)
}

type Refresher = Box<dyn Fn()>;

fn category_label(category: SettingsCategory) -> &'static str {
    match category {
        SettingsCategory::General => tr("General", "General", "Geral"),
        SettingsCategory::Network => tr("Red", "Network", "Rede"),
        SettingsCategory::Video => tr("Imagen", "Picture", "Imagem"),
        SettingsCategory::Gamepad => tr("Mando", "Controller", "Controle"),
        SettingsCategory::Voice => tr("Voz", "Voice", "Voz"),
        SettingsCategory::System => tr("Sistema", "System", "Sistema"),
    }
}

fn category_slug(category: SettingsCategory) -> &'static str {
    match category {
        SettingsCategory::General => "general",
        SettingsCategory::Network => "network",
        SettingsCategory::Video => "video",
        SettingsCategory::Gamepad => "gamepad",
        SettingsCategory::Voice => "voice",
        SettingsCategory::System => "system",
    }
}

fn region_option_ids() -> Vec<&'static str> {
    let mut options = Vec::with_capacity(AZURE_REGIONS.len() + 1);
    options.push("default");
    options.extend(AZURE_REGIONS.iter().map(|region| region.id));
    options
}

fn language_labels() -> Vec<String> {
    [
        tr("Automático", "Automatic", "Automático"),
        "Español",
        "English",
        "Português (BR)",
    ]
    .map(str::to_string)
    .to_vec()
}

fn bypass_labels() -> Vec<String> {
    [
        tr("Mi país", "My country", "Meu país"),
        tr("Estados Unidos", "United States", "Estados Unidos"),
        tr("Brasil", "Brazil", "Brasil"),
        tr("Japón", "Japan", "Japão"),
        tr("Corea del Sur", "South Korea", "Coreia do Sul"),
        tr("Polonia", "Poland", "Polônia"),
        tr("IP personalizada", "Custom IP", "IP personalizado"),
    ]
    .map(str::to_string)
    .to_vec()
}

fn resolution_labels() -> Vec<String> {
    [
        tr("Automática", "Automatic", "Automática"),
        "720p",
        "1080p",
        tr(
            "1080p, calidad alta",
            "1080p, high quality",
            "1080p, alta qualidade",
        ),
    ]
    .map(str::to_string)
    .to_vec()
}

fn codec_labels() -> Vec<String> {
    [
        tr("Equilibrada", "Balanced", "Equilibrada"),
        tr("Mejor imagen", "Better picture", "Melhor imagem"),
        tr("Menor retraso", "Lower delay", "Menor atraso"),
    ]
    .map(str::to_string)
    .to_vec()
}

fn priority_labels() -> Vec<String> {
    [
        tr("Normal", "Normal", "Normal"),
        tr("Por encima de lo normal", "Above normal", "Acima do normal"),
        tr("Alta", "High", "Alta"),
    ]
    .map(str::to_string)
    .to_vec()
}

fn typing_labels() -> Vec<String> {
    [
        tr(
            "El teclado de Xbox",
            "The Xbox keyboard",
            "O teclado do Xbox",
        ),
        tr(
            "El teclado del PC",
            "The computer keyboard",
            "O teclado do PC",
        ),
    ]
    .map(str::to_string)
    .to_vec()
}

/// Same order as [`region_option_ids`].
fn region_labels() -> Vec<String> {
    let mut labels = Vec::with_capacity(AZURE_REGIONS.len() + 1);
    labels.push(tr("Automática", "Automatic", "Automática").to_string());
    labels.extend(
        AZURE_REGIONS
            .iter()
            .map(|region| format!("{} {}", region.flag, region.display_name)),
    );
    labels
}

/// Builds a dropdown whose labels follow the language while keeping the
/// selected index, which maps 1:1 to the option values.
fn make_dropdown(refreshers: &mut Vec<Refresher>, labels: fn() -> Vec<String>) -> DropDown {
    let initial = labels();
    let initial: Vec<&str> = initial.iter().map(String::as_str).collect();
    let dropdown = DropDown::from_strings(&initial);
    let bound = dropdown.clone();
    refreshers.push(Box::new(move || {
        let Some(list) = bound
            .model()
            .and_then(|model| model.downcast::<StringList>().ok())
        else {
            return;
        };
        let selected = bound.selected();
        let labels = labels();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        list.splice(0, list.n_items(), &labels);
        bound.set_selected(selected);
    }));
    dropdown
}

/// A saved region this build does not list survives until the user picks one.
fn draft_preferred_region(unknown: Option<&str>, touched: bool, selected: u32) -> String {
    match unknown {
        Some(region) if !touched => region.to_string(),
        _ => region_option_ids()
            .get(selected as usize)
            .copied()
            .unwrap_or("default")
            .to_string(),
    }
}

fn unknown_region(preferred: &str) -> Option<String> {
    let trimmed = preferred.trim();
    let known = trimmed.is_empty()
        || region_option_ids()
            .iter()
            .any(|id| id.eq_ignore_ascii_case(trimmed));
    (!known).then(|| trimmed.to_string())
}

fn preferred_region_index(preferred: &str) -> u32 {
    let trimmed = preferred.trim();
    if trimmed.eq_ignore_ascii_case("default") {
        return 0;
    }
    AZURE_REGIONS
        .iter()
        .position(|region| region.id.eq_ignore_ascii_case(trimmed))
        .map_or(0, |index| (index + 1) as u32)
}

fn language_to_index(language: Language) -> u32 {
    match language {
        Language::Auto => 0,
        Language::Spanish => 1,
        Language::English => 2,
        Language::Portuguese => 3,
    }
}

fn language_from_index(index: u32) -> Language {
    match index {
        1 => Language::Spanish,
        2 => Language::English,
        3 => Language::Portuguese,
        _ => Language::Auto,
    }
}

fn bypass_to_index(country: BypassCountry) -> u32 {
    match country {
        BypassCountry::Off => 0,
        BypassCountry::Us => 1,
        BypassCountry::Br => 2,
        BypassCountry::Jp => 3,
        BypassCountry::Kr => 4,
        BypassCountry::Pl => 5,
        BypassCountry::Custom => 6,
    }
}

fn bypass_from_index(index: u32) -> BypassCountry {
    match index {
        0 => BypassCountry::Off,
        1 => BypassCountry::Us,
        2 => BypassCountry::Br,
        3 => BypassCountry::Jp,
        4 => BypassCountry::Kr,
        5 => BypassCountry::Pl,
        _ => BypassCountry::Custom,
    }
}

fn resolution_to_index(resolution: StreamResolution) -> u32 {
    match resolution {
        StreamResolution::Auto => 0,
        StreamResolution::P720 => 1,
        StreamResolution::P1080 => 2,
        StreamResolution::P1080Hq => 3,
    }
}

fn resolution_from_index(index: u32) -> StreamResolution {
    match index {
        0 => StreamResolution::Auto,
        1 => StreamResolution::P720,
        2 => StreamResolution::P1080,
        _ => StreamResolution::P1080Hq,
    }
}

fn codec_to_index(profile: CodecProfile) -> u32 {
    match profile {
        CodecProfile::Default => 0,
        CodecProfile::High => 1,
        CodecProfile::Low => 2,
    }
}

fn codec_from_index(index: u32) -> CodecProfile {
    match index {
        0 => CodecProfile::Default,
        1 => CodecProfile::High,
        _ => CodecProfile::Low,
    }
}

fn priority_to_index(priority: ProcessPriority) -> u32 {
    match priority {
        ProcessPriority::Normal => 0,
        ProcessPriority::AboveNormal => 1,
        ProcessPriority::High => 2,
    }
}

fn priority_from_index(index: u32) -> ProcessPriority {
    match index {
        0 => ProcessPriority::Normal,
        1 => ProcessPriority::AboveNormal,
        _ => ProcessPriority::High,
    }
}

fn make_label(text: &str, class: &str) -> Label {
    let label = Label::new(Some(text));
    if !class.is_empty() {
        label.add_css_class(class);
    }
    label.set_xalign(0.0);
    label
}

fn bind_label(
    refreshers: &mut Vec<Refresher>,
    label: &Label,
    text: impl Fn() -> &'static str + 'static,
) {
    label.set_label(text());
    let label = label.clone();
    refreshers.push(Box::new(move || label.set_label(text())));
}

fn bind_button_label(
    refreshers: &mut Vec<Refresher>,
    button: &Button,
    text: impl Fn() -> &'static str + 'static,
) {
    button.set_label(text());
    let button = button.clone();
    refreshers.push(Box::new(move || button.set_label(text())));
}

fn bind_button_tooltip(
    refreshers: &mut Vec<Refresher>,
    button: &Button,
    text: impl Fn() -> &'static str + 'static,
) {
    button.set_tooltip_text(Some(text()));
    let button = button.clone();
    refreshers.push(Box::new(move || button.set_tooltip_text(Some(text()))));
}

/// A group of rows. Its title is only needed when the page has more than one.
fn make_section(refreshers: &mut Vec<Refresher>, title: Option<fn() -> &'static str>) -> GtkBox {
    let section = GtkBox::new(Orientation::Vertical, 0);
    section.add_css_class("settings-group");
    section.set_hexpand(true);
    if let Some(title) = title {
        let title_label = make_label("", "settings-title");
        bind_label(refreshers, &title_label, title);
        section.append(&title_label);
    }
    section
}

/// One line: what it is on the left, its control on the right.
fn make_field(
    section: &GtkBox,
    refreshers: &mut Vec<Refresher>,
    text: impl Fn() -> &'static str + 'static,
    widget: &impl IsA<gtk4::Widget>,
) -> GtkBox {
    let row = GtkBox::new(Orientation::Horizontal, 20);
    row.add_css_class("settings-row");
    row.set_hexpand(true);
    let label = make_label("", "");
    label.set_hexpand(true);
    label.set_valign(Align::Center);
    label.set_wrap(true);
    bind_label(refreshers, &label, text);
    widget.set_valign(Align::Center);
    widget.set_halign(Align::End);
    row.append(&label);
    row.append(widget);
    widget
        .upcast_ref::<gtk4::Widget>()
        .update_relation(&[gtk4::accessible::Relation::LabelledBy(
            &[label.upcast_ref()],
        )]);
    section.append(&row);
    row
}

fn append_hint(
    section: &GtkBox,
    refreshers: &mut Vec<Refresher>,
    text: impl Fn() -> &'static str + 'static,
) {
    let hint = make_label("", "settings-note");
    hint.set_wrap(true);
    bind_label(refreshers, &hint, text);
    section.append(&hint);
}

fn make_check(
    section: &GtkBox,
    refreshers: &mut Vec<Refresher>,
    text: impl Fn() -> &'static str + 'static,
    active: bool,
) -> Switch {
    let check = Switch::new();
    check.set_active(active);
    make_field(section, refreshers, text, &check);
    check
}

fn make_button(
    refreshers: &mut Vec<Refresher>,
    class: &str,
    text: impl Fn() -> &'static str + 'static,
) -> Button {
    let button = Button::new();
    button.add_css_class(class);
    bind_button_label(refreshers, &button, text);
    button
}

fn clear_container(container: &GtkBox) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

fn set_inline_error(label: &Label, message: Option<&str>) {
    match message {
        Some(text) => {
            label.set_label(text);
            label.set_visible(true);
        }
        None => {
            label.set_label("");
            label.set_visible(false);
        }
    }
}

fn ok_missing(ok: bool) -> &'static str {
    if ok {
        tr("OK", "OK", "OK")
    } else {
        tr("FALTA", "MISSING", "FALTA")
    }
}

/// Says who does the work; the name is there for bug reports.
fn decoder_text(decoder: Option<&str>) -> String {
    let Some(name) = decoder.map(str::trim).filter(|name| !name.is_empty()) else {
        return "—".to_string();
    };
    let lower = name.to_ascii_lowercase();
    let kind = if lower.contains("va-api") || lower.starts_with("va") {
        tr("Tarjeta gráfica", "Graphics card", "Placa de vídeo")
    } else {
        tr("Procesador", "Processor", "Processador")
    };
    format!("{kind}  ·  {name}")
}

fn dictation_engine_labels() -> Vec<String> {
    vec!["Superwhisper".to_string(), "The Box".to_string()]
}

fn dictation_engine_to_index(engine: DictationEngine) -> u32 {
    u32::from(engine_in_use(engine) == DictationEngine::TheBox)
}

/// The engine of a row. The one that was `saved` stays as it is if the row still
/// means the same.
fn dictation_engine_from_index(index: u32, saved: DictationEngine) -> DictationEngine {
    match index {
        index if index == dictation_engine_to_index(saved) => saved,
        0 => DictationEngine::Superwhisper,
        _ => DictationEngine::TheBox,
    }
}

const DICTATION_LANGUAGES: [DictationLanguage; 5] = [
    DictationLanguage::Auto,
    DictationLanguage::Spanish,
    DictationLanguage::English,
    DictationLanguage::Portuguese,
    DictationLanguage::Italian,
];

fn dictation_language_labels() -> Vec<String> {
    let app = tr("El de la aplicación", "The app's", "O do aplicativo");
    [app, "Español", "English", "Português", "Italiano"]
        .map(str::to_string)
        .to_vec()
}

fn dictation_language_to_index(language: DictationLanguage) -> u32 {
    let mut languages = DICTATION_LANGUAGES.iter();
    languages.position(|one| *one == language).unwrap_or(0) as u32
}

fn dictation_language_from_index(index: u32) -> DictationLanguage {
    let language = DICTATION_LANGUAGES.get(index as usize);
    language.copied().unwrap_or_default()
}

/// Every microphone to offer, the chosen one included even while unplugged.
fn microphone_choices(chosen: &str, found: &[MicrophoneInfo]) -> Vec<MicrophoneInfo> {
    let mut choices = vec![MicrophoneInfo {
        id: String::new(),
        name: tr("El del sistema", "The system's", "O do sistema").to_string(),
    }];
    choices.extend(found.iter().cloned());
    if !choices.iter().any(|choice| choice.id == chosen) {
        choices.push(MicrophoneInfo {
            id: chosen.to_string(),
            name: tr("No conectado", "Not connected", "Não conectado").to_string(),
        });
    }
    choices
}

enum RamState {
    Empty,
    Snapshot(MemorySnapshot),
}

struct SettingsInner {
    on_action: Rc<dyn Fn(SettingsAction)>,
    root: GtkBox,
    stack: Stack,
    body_scroll: ScrolledWindow,
    nav_buttons: Vec<Button>,
    active_category: RefCell<SettingsCategory>,
    base_config: RefCell<AppConfig>,
    /// Form contents right after loading, to detect unsaved changes.
    baseline: RefCell<SettingsDraft>,
    discard_warned_draft: RefCell<Option<SettingsDraft>>,
    refreshers: Vec<Refresher>,
    header_close_button: Button,
    language_dd: DropDown,
    locale_entry: Entry,
    locale_error: Label,
    fullscreen_check: Switch,
    bypass_dd: DropDown,
    custom_ip_row: GtkBox,
    custom_ip_entry: Entry,
    custom_ip_error: Label,
    preferred_dd: DropDown,
    unknown_preferred_region: RefCell<Option<String>>,
    preferred_touched: Cell<bool>,
    prefer_ipv6_check: Switch,
    remote_play_prefer_ipv6_check: Switch,
    ping_button: Button,
    use_fastest_button: Button,
    ping_status_label: Label,
    ping_results_box: GtkBox,
    ping_running: Cell<bool>,
    ping_results: RefCell<Vec<RegionPingResult>>,
    offered_regions: RefCell<Vec<String>>,
    stream_resolution_dd: DropDown,
    smoothness_check: Switch,
    remote_resolution_dd: DropDown,
    bitrate_spin: SpinButton,
    codec_dd: DropDown,
    show_stats_hud_check: Switch,
    decoder_label: Label,
    active_decoder: RefCell<Option<String>>,
    plugins: RefCell<Option<PluginDiagnostics>>,
    gamepads_label: Label,
    gamepads: RefCell<Vec<String>>,
    rescan_button: Button,
    enable_vibration_check: Switch,
    typing_dd: DropDown,
    microphone_dd: DropDown,
    /// Same order as the rows of `microphone_dd`.
    microphone_ids: RefCell<Vec<String>>,
    microphones: RefCell<Vec<MicrophoneInfo>>,
    microphone_cleanup_check: Switch,
    enhance_call_audio_check: Switch,
    shortcut_button: Button,
    shortcut: Cell<Shortcut>,
    /// Whether the next keys are the new shortcut.
    shortcut_wanted: Cell<bool>,
    dictation_dd: DropDown,
    dictation_language_dd: DropDown,
    /// What only matters while The Box dictates.
    dictation_rows: GtkBox,
    dictation_button: Button,
    remove_dictation_button: Button,
    dictation_note: Label,
    /// A dictation to try how it goes, and what came out of it.
    dictation: Rc<Dictation>,
    dictation_result: RefCell<Option<String>>,
    prevent_sleep_check: Switch,
    priority_dd: DropDown,
    ram_label: Label,
    ram_state: RefCell<RamState>,
    refresh_ram_button: Button,
    diagnostics_label: Label,
    open_log_button: Button,
    copy_log_button: Button,
    error_label: Label,
    cancel_button: Button,
    save_button: Button,
}

impl SettingsInner {
    fn set_category(&self, category: SettingsCategory) {
        *self.active_category.borrow_mut() = category;
        self.stack.set_visible_child_name(category_slug(category));
        for (index, button) in self.nav_buttons.iter().enumerate() {
            if SETTINGS_CATEGORIES[index] == category {
                button.add_css_class("current");
            } else {
                button.remove_css_class("current");
            }
        }
        self.body_scroll.vadjustment().set_value(0.0);
        self.want_shortcut(false);
        self.stop_dictation();
    }

    fn load_config(&self, config: &AppConfig) {
        *self.base_config.borrow_mut() = config.clone();
        self.language_dd
            .set_selected(language_to_index(config.ui_language));
        self.locale_entry.set_text(&config.site_locale);
        self.fullscreen_check.set_active(config.start_fullscreen);
        self.bypass_dd
            .set_selected(bypass_to_index(config.bypass_country));
        self.custom_ip_entry.set_text(&config.custom_bypass_ip);
        self.preferred_dd
            .set_selected(preferred_region_index(&config.preferred_region));
        *self.unknown_preferred_region.borrow_mut() = unknown_region(&config.preferred_region);
        self.preferred_touched.set(false);
        self.prefer_ipv6_check.set_active(config.prefer_ipv6);
        self.remote_play_prefer_ipv6_check
            .set_active(config.remote_play_prefer_ipv6);
        self.stream_resolution_dd
            .set_selected(resolution_to_index(config.stream_resolution));
        self.remote_resolution_dd
            .set_selected(resolution_to_index(config.remote_play_resolution));
        self.bitrate_spin
            .set_value(f64::from(config.max_video_bitrate_kbps));
        self.smoothness_check.set_active(smooth::is_enabled());
        self.codec_dd
            .set_selected(codec_to_index(config.codec_profile));
        self.show_stats_hud_check.set_active(config.show_stats_hud);
        self.enable_vibration_check
            .set_active(config.enable_vibration);
        self.typing_dd
            .set_selected(u32::from(config.type_on_computer));
        self.render_microphones(&config.microphone_device);
        self.microphone_cleanup_check
            .set_active(config.microphone_cleanup);
        self.enhance_call_audio_check
            .set_active(config.enhance_call_audio);
        self.shortcut
            .set(Shortcut::microphone(&config.microphone_shortcut));
        self.want_shortcut(false);
        self.dictation_dd
            .set_selected(dictation_engine_to_index(config.dictation_engine));
        self.dictation_language_dd
            .set_selected(dictation_language_to_index(config.dictation_language));
        self.stop_dictation();
        self.prevent_sleep_check.set_active(config.prevent_sleep);
        self.priority_dd
            .set_selected(priority_to_index(config.process_priority));
        self.clear_errors();
        self.sync_custom_ip_state();
        *self.baseline.borrow_mut() = self.current_draft();
        self.discard_warned_draft.replace(None);
    }

    fn is_dirty(&self) -> bool {
        self.current_draft() != *self.baseline.borrow()
    }

    fn confirm_discard(&self) -> bool {
        let current = self.current_draft();
        let warned = self.discard_warned_draft.borrow().clone();
        if discard_decision(self.is_dirty(), warned.as_ref(), &current) {
            return true;
        }
        self.discard_warned_draft.replace(Some(current));
        self.set_error(tr(
            "Tienes cambios sin guardar. Cierra otra vez para descartarlos.",
            "You have unsaved changes. Close again to discard them.",
            "Você tem alterações não salvas. Feche de novo para descartá-las.",
        ));
        false
    }

    fn clear_errors(&self) {
        self.error_label.set_label("");
        self.error_label.set_visible(false);
        set_inline_error(&self.locale_error, None);
        set_inline_error(&self.custom_ip_error, None);
    }

    fn set_error(&self, message: &str) {
        let trimmed = message.trim();
        self.error_label.set_label(trimmed);
        self.error_label.set_visible(!trimmed.is_empty());
    }

    fn sync_custom_ip_state(&self) {
        let country = bypass_from_index(self.bypass_dd.selected());
        let is_custom = country == BypassCountry::Custom;
        self.custom_ip_row.set_visible(is_custom);
        self.custom_ip_entry.set_sensitive(is_custom);
        if !is_custom {
            set_inline_error(&self.custom_ip_error, None);
        }
    }

    fn current_draft(&self) -> SettingsDraft {
        let preferred_region = draft_preferred_region(
            self.unknown_preferred_region.borrow().as_deref(),
            self.preferred_touched.get(),
            self.preferred_dd.selected(),
        );
        let bitrate = self.bitrate_spin.value().round().clamp(0.0, 50_000.0) as u32;
        SettingsDraft {
            ui_language: language_from_index(self.language_dd.selected()),
            site_locale: self.locale_entry.text().trim().to_string(),
            start_fullscreen: self.fullscreen_check.is_active(),
            bypass_country: bypass_from_index(self.bypass_dd.selected()),
            custom_bypass_ip: self.custom_ip_entry.text().trim().to_string(),
            preferred_region,
            prefer_ipv6: self.prefer_ipv6_check.is_active(),
            remote_play_prefer_ipv6: self.remote_play_prefer_ipv6_check.is_active(),
            stream_resolution: resolution_from_index(self.stream_resolution_dd.selected()),
            remote_play_resolution: resolution_from_index(self.remote_resolution_dd.selected()),
            max_video_bitrate_kbps: bitrate,
            codec_profile: codec_from_index(self.codec_dd.selected()),
            show_stats_hud: self.show_stats_hud_check.is_active(),
            enable_vibration: self.enable_vibration_check.is_active(),
            type_on_computer: self.typing_dd.selected() == 1,
            microphone_device: self.chosen_microphone(),
            microphone_cleanup: self.microphone_cleanup_check.is_active(),
            enhance_call_audio: self.enhance_call_audio_check.is_active(),
            microphone_shortcut: self.shortcut.get().to_text(),
            dictation_engine: dictation_engine_from_index(
                self.dictation_dd.selected(),
                self.base_config.borrow().dictation_engine,
            ),
            dictation_language: dictation_language_from_index(
                self.dictation_language_dd.selected(),
            ),
            prevent_sleep: self.prevent_sleep_check.is_active(),
            process_priority: priority_from_index(self.priority_dd.selected()),
            extra_smoothness: self.smoothness_check.is_active(),
        }
    }

    fn save(&self) {
        let draft = self.current_draft();
        let locale_result = validate_site_locale(&draft.site_locale);
        let ip_result = validate_custom_ip(draft.bypass_country, &draft.custom_bypass_ip);
        set_inline_error(&self.locale_error, locale_result.as_ref().err().copied());
        set_inline_error(&self.custom_ip_error, ip_result.as_ref().err().copied());

        let base = self.base_config.borrow().clone();
        match apply_form_to_config(&base, &draft) {
            Ok(config) => {
                self.set_error("");
                *self.base_config.borrow_mut() = config.clone();
                if draft.extra_smoothness != smooth::is_enabled() {
                    smooth::set_enabled(draft.extra_smoothness);
                }
                (self.on_action)(SettingsAction::Save(config));
            }
            Err(error) => {
                // The validation message replaced the discard warning.
                self.discard_warned_draft.replace(None);
                self.set_error(&error.message);
                self.set_category(category_for_field(error.field));
                let entry = if error.field == "custom_bypass_ip" {
                    &self.custom_ip_entry
                } else {
                    &self.locale_entry
                };
                let _ = entry.grab_focus();
            }
        }
    }

    fn update_ping_controls(&self) {
        let running = self.ping_running.get();
        self.ping_button.set_label(if running {
            tr("Cancelar", "Cancel", "Cancelar")
        } else {
            tr("Medir", "Measure", "Medir")
        });
        let has_results = !self.ping_results.borrow().is_empty();
        let fastest = {
            let results = self.ping_results.borrow();
            fastest_region_id(&results, &self.offered_regions.borrow()).is_some()
        };
        self.use_fastest_button.set_sensitive(!running && fastest);
        if running {
            self.ping_status_label
                .set_label(tr("Midiendo…", "Measuring…", "Medindo…"));
        } else if !has_results {
            self.ping_status_label.set_label(tr(
                "Mide los 19 servidores en un par de segundos.",
                "Measures all 19 servers in a couple of seconds.",
                "Mede os 19 servidores em alguns segundos.",
            ));
        } else if fastest {
            self.ping_status_label.set_label(tr(
                "Cuantos menos milisegundos, mejor responde el mando.",
                "Fewer milliseconds mean a more responsive controller.",
                "Quanto menos milissegundos, melhor responde o controle.",
            ));
        } else {
            self.ping_status_label.set_label(tr(
                "Ningún servidor respondió. Revisa tu conexión.",
                "No server answered. Check your connection.",
                "Nenhum servidor respondeu. Verifique sua conexão.",
            ));
        }
    }

    fn render_ping_results(&self) {
        clear_container(&self.ping_results_box);
        let results = self.ping_results.borrow().clone();
        self.ping_results_box.set_visible(!results.is_empty());
        if results.is_empty() {
            return;
        }
        for result in &results {
            let row = GtkBox::new(Orientation::Horizontal, 8);
            row.add_css_class("region-row");
            let name_text = if result.display_name.trim().is_empty() {
                result.id.clone()
            } else {
                result.display_name.clone()
            };
            let name_label = make_label(&name_text, "");
            name_label.set_hexpand(true);
            name_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            let offered = region_is_offered(&result.id, &self.offered_regions.borrow());
            let (latency_text, latency_class) = match result.latency_ms {
                _ if !offered => (
                    tr(
                        "no disponible en tu cuenta",
                        "not available to your account",
                        "não disponível na sua conta",
                    )
                    .to_string(),
                    "",
                ),
                Some(ms) => {
                    let class = if ms <= 80 {
                        "good"
                    } else if ms <= 160 {
                        "fair"
                    } else {
                        "problem"
                    };
                    (format!("{ms} ms"), class)
                }
                None => (
                    tr("sin respuesta", "no response", "sem resposta").to_string(),
                    "problem",
                ),
            };
            let latency_label = make_label(&latency_text, latency_class);
            latency_label.set_halign(Align::End);
            row.append(&name_label);
            row.append(&latency_label);
            self.ping_results_box.append(&row);
        }
    }

    fn apply_fastest_region(&self) {
        let results = self.ping_results.borrow().clone();
        let Some(id) = fastest_region_id(&results, &self.offered_regions.borrow()) else {
            return;
        };
        let options = region_option_ids();
        let Some(index) = options
            .iter()
            .position(|candidate| *candidate == id.as_str())
        else {
            return;
        };
        self.preferred_dd.set_selected(index as u32);
        let display = results
            .iter()
            .find(|result| result.id == id)
            .map(|result| match result.latency_ms {
                Some(ms) => format!("{} ({ms} ms)", result.display_name),
                None => result.display_name.clone(),
            })
            .unwrap_or_else(|| id.clone());
        let text = format!(
            "{} {display} — {}",
            tr("Elegido:", "Selected:", "Escolhido:"),
            tr(
                "guarda para aplicarlo",
                "save to apply it",
                "salve para aplicar"
            )
        );
        self.ping_status_label.set_label(&text);
    }

    fn chosen_microphone(&self) -> String {
        self.microphone_ids
            .borrow()
            .get(self.microphone_dd.selected() as usize)
            .cloned()
            .unwrap_or_default()
    }

    fn render_microphones(&self, chosen: &str) {
        let choices = microphone_choices(chosen, &self.microphones.borrow());
        let names: Vec<&str> = choices.iter().map(|choice| choice.name.as_str()).collect();
        let selected = choices.iter().position(|choice| choice.id == chosen);
        self.microphone_dd.set_model(Some(&StringList::new(&names)));
        self.microphone_dd
            .set_selected(selected.unwrap_or(0) as u32);
        *self.microphone_ids.borrow_mut() = choices.into_iter().map(|choice| choice.id).collect();
    }

    fn stop_dictation(&self) {
        self.dictation.unfollow();
        self.dictation_result.replace(None);
        self.render_dictation();
    }

    /// Downloads the model if it is missing, or else tries the dictation with
    /// what the form says, saved or not.
    fn press_dictation(&self) {
        match speech::model_state() {
            ModelState::Downloading(_) => return,
            ModelState::Ready => {}
            ModelState::Missing | ModelState::Failed => {
                return (self.on_action)(SettingsAction::DownloadDictation);
            }
        }
        if self.dictation.phase() == Phase::Idle {
            self.dictation_result.replace(None);
            self.dictation.follow(DictationChoice {
                engine: DictationEngine::TheBox,
                language: dictation_language_from_index(self.dictation_language_dd.selected()),
                microphone: self.chosen_microphone(),
            });
        }
        self.dictation.toggle();
    }

    fn hear(&self, news: News) {
        match news {
            News::Phase => {}
            News::Failed(problem) => {
                self.dictation_result
                    .replace(Some(problem.text().to_string()));
            }
            News::Text(text) => {
                self.dictation_result.replace(Some(format!("«{text}»")));
            }
        }
        self.render_dictation();
    }

    fn render_dictation(&self) {
        let own = self.dictation_dd.selected() == 1;
        self.dictation_rows.set_visible(own);
        let state = speech::model_state();
        let phase = self.dictation.phase();
        let label = match (state, phase) {
            (ModelState::Missing | ModelState::Failed, _) => {
                let text = tr("Descargar", "Download", "Baixar");
                format!("{text} ({}\u{a0}MB)", speech::DOWNLOAD_MB)
            }
            (ModelState::Downloading(percent), _) => {
                let text = tr("Descargando…", "Downloading…", "Baixando…");
                format!("{text} {percent}\u{a0}%")
            }
            (_, Phase::Idle) => tr("Probar", "Try it", "Testar").to_string(),
            (_, Phase::Opening) => tr("Abriendo…", "Opening…", "Abrindo…").to_string(),
            (_, Phase::Listening) => tr("Terminar", "Finish", "Terminar").to_string(),
            (_, Phase::Writing) => tr("Escribiendo…", "Writing…", "Escrevendo…").to_string(),
        };
        self.dictation_button.set_label(&label);
        self.remove_dictation_button
            .set_visible(state == ModelState::Ready && phase == Phase::Idle);
        let result = self.dictation_result.borrow();
        let note = match (&*result, state, phase) {
            (_, ModelState::Failed, _) => tr(
                "No se pudo descargar. Revisa tu conexión y prueba otra vez.",
                "It could not be downloaded. Check your connection and try again.",
                "Não foi possível baixar. Verifique sua conexão e tente de novo.",
            ),
            (_, _, Phase::Listening) => tr(
                "Te escuchamos. Di algo y pulsa Terminar.",
                "We are listening. Say something and press Finish.",
                "Estamos ouvindo. Diga algo e pressione Terminar.",
            ),
            (Some(result), _, _) => result,
            _ => tr(
                "Tu voz se convierte en texto aquí mismo, sin salir de tu PC. Se descarga una sola vez.",
                "Your voice becomes text right here, without leaving your PC. It is downloaded only once.",
                "Sua voz vira texto aqui mesmo, sem sair do seu PC. É baixado uma única vez.",
            ),
        };
        self.dictation_note.set_label(note);
        if phase != Phase::Idle || result.is_some() {
            // What it says is at the end of the page.
            let position = self.body_scroll.vadjustment();
            position.set_value(position.upper());
        }
    }

    fn want_shortcut(&self, wanted: bool) {
        self.shortcut_wanted.set(wanted);
        self.render_shortcut();
    }

    fn render_shortcut(&self) {
        let label = if self.shortcut_wanted.get() {
            tr(
                "Pulsa las teclas…",
                "Press the keys…",
                "Pressione as teclas…",
            )
            .to_string()
        } else {
            self.shortcut.get().label()
        };
        self.shortcut_button.set_label(&label);
    }

    fn take_shortcut(&self, pressed: Shortcut) {
        if pressed.is_press() {
            return;
        }
        if pressed == Shortcut::new(gdk::Key::Escape, gdk::ModifierType::empty()) {
            self.clear_errors();
        } else if pressed.is_taken() {
            let reason = tr(
                "ya se usa para otra cosa. Prueba con otras teclas.",
                "is already used for something else. Try other keys.",
                "já é usado para outra coisa. Tente outras teclas.",
            );
            self.set_error(&format!("{} {reason}", pressed.label()));
            return;
        } else {
            self.clear_errors();
            self.shortcut.set(pressed);
        }
        self.want_shortcut(false);
    }

    fn render_gamepads(&self) {
        let gamepads = self.gamepads.borrow();
        let text = if gamepads.is_empty() {
            tr("Ninguno por ahora", "None yet", "Nenhum por enquanto").to_string()
        } else {
            gamepads.iter().cloned().collect::<Vec<_>>().join("\n")
        };
        self.gamepads_label.set_label(&text);
    }

    fn render_ram(&self) {
        let text = match &*self.ram_state.borrow() {
            RamState::Empty => "—".to_string(),
            RamState::Snapshot(snapshot) => format!("{:.0}\u{a0}MB", snapshot.total_mb),
        };
        self.ram_label.set_label(&text);
    }

    fn render_diagnostics(&self) {
        let diagnostics = self.plugins.borrow().clone();
        let Some(diagnostics) = diagnostics else {
            self.diagnostics_label.set_label(tr(
                "Diagnósticos de GStreamer no disponibles todavía.",
                "GStreamer diagnostics not available yet.",
                "Diagnósticos do GStreamer ainda não disponíveis.",
            ));
            return;
        };
        let version = if diagnostics.gstreamer_version.trim().is_empty() {
            "—"
        } else {
            diagnostics.gstreamer_version.trim()
        };
        let decoders = if diagnostics.available_decoders.is_empty() {
            "—".to_string()
        } else {
            diagnostics.available_decoders.join(", ")
        };
        let decoder = diagnostics.video_decoder.as_deref().unwrap_or("—");
        let audio = diagnostics.audio_sink.as_deref().unwrap_or("—");
        let missing = if diagnostics.missing_packages.is_empty() {
            tr("ninguno", "none", "nenhum").to_string()
        } else {
            crate::packages::install_command(&diagnostics.missing_packages)
        };
        let va_api = if diagnostics.vapostproc {
            "vapostproc"
        } else {
            "—"
        };
        let text = format!(
            "GStreamer: {version}\nWebRTC: {} · ICE: {} · DTLS: {} · SCTP: {}\n{}: {} · {}: {} · {}: {} · Opus: {}\n{}: {decoders} · {}: {decoder}\nVA-API: {va_api} · AppSink: {} · Audio: {audio}\n{}: {missing}",
            ok_missing(diagnostics.webrtcbin),
            ok_missing(diagnostics.ice_ok),
            ok_missing(diagnostics.dtls_ok),
            ok_missing(diagnostics.sctp_ok),
            tr("H264 parse", "H264 parse", "H264 parse"),
            ok_missing(diagnostics.h264parse),
            tr("RTP H264", "RTP H264", "RTP H264"),
            ok_missing(diagnostics.rtph264depay),
            tr("RTP Opus", "RTP Opus", "RTP Opus"),
            ok_missing(diagnostics.rtpopusdepay),
            ok_missing(diagnostics.opusdec),
            tr("Decodificadores", "Decoders", "Decodificadores"),
            tr("Activo", "Active", "Ativo"),
            ok_missing(diagnostics.appsink),
            tr("Faltan paquetes", "Missing packages", "Faltam pacotes"),
        );
        self.diagnostics_label.set_label(&text);
    }

    fn render_decoder(&self) {
        let plugins = self.plugins.borrow();
        let expected = plugins
            .as_ref()
            .and_then(|diagnostics| diagnostics.video_decoder.clone());
        let active = self.active_decoder.borrow().clone();
        self.decoder_label
            .set_label(&decoder_text(active.or(expected).as_deref()));
    }

    fn refresh_dynamic_texts(&self) {
        self.render_gamepads();
        self.render_microphones(&self.chosen_microphone());
        self.render_shortcut();
        self.render_dictation();
        self.render_ram();
        self.render_diagnostics();
        self.render_decoder();
        self.render_ping_results();
        self.update_ping_controls();
        let draft = self.current_draft();
        if self.locale_error.is_visible() {
            if let Err(message) = validate_site_locale(&draft.site_locale) {
                self.locale_error.set_label(message);
            }
        }
        if self.custom_ip_error.is_visible() {
            if let Err(message) = validate_custom_ip(draft.bypass_country, &draft.custom_bypass_ip)
            {
                self.custom_ip_error.set_label(message);
            }
        }
    }

    fn refresh_labels(&self) {
        // Relabelling the region list is not a choice made by the user.
        let touched = self.preferred_touched.get();
        for refresher in &self.refreshers {
            refresher();
        }
        self.preferred_touched.set(touched);
        self.refresh_dynamic_texts();
    }
}

fn wire_handlers(inner: &Rc<SettingsInner>) {
    for (index, button) in inner.nav_buttons.iter().enumerate() {
        let weak = Rc::downgrade(inner);
        button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.set_category(SETTINGS_CATEGORIES[index]);
            }
        });
    }
    {
        let weak = Rc::downgrade(inner);
        inner.preferred_dd.connect_selected_notify(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.preferred_touched.set(true);
            }
        });
    }
    {
        let weak = Rc::downgrade(inner);
        inner.bypass_dd.connect_selected_notify(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.sync_custom_ip_state();
            }
        });
    }
    {
        let weak = Rc::downgrade(inner);
        inner.ping_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                let action = if inner.ping_running.get() {
                    SettingsAction::CancelPing
                } else {
                    SettingsAction::Ping
                };
                (inner.on_action)(action);
            }
        });
    }
    {
        let weak = Rc::downgrade(inner);
        inner.use_fastest_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.apply_fastest_region();
            }
        });
    }
    {
        let weak = Rc::downgrade(inner);
        inner.save_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.save();
            }
        });
    }
    {
        let weak = Rc::downgrade(inner);
        inner.shortcut_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.want_shortcut(!inner.shortcut_wanted.get());
            }
        });
        let focus = EventControllerFocus::new();
        let weak = Rc::downgrade(inner);
        focus.connect_leave(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.want_shortcut(false);
            }
        });
        inner.shortcut_button.add_controller(focus);
    }
    {
        let weak = Rc::downgrade(inner);
        inner.dictation_dd.connect_selected_notify(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.stop_dictation();
            }
        });
        let weak = Rc::downgrade(inner);
        inner.dictation_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.press_dictation();
            }
        });
        let weak = Rc::downgrade(inner);
        inner.remove_dictation_button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                // It is about to hide.
                inner.dictation_button.grab_focus();
                speech::remove_model();
                inner.stop_dictation();
            }
        });
    }
    let simple_buttons = [
        (&inner.rescan_button, SettingsAction::RescanGamepads),
        (&inner.refresh_ram_button, SettingsAction::RefreshMemory),
        (&inner.open_log_button, SettingsAction::OpenLog),
        (&inner.copy_log_button, SettingsAction::CopyLog),
        (&inner.cancel_button, SettingsAction::Cancel),
        (&inner.header_close_button, SettingsAction::Close),
    ];
    for (button, action) in simple_buttons {
        let weak = Rc::downgrade(inner);
        button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                (inner.on_action)(action.clone());
            }
        });
    }
}

fn build_settings_inner(
    config: &AppConfig,
    on_action: Rc<dyn Fn(SettingsAction)>,
) -> Rc<SettingsInner> {
    let mut refreshers: Vec<Refresher> = Vec::new();

    let root = GtkBox::new(Orientation::Vertical, 0);
    root.add_css_class("scrim");
    root.set_halign(Align::Fill);
    root.set_valign(Align::Fill);
    root.set_hexpand(true);
    root.set_vexpand(true);

    let modal = GtkBox::new(Orientation::Vertical, 0);
    modal.add_css_class("sheet");
    modal.set_halign(Align::Fill);
    modal.set_valign(Align::Fill);

    let header = GtkBox::new(Orientation::Horizontal, 12);
    header.add_css_class("sheet-header");
    let title = make_label("", "sheet-title");
    title.set_valign(Align::Center);
    title.set_hexpand(true);
    bind_label(&mut refreshers, &title, || {
        tr("Ajustes", "Settings", "Ajustes")
    });
    let header_close_button = Button::new();
    header_close_button.set_child(Some(&Icon::new(icons::DISMISS, 18)));
    header_close_button.add_css_class("icon");
    header_close_button.set_valign(Align::Center);
    bind_button_tooltip(&mut refreshers, &header_close_button, || {
        tr("Cerrar (Esc)", "Close (Esc)", "Fechar (Esc)")
    });
    header.append(&title);
    header.append(&header_close_button);

    let sidebar = GtkBox::new(Orientation::Vertical, 4);
    sidebar.add_css_class("sheet-side");
    sidebar.set_vexpand(true);
    let mut nav_buttons = Vec::with_capacity(SETTINGS_CATEGORIES.len());
    for category in SETTINGS_CATEGORIES {
        let button = Button::with_label("");
        layout::align_button_label(&button);
        button.add_css_class("settings-tab");
        button.set_halign(Align::Fill);
        bind_button_label(&mut refreshers, &button, move || category_label(category));
        sidebar.append(&button);
        nav_buttons.push(button);
    }

    let stack = Stack::new();
    stack.set_hexpand(true);
    stack.set_vexpand(true);
    stack.set_vhomogeneous(false);
    stack.set_hhomogeneous(false);

    // General
    let general_page = GtkBox::new(Orientation::Vertical, 12);
    general_page.set_hexpand(true);
    let general_section = make_section(&mut refreshers, None);
    let language_dd = make_dropdown(&mut refreshers, language_labels);
    make_field(
        &general_section,
        &mut refreshers,
        || tr("Idioma", "Language", "Idioma"),
        &language_dd,
    );
    let locale_entry = Entry::new();
    locale_entry.set_placeholder_text(Some("es-ES"));
    let locale_error = make_label("", "problem");
    locale_error.set_wrap(true);
    locale_error.set_visible(false);
    let locale_col = GtkBox::new(Orientation::Vertical, 4);
    locale_col.set_hexpand(true);
    locale_col.append(&locale_entry);
    locale_col.append(&locale_error);
    make_field(
        &general_section,
        &mut refreshers,
        || {
            tr(
                "Idioma de los juegos",
                "Language of the games",
                "Idioma dos jogos",
            )
        },
        &locale_col,
    );
    append_hint(&general_section, &mut refreshers, || {
        tr(
            "Con su región, por ejemplo es-ES o es-MX. Se usa para el catálogo y la partida.",
            "With its region, for example en-US or en-GB. Used for the catalog and the game.",
            "Com a região, por exemplo pt-BR. Usado no catálogo e no jogo.",
        )
    });
    let fullscreen_check = make_check(
        &general_section,
        &mut refreshers,
        || {
            tr(
                "Empezar en pantalla completa",
                "Start in fullscreen",
                "Iniciar em tela cheia",
            )
        },
        config.start_fullscreen,
    );
    let typing_dd = make_dropdown(&mut refreshers, typing_labels);
    make_field(
        &general_section,
        &mut refreshers,
        || {
            tr(
                "Escribir en los juegos con",
                "Write in games with",
                "Escrever nos jogos com",
            )
        },
        &typing_dd,
    );
    append_hint(&general_section, &mut refreshers, || {
        tr(
            "Con el teclado del PC, The Box abre un cuadro cuando el juego pide un texto. Si solo juegas con el mando, deja el de Xbox. Se aplica desde la próxima partida. En Remote Play, el cuadro lo abres tú con Ctrl+Shift+T.",
            "With the computer keyboard, The Box opens a box when the game asks for a text. If you only play with a controller, keep the Xbox one. It applies from the next game on. In Remote Play you open the box, with Ctrl+Shift+T.",
            "Com o teclado do PC, o The Box abre uma caixa quando o jogo pede um texto. Se você só joga com o controle, deixe o do Xbox. Vale a partir da próxima partida. No Remote Play, você abre a caixa com Ctrl+Shift+T.",
        )
    });
    general_page.append(&general_section);
    stack.add_named(&general_page, Some("general"));

    // Network & region
    let network_page = GtkBox::new(Orientation::Vertical, 12);
    network_page.set_hexpand(true);
    let network_section = make_section(&mut refreshers, None);
    let bypass_dd = make_dropdown(&mut refreshers, bypass_labels);
    make_field(
        &network_section,
        &mut refreshers,
        || {
            tr(
                "Entrar como si estuviera en",
                "Connect as if I were in",
                "Entrar como se estivesse em",
            )
        },
        &bypass_dd,
    );
    let custom_ip_entry = Entry::new();
    custom_ip_entry.set_placeholder_text(Some("203.0.113.7"));
    let custom_ip_error = make_label("", "problem");
    custom_ip_error.set_wrap(true);
    custom_ip_error.set_visible(false);
    let custom_ip_col = GtkBox::new(Orientation::Vertical, 4);
    custom_ip_col.set_hexpand(true);
    custom_ip_entry.set_hexpand(true);
    custom_ip_col.append(&custom_ip_entry);
    custom_ip_col.append(&custom_ip_error);
    let custom_ip_row = make_field(
        &network_section,
        &mut refreshers,
        || tr("Dirección IP", "IP address", "Endereço IP"),
        &custom_ip_col,
    );
    let preferred_dd = make_dropdown(&mut refreshers, region_labels);
    make_field(
        &network_section,
        &mut refreshers,
        || tr("Servidor", "Server", "Servidor"),
        &preferred_dd,
    );
    let prefer_ipv6_check = make_check(
        &network_section,
        &mut refreshers,
        || {
            tr(
                "Preferir IPv6 en Cloud Gaming",
                "Prefer IPv6 for Cloud Gaming",
                "Preferir IPv6 no Cloud Gaming",
            )
        },
        config.prefer_ipv6,
    );
    let remote_play_prefer_ipv6_check = make_check(
        &network_section,
        &mut refreshers,
        || {
            tr(
                "Preferir IPv6 en Remote Play",
                "Prefer IPv6 for Remote Play",
                "Preferir IPv6 no Remote Play",
            )
        },
        config.remote_play_prefer_ipv6,
    );
    append_hint(&network_section, &mut refreshers, || {
        tr(
            "Se aplica en la próxima partida.",
            "Applies to the next game.",
            "Vale para a próxima partida.",
        )
    });
    network_page.append(&network_section);

    let ping_section = make_section(
        &mut refreshers,
        Some(|| {
            tr(
                "¿Qué servidor te queda más cerca?",
                "Which server is closest to you?",
                "Qual servidor está mais perto?",
            )
        }),
    );
    let ping_actions = GtkBox::new(Orientation::Horizontal, 8);
    let ping_button = Button::new();
    ping_button.add_css_class("secondary");
    let use_fastest_button = make_button(&mut refreshers, "secondary", || {
        tr(
            "Usar el más rápido",
            "Use the fastest",
            "Usar o mais rápido",
        )
    });
    use_fastest_button.set_sensitive(false);
    ping_actions.append(&ping_button);
    ping_actions.append(&use_fastest_button);
    ping_section.append(&ping_actions);
    let ping_status_label = make_label("", "settings-note");
    ping_status_label.set_wrap(true);
    ping_section.append(&ping_status_label);
    let ping_results_box = GtkBox::new(Orientation::Vertical, 2);
    let ping_scroll = ScrolledWindow::new();
    ping_scroll.set_policy(PolicyType::Never, PolicyType::Never);
    ping_scroll.set_child(Some(&ping_results_box));
    ping_section.append(&ping_scroll);
    network_page.append(&ping_section);
    stack.add_named(&network_page, Some("network"));

    // Video & codec
    let video_page = GtkBox::new(Orientation::Vertical, 12);
    video_page.set_hexpand(true);
    let video_section = make_section(&mut refreshers, None);
    let stream_resolution_dd = make_dropdown(&mut refreshers, resolution_labels);
    make_field(
        &video_section,
        &mut refreshers,
        || {
            tr(
                "Resolución en la nube",
                "Cloud resolution",
                "Resolução na nuvem",
            )
        },
        &stream_resolution_dd,
    );
    let remote_resolution_dd = make_dropdown(&mut refreshers, resolution_labels);
    make_field(
        &video_section,
        &mut refreshers,
        || {
            tr(
                "Resolución desde tu consola",
                "Resolution from your console",
                "Resolução do seu console",
            )
        },
        &remote_resolution_dd,
    );
    let smoothness_check = make_check(
        &video_section,
        &mut refreshers,
        || tr("Fluidez extra", "Extra smoothness", "Fluidez extra"),
        smooth::is_enabled(),
    );
    append_hint(&video_section, &mut refreshers, || {
        tr(
            "Los juegos que no llegan a 60 FPS se ven a 60: el PC dibuja las imágenes que faltan. Suma entre 20 y 45 ms de retraso. Los que ya van a 60 no cambian. También con F10 mientras juegas.",
            "Games below 60 FPS look like 60: the PC draws the missing pictures. It adds 20 to 45 ms of delay. Games already at 60 do not change. Also with F10 while you play.",
            "Jogos abaixo de 60 FPS aparecem a 60: o PC desenha as imagens que faltam. Soma de 20 a 45 ms de atraso. Os que já rodam a 60 não mudam. Também com F10 durante o jogo.",
        )
    });
    let bitrate_spin = SpinButton::with_range(0.0, 50_000.0, 500.0);
    bitrate_spin.set_numeric(true);
    bitrate_spin.set_digits(0);
    make_field(
        &video_section,
        &mut refreshers,
        || {
            tr(
                "Límite de datos (kbps)",
                "Data limit (kbps)",
                "Limite de dados (kbps)",
            )
        },
        &bitrate_spin,
    );
    append_hint(&video_section, &mut refreshers, || {
        tr(
            "Con 0 lo decide Xbox. Bájalo si tu conexión va justa.",
            "With 0 Xbox decides. Lower it if your connection struggles.",
            "Com 0 o Xbox decide. Reduza se sua conexão estiver no limite.",
        )
    });
    let codec_dd = make_dropdown(&mut refreshers, codec_labels);
    make_field(
        &video_section,
        &mut refreshers,
        || tr("Prioridad", "Priority", "Prioridade"),
        &codec_dd,
    );
    let show_stats_hud_check = make_check(
        &video_section,
        &mut refreshers,
        || {
            tr(
                "Mostrar estadísticas al jugar",
                "Show statistics while playing",
                "Mostrar estatísticas ao jogar",
            )
        },
        config.show_stats_hud,
    );
    append_hint(&video_section, &mut refreshers, || {
        tr(
            "La fluidez y las estadísticas cambian al momento; lo demás, en la próxima partida.",
            "Smoothness and statistics change right away; the rest applies to the next game.",
            "A fluidez e as estatísticas mudam na hora; o resto, na próxima partida.",
        )
    });
    video_page.append(&video_section);

    let decoder_section = make_section(&mut refreshers, None);
    let decoder_label = make_label("—", "settings-value");
    decoder_label.set_wrap(true);
    decoder_label.set_selectable(true);
    make_field(
        &decoder_section,
        &mut refreshers,
        || tr("Decodificador", "Decoder", "Decodificador"),
        &decoder_label,
    );
    video_page.append(&decoder_section);
    stack.add_named(&video_page, Some("video"));

    // Gamepad
    let gamepad_page = GtkBox::new(Orientation::Vertical, 12);
    gamepad_page.set_hexpand(true);
    let gamepad_section = make_section(&mut refreshers, None);
    let gamepads_label = make_label("", "settings-value");
    gamepads_label.set_wrap(true);
    gamepads_label.set_selectable(true);
    make_field(
        &gamepad_section,
        &mut refreshers,
        || tr("Conectados", "Connected", "Conectados"),
        &gamepads_label,
    );
    let rescan_button = make_button(&mut refreshers, "secondary", || {
        tr(
            "Buscar mandos",
            "Look for controllers",
            "Procurar controles",
        )
    });
    rescan_button.set_halign(Align::Start);
    gamepad_section.append(&rescan_button);
    let enable_vibration_check = make_check(
        &gamepad_section,
        &mut refreshers,
        || tr("Vibración", "Vibration", "Vibração"),
        config.enable_vibration,
    );
    append_hint(&gamepad_section, &mut refreshers, || {
        tr(
            "Los sticks ignoran el primer 6 % del recorrido para que no se muevan solos.",
            "Sticks ignore the first 6% of travel so they do not drift.",
            "Os analógicos ignoram os primeiros 6 % do curso para não se moverem sozinhos.",
        )
    });
    gamepad_page.append(&gamepad_section);
    stack.add_named(&gamepad_page, Some("gamepad"));

    // Voice
    let voice_page = GtkBox::new(Orientation::Vertical, 12);
    voice_page.set_hexpand(true);
    let voice_section = make_section(&mut refreshers, None);
    let microphone_dd = DropDown::from_strings(&[]);
    make_field(
        &voice_section,
        &mut refreshers,
        || tr("Micrófono", "Microphone", "Microfone"),
        &microphone_dd,
    );
    let microphone_cleanup_check = make_check(
        &voice_section,
        &mut refreshers,
        || {
            tr(
                "Quitar el eco y el ruido",
                "Remove echo and noise",
                "Remover eco e ruído",
            )
        },
        config.microphone_cleanup,
    );
    let enhance_call_audio_check = make_check(
        &voice_section,
        &mut refreshers,
        || {
            tr(
                "Mejorar el sonido en modo llamada",
                "Improve the sound in call mode",
                "Melhorar o som no modo de chamada",
            )
        },
        config.enhance_call_audio,
    );
    append_hint(&voice_section, &mut refreshers, || {
        tr(
            "Los auriculares Bluetooth pasan a modo llamada al usar su micrófono, y suenan en mono y con menos calidad. Esto realza las voces y los pasos y sube los sonidos flojos.",
            "Bluetooth headphones switch to call mode while their microphone is used, with mono sound and less quality. This brings out voices and footsteps and raises quiet sounds.",
            "Os fones Bluetooth passam ao modo de chamada quando o microfone deles é usado, com som mono e menos qualidade. Isto realça vozes e passos e aumenta os sons baixos.",
        )
    });
    let shortcut_button = Button::new();
    shortcut_button.add_css_class("secondary");
    make_field(
        &voice_section,
        &mut refreshers,
        || {
            tr(
                "Tecla para abrir y cerrar el micrófono",
                "Key that turns the microphone on and off",
                "Tecla para ligar e desligar o microfone",
            )
        },
        &shortcut_button,
    );
    append_hint(&voice_section, &mut refreshers, || {
        tr(
            "El micrófono empieza cerrado en cada partida. Ábrelo desde la barra del juego o con esta tecla.",
            "The microphone starts off in every game. Turn it on from the bar of the game or with this key.",
            "O microfone começa desligado em cada partida. Ligue-o na barra do jogo ou com esta tecla.",
        )
    });
    voice_page.append(&voice_section);

    let dictation_section = make_section(
        &mut refreshers,
        Some(|| tr("Dictado", "Dictation", "Ditado")),
    );
    let dictation_dd = make_dropdown(&mut refreshers, dictation_engine_labels);
    make_field(
        &dictation_section,
        &mut refreshers,
        || tr("Dictar con", "Dictate with", "Ditar com"),
        &dictation_dd,
    );
    append_hint(&dictation_section, &mut refreshers, || {
        tr(
            "Para hablar en vez de escribir cuando un juego te pide un texto. Superwhisper es un programa aparte.",
            "To talk instead of typing when a game asks you for a text. Superwhisper is a separate program.",
            "Para falar em vez de digitar quando um jogo pede um texto. O Superwhisper é um programa à parte.",
        )
    });
    let dictation_rows = GtkBox::new(Orientation::Vertical, 0);
    let dictation_language_dd = make_dropdown(&mut refreshers, dictation_language_labels);
    make_field(
        &dictation_rows,
        &mut refreshers,
        || {
            tr(
                "Idioma en el que hablas",
                "Language you speak",
                "Idioma em que você fala",
            )
        },
        &dictation_language_dd,
    );
    let dictation_actions = GtkBox::new(Orientation::Horizontal, 8);
    let remove_dictation_button = make_button(&mut refreshers, "secondary", || {
        tr("Borrar", "Delete", "Excluir")
    });
    let dictation_button = Button::new();
    dictation_button.add_css_class("secondary");
    dictation_actions.append(&remove_dictation_button);
    dictation_actions.append(&dictation_button);
    make_field(
        &dictation_rows,
        &mut refreshers,
        || {
            tr(
                "Dictado de The Box",
                "The Box dictation",
                "Ditado do The Box",
            )
        },
        &dictation_actions,
    );
    let dictation_note = make_label("", "settings-note");
    dictation_note.set_wrap(true);
    dictation_rows.append(&dictation_note);
    dictation_section.append(&dictation_rows);
    voice_page.append(&dictation_section);
    stack.add_named(&voice_page, Some("voice"));

    // System & diagnostics
    let system_page = GtkBox::new(Orientation::Vertical, 12);
    system_page.set_hexpand(true);
    let system_section = make_section(&mut refreshers, None);
    let prevent_sleep_check = make_check(
        &system_section,
        &mut refreshers,
        || {
            tr(
                "No apagar la pantalla mientras juego",
                "Keep the screen on while playing",
                "Manter a tela ligada enquanto jogo",
            )
        },
        config.prevent_sleep,
    );
    let priority_dd = make_dropdown(&mut refreshers, priority_labels);
    make_field(
        &system_section,
        &mut refreshers,
        || {
            tr(
                "Prioridad en el sistema",
                "System priority",
                "Prioridade no sistema",
            )
        },
        &priority_dd,
    );
    append_hint(&system_section, &mut refreshers, || {
        tr(
            "Da más procesador a The Box cuando el PC está ocupado con otras cosas.",
            "Gives The Box more of the processor while the PC is busy with other things.",
            "Dá mais processador ao The Box quando o PC está ocupado com outras coisas.",
        )
    });
    let ram_label = make_label("—", "settings-value");
    ram_label.set_selectable(true);
    make_field(
        &system_section,
        &mut refreshers,
        || tr("Memoria en uso", "Memory in use", "Memória em uso"),
        &ram_label,
    );
    let refresh_ram_button = make_button(&mut refreshers, "secondary", || {
        tr("Volver a medir", "Measure again", "Medir de novo")
    });
    refresh_ram_button.set_halign(Align::Start);
    system_section.append(&refresh_ram_button);
    system_page.append(&system_section);

    let diagnostics_section = make_section(
        &mut refreshers,
        Some(|| tr("Diagnóstico", "Diagnostics", "Diagnóstico")),
    );
    let diagnostics_label = make_label("—", "log");
    diagnostics_label.set_wrap(true);
    diagnostics_label.set_selectable(true);
    diagnostics_section.append(&diagnostics_label);
    let diagnostics_actions = GtkBox::new(Orientation::Horizontal, 8);
    let open_log_button = make_button(&mut refreshers, "secondary", || {
        tr("Abrir registro", "Open log", "Abrir registro")
    });
    let copy_log_button = make_button(&mut refreshers, "secondary", || {
        tr("Copiar registro", "Copy log", "Copiar registro")
    });
    diagnostics_actions.append(&open_log_button);
    diagnostics_actions.append(&copy_log_button);
    diagnostics_section.append(&diagnostics_actions);
    system_page.append(&diagnostics_section);
    stack.add_named(&system_page, Some("system"));

    stack.set_visible_child_name("general");

    let body_box = GtkBox::new(Orientation::Vertical, 0);
    body_box.add_css_class("sheet-body");
    body_box.set_hexpand(true);
    body_box.set_vexpand(true);
    body_box.append(&stack);
    let body_scroll = ScrolledWindow::new();
    body_scroll.set_policy(PolicyType::Never, PolicyType::Automatic);
    body_scroll.set_hexpand(true);
    body_scroll.set_vexpand(true);
    body_scroll.set_child(Some(&body_box));

    let content = GtkBox::new(Orientation::Horizontal, 0);
    content.set_hexpand(true);
    content.set_vexpand(true);
    content.append(&sidebar);
    content.append(&body_scroll);

    let footer = GtkBox::new(Orientation::Horizontal, 10);
    footer.add_css_class("sheet-footer");
    let error_label = make_label("", "problem");
    error_label.set_wrap(true);
    error_label.set_selectable(true);
    error_label.set_hexpand(true);
    error_label.set_valign(Align::Center);
    error_label.set_visible(false);
    let cancel_button = make_button(&mut refreshers, "secondary", || {
        tr("Cancelar", "Cancel", "Cancelar")
    });
    let save_button = make_button(&mut refreshers, "primary", || {
        tr("Guardar", "Save", "Salvar")
    });
    // Keeps both buttons on the right while there is no error to show.
    cancel_button.set_hexpand(true);
    cancel_button.set_halign(Align::End);
    footer.append(&error_label);
    footer.append(&cancel_button);
    footer.append(&save_button);

    modal.append(&header);
    modal.append(&content);
    modal.append(&footer);

    let clamp = layout::clamp_box(&modal, 860, Some(580));
    clamp.set_hexpand(true);
    clamp.set_vexpand(true);
    root.append(&clamp);

    Rc::new_cyclic(|weak: &Weak<SettingsInner>| SettingsInner {
        on_action,
        root,
        stack,
        body_scroll,
        nav_buttons,
        active_category: RefCell::new(SettingsCategory::General),
        base_config: RefCell::new(config.clone()),
        baseline: RefCell::new(SettingsDraft::from_config(config)),
        discard_warned_draft: RefCell::new(None),
        refreshers,
        header_close_button,
        language_dd,
        locale_entry,
        locale_error,
        fullscreen_check,
        bypass_dd,
        custom_ip_row,
        custom_ip_entry,
        custom_ip_error,
        preferred_dd,
        unknown_preferred_region: RefCell::new(None),
        preferred_touched: Cell::new(false),
        prefer_ipv6_check,
        remote_play_prefer_ipv6_check,
        ping_button,
        use_fastest_button,
        ping_status_label,
        ping_results_box,
        ping_running: Cell::new(false),
        ping_results: RefCell::new(Vec::new()),
        offered_regions: RefCell::default(),
        stream_resolution_dd,
        remote_resolution_dd,
        smoothness_check,
        bitrate_spin,
        codec_dd,
        show_stats_hud_check,
        decoder_label,
        active_decoder: RefCell::new(None),
        plugins: RefCell::new(None),
        gamepads_label,
        gamepads: RefCell::new(Vec::new()),
        rescan_button,
        enable_vibration_check,
        typing_dd,
        microphone_dd,
        microphone_ids: RefCell::new(Vec::new()),
        microphones: RefCell::new(Vec::new()),
        microphone_cleanup_check,
        enhance_call_audio_check,
        shortcut_button,
        shortcut: Cell::new(Shortcut::microphone(&config.microphone_shortcut)),
        shortcut_wanted: Cell::new(false),
        dictation_dd,
        dictation_language_dd,
        dictation_rows,
        dictation_button,
        remove_dictation_button,
        dictation_note,
        dictation: Dictation::new({
            let weak = weak.clone();
            move |news| {
                if let Some(inner) = weak.upgrade() {
                    inner.hear(news);
                }
            }
        }),
        dictation_result: RefCell::new(None),
        prevent_sleep_check,
        priority_dd,
        ram_label,
        ram_state: RefCell::new(RamState::Empty),
        refresh_ram_button,
        diagnostics_label,
        open_log_button,
        copy_log_button,
        error_label,
        cancel_button,
        save_button,
    })
}

/// Categorized F9 Settings modal widget.
pub struct SettingsView {
    inner: Rc<SettingsInner>,
}

impl SettingsView {
    #[cfg(feature = "preview")]
    pub fn show_category(&self, index: usize) {
        self.inner.set_category(SETTINGS_CATEGORIES[index]);
    }

    pub fn new(config: &AppConfig, on_action: Rc<dyn Fn(SettingsAction)>) -> Self {
        let inner = build_settings_inner(config, on_action);
        wire_handlers(&inner);
        inner.load_config(config);
        inner.set_category(SettingsCategory::General);
        inner.refresh_labels();
        Self { inner }
    }

    pub fn root(&self) -> &GtkBox {
        &self.inner.root
    }

    pub fn load_config(&self, config: &AppConfig) {
        self.inner.load_config(config);
    }

    /// `true` when closing may proceed; otherwise a warning is now showing.
    pub fn confirm_discard(&self) -> bool {
        self.inner.confirm_discard()
    }

    pub fn set_gamepads(&self, names: &[String]) {
        *self.inner.gamepads.borrow_mut() = names.to_vec();
        self.inner.render_gamepads();
    }

    /// Whether the keys belong to the shortcut being chosen.
    pub fn wants_shortcut(&self) -> bool {
        self.inner.shortcut_wanted.get()
    }

    pub fn take_shortcut(&self, pressed: Shortcut) {
        self.inner.take_shortcut(pressed);
    }

    pub fn set_microphones(&self, list: Vec<MicrophoneInfo>) {
        let chosen = self.inner.chosen_microphone();
        *self.inner.microphones.borrow_mut() = list;
        self.inner.render_microphones(&chosen);
    }

    /// The model of the dictation changed.
    pub fn refresh_dictation(&self) {
        self.inner.render_dictation();
    }

    pub fn stop_dictation(&self) {
        self.inner.stop_dictation();
    }

    pub fn set_memory_snapshot(&self, snapshot: &MemorySnapshot) {
        *self.inner.ram_state.borrow_mut() = RamState::Snapshot(snapshot.clone());
        self.inner.render_ram();
    }

    pub fn set_plugins(&self, diagnostics: &PluginDiagnostics) {
        *self.inner.plugins.borrow_mut() = Some(diagnostics.clone());
        self.inner.render_diagnostics();
        self.inner.render_decoder();
    }

    pub fn set_active_decoder(&self, decoder: Option<&str>) {
        *self.inner.active_decoder.borrow_mut() = decoder.map(str::to_string);
        self.inner.render_decoder();
    }

    pub fn set_ping_running(&self, running: bool) {
        self.inner.ping_running.set(running);
        self.inner.render_ping_results();
        self.inner.update_ping_controls();
    }

    /// `offered` are the regions Xbox lets this account play in.
    pub fn set_ping_results(&self, results: &[RegionPingResult], offered: Vec<String>) {
        let mut results = results.to_vec();
        // The ones this account cannot use go last, each group by its time.
        results.sort_by_key(|result| !region_is_offered(&result.id, &offered));
        self.inner.offered_regions.replace(offered);
        self.inner.ping_results.replace(results);
        self.inner.render_ping_results();
        self.inner.update_ping_controls();
    }

    pub fn set_error(&self, message: &str) {
        self.inner.set_error(message);
    }

    /// Moves to the next (1) or previous (-1) category.
    pub fn step_category(&self, step: i32) {
        let active = *self.inner.active_category.borrow();
        let index = SETTINGS_CATEGORIES
            .iter()
            .position(|category| *category == active)
            .unwrap_or(0) as i32;
        let next = (index + step).clamp(0, SETTINGS_CATEGORIES.len() as i32 - 1);
        self.inner.set_category(SETTINGS_CATEGORIES[next as usize]);
        self.focus_initial();
    }

    pub fn scroll_area(&self) -> &ScrolledWindow {
        &self.inner.body_scroll
    }

    pub fn focus_initial(&self) {
        // The sidebar is always on screen, unlike the fields of each page.
        let active = *self.inner.active_category.borrow();
        if let Some((button, _)) = self
            .inner
            .nav_buttons
            .iter()
            .zip(SETTINGS_CATEGORIES)
            .find(|(_, category)| *category == active)
        {
            let _ = button.grab_focus();
        }
    }

    pub fn refresh_labels(&self) {
        self.inner.refresh_labels();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{NativeMkbMode, PortalMode};

    fn base_config() -> AppConfig {
        AppConfig {
            portal_mode: PortalMode::ClassicBetterXcloud,
            stream_locale: "en-US".to_string(),
            remote_play_max_video_bitrate_kbps: Some(18_000),
            remote_play_codec_profile: Some(CodecProfile::Low),
            native_mkb_mode: NativeMkbMode::On,
            block_telemetry: false,
            auto_update_bx: false,
            low_latency_flags: false,
            ..AppConfig::default()
        }
    }

    fn ping(id: &str, latency_ms: Option<u32>) -> RegionPingResult {
        RegionPingResult {
            id: id.to_string(),
            short_code: id.to_ascii_lowercase(),
            display_name: id.to_string(),
            flag: String::new(),
            continent: String::new(),
            probe_host: String::new(),
            latency_ms,
        }
    }

    #[test]
    fn invalid_fields_point_to_their_category() {
        assert_eq!(category_for_field("site_locale"), SettingsCategory::General);
        assert_eq!(
            category_for_field("custom_bypass_ip"),
            SettingsCategory::Network
        );
    }

    #[test]
    fn discarding_changes_needs_one_warning() {
        let first = SettingsDraft::from_config(&base_config());
        assert!(discard_decision(false, None, &first));
        assert!(!discard_decision(true, None, &first));
        assert!(discard_decision(true, Some(&first), &first));
    }

    #[test]
    fn editing_after_the_warning_needs_a_new_warning() {
        let warned = SettingsDraft::from_config(&base_config());
        let mut edited = warned.clone();
        edited.show_stats_hud = !edited.show_stats_hud;
        assert!(!discard_decision(true, Some(&warned), &edited));
        assert!(discard_decision(true, Some(&edited), &edited));
    }

    #[test]
    fn apply_form_preserves_untouched_fields() {
        let base = base_config();
        let mut draft = SettingsDraft::from_config(&base);
        draft.ui_language = Language::English;
        draft.site_locale = " pt-BR ".to_string();
        draft.start_fullscreen = true;
        draft.bypass_country = BypassCountry::Custom;
        draft.custom_bypass_ip = " 203.0.113.7 ".to_string();
        draft.preferred_region = "EastUS".to_string();
        draft.prefer_ipv6 = true;
        draft.remote_play_prefer_ipv6 = true;
        draft.stream_resolution = StreamResolution::P720;
        draft.remote_play_resolution = StreamResolution::P1080Hq;
        draft.max_video_bitrate_kbps = 12_000;
        draft.codec_profile = CodecProfile::Low;
        draft.show_stats_hud = true;
        draft.enable_vibration = false;
        draft.type_on_computer = true;
        draft.microphone_device = "usb".to_string();
        draft.microphone_cleanup = false;
        draft.enhance_call_audio = false;
        draft.microphone_shortcut = "F8".to_string();
        draft.dictation_engine = DictationEngine::TheBox;
        draft.dictation_language = DictationLanguage::Italian;
        draft.prevent_sleep = false;
        draft.process_priority = ProcessPriority::High;

        let merged = apply_form_to_config(&base, &draft).expect("valid form");

        // Untouched fields survive exactly.
        assert_eq!(merged.portal_mode, PortalMode::ClassicBetterXcloud);
        assert_eq!(merged.stream_locale, "en-US");
        assert_eq!(merged.remote_play_max_video_bitrate_kbps, Some(18_000));
        assert_eq!(merged.remote_play_codec_profile, Some(CodecProfile::Low));
        assert_eq!(merged.native_mkb_mode, NativeMkbMode::On);
        assert!(!merged.block_telemetry);
        assert!(!merged.auto_update_bx);
        assert!(!merged.low_latency_flags);

        // Exposed fields are updated and normalized.
        assert_eq!(merged.ui_language, Language::English);
        assert_eq!(merged.site_locale, "pt-BR");
        assert!(merged.start_fullscreen);
        assert_eq!(merged.bypass_country, BypassCountry::Custom);
        assert_eq!(merged.custom_bypass_ip, "203.0.113.7");
        assert_eq!(merged.preferred_region, "EastUS");
        assert!(merged.prefer_ipv6);
        assert!(merged.remote_play_prefer_ipv6);
        assert_eq!(merged.stream_resolution, StreamResolution::P720);
        assert_eq!(merged.remote_play_resolution, StreamResolution::P1080Hq);
        assert_eq!(merged.max_video_bitrate_kbps, 12_000);
        assert_eq!(merged.codec_profile, CodecProfile::Low);
        assert!(merged.show_stats_hud);
        assert!(!merged.enable_vibration);
        assert!(merged.type_on_computer);
        assert_eq!(merged.microphone_device, "usb");
        assert!(!merged.microphone_cleanup);
        assert!(!merged.enhance_call_audio);
        assert_eq!(merged.microphone_shortcut, "F8");
        assert_eq!(merged.dictation_engine, DictationEngine::TheBox);
        assert_eq!(merged.dictation_language, DictationLanguage::Italian);
        assert!(!merged.prevent_sleep);
        assert_eq!(merged.process_priority, ProcessPriority::High);
    }

    #[test]
    fn the_dictation_only_changes_when_another_is_chosen() {
        for saved in [
            DictationEngine::Auto,
            DictationEngine::Superwhisper,
            DictationEngine::TheBox,
        ] {
            let row = dictation_engine_to_index(saved);
            assert_eq!(dictation_engine_from_index(row, saved), saved);
            let other = dictation_engine_from_index(1 - row, saved);
            assert_eq!(dictation_engine_to_index(other), 1 - row);
        }
        for language in DICTATION_LANGUAGES {
            let row = dictation_language_to_index(language);
            assert_eq!(dictation_language_from_index(row), language);
        }
    }

    #[test]
    fn an_unplugged_microphone_stays_chosen() {
        let found = [MicrophoneInfo {
            id: "webcam".to_string(),
            name: "Webcam".to_string(),
        }];
        let ids = |chosen: &str| -> Vec<String> {
            let choices = microphone_choices(chosen, &found);
            choices.into_iter().map(|choice| choice.id).collect()
        };
        assert_eq!(ids(""), ["", "webcam"]);
        assert_eq!(ids("webcam"), ["", "webcam"]);
        assert_eq!(ids("headset"), ["", "webcam", "headset"]);
    }

    #[test]
    fn invalid_locale_is_rejected() {
        assert!(validate_site_locale("x").is_err());
        assert!(validate_site_locale("bad locale").is_err());
        assert!(validate_site_locale(&"a".repeat(17)).is_err());
        assert!(validate_site_locale("").is_err());
        assert_eq!(validate_site_locale(" es-ES ").unwrap(), "es-ES");

        let base = base_config();
        let mut draft = SettingsDraft::from_config(&base);
        draft.site_locale = "bad locale".to_string();
        let error = apply_form_to_config(&base, &draft).unwrap_err();
        assert_eq!(error.field, "site_locale");
    }

    #[test]
    fn custom_ip_is_validated_only_for_custom_country() {
        assert!(validate_custom_ip(BypassCountry::Custom, "not-an-ip").is_err());
        assert_eq!(
            validate_custom_ip(BypassCountry::Custom, " 10.20.30.40 ").unwrap(),
            "10.20.30.40"
        );
        assert!(validate_custom_ip(BypassCountry::Custom, "::1")
            .unwrap()
            .contains("::1"));
        assert_eq!(
            validate_custom_ip(BypassCountry::Us, "not-an-ip").unwrap(),
            "not-an-ip"
        );

        let base = base_config();
        let mut draft = SettingsDraft::from_config(&base);
        draft.bypass_country = BypassCountry::Us;
        draft.custom_bypass_ip = "not-an-ip".to_string();
        assert!(apply_form_to_config(&base, &draft).is_ok());

        draft.bypass_country = BypassCountry::Custom;
        let error = apply_form_to_config(&base, &draft).unwrap_err();
        assert_eq!(error.field, "custom_bypass_ip");
    }

    #[test]
    fn fastest_region_ignores_missing_and_unreachable_results() {
        assert_eq!(fastest_region_id(&[], &[]), None);
        let all_failed = vec![ping("EastUS", None), ping("BrazilSouth", None)];
        assert_eq!(fastest_region_id(&all_failed, &[]), None);

        let results = vec![
            ping("BrazilSouth", None),
            ping("EastUS", Some(84)),
            ping("WestEurope", Some(32)),
            ping("JapanEast", Some(140)),
        ];
        assert_eq!(
            fastest_region_id(&results, &[]).as_deref(),
            Some("WestEurope")
        );
        let fastest = |offered: &[&str]| {
            let offered: Vec<String> = offered.iter().map(|name| name.to_string()).collect();
            fastest_region_id(&results, &offered)
        };
        // Only among what Xbox offers, unless it uses names unknown here.
        assert_ne!(fastest(&["eastus", "uksouth"]), fastest(&[]));
        assert_eq!(fastest(&["Somewhere"]), fastest(&[]));

        let only_one_ok = vec![
            ping("EastUS", None),
            ping("UKSouth", Some(55)),
            ping("KoreaCentral", None),
        ];
        assert_eq!(
            fastest_region_id(&only_one_ok, &[]).as_deref(),
            Some("UKSouth")
        );
    }

    #[test]
    fn decoders_are_named_by_who_does_the_work() {
        assert!(decoder_text(Some("vah264dec")).ends_with("vah264dec"));
        assert_ne!(
            decoder_text(Some("VA-API (vah264dec)"))
                .split("  ·  ")
                .next(),
            decoder_text(Some("avdec_h264")).split("  ·  ").next()
        );
        assert_eq!(decoder_text(Some(" ")), "—");
        assert_eq!(decoder_text(None), "—");
    }

    #[test]
    fn option_labels_match_option_counts() {
        assert_eq!(language_labels().len(), 4);
        assert_eq!(bypass_labels().len(), 7);
        assert_eq!(resolution_labels().len(), 4);
        assert_eq!(codec_labels().len(), 3);
        assert_eq!(priority_labels().len(), 3);
        assert_eq!(region_labels().len(), region_option_ids().len());
    }

    #[test]
    fn unknown_region_is_preserved_when_untouched() {
        let unknown = unknown_region("MarsCentral");
        assert_eq!(unknown.as_deref(), Some("MarsCentral"));
        assert_eq!(
            draft_preferred_region(unknown.as_deref(), false, 0),
            "MarsCentral"
        );
        assert_eq!(
            draft_preferred_region(unknown.as_deref(), true, 0),
            "default"
        );
        assert_eq!(unknown_region("default"), None);
        assert_eq!(unknown_region("eastus"), None);
    }
}
