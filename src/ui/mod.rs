//! GTK4 application shell for The Box.
//!
//! A single `ApplicationWindow` owns one `Rc<AppState>`; every widget handler
//! and timeout upgrades a `Weak<AppState>`, so no callback keeps the state
//! alive. Background threads leave their results in channels, and decoded video
//! in a single-slot mailbox, then wake the main loop. Nothing polls.

mod art;
mod covers;
mod dictation;
mod home;
mod hud;
mod icons;
mod layout;
mod library;
mod login;
mod pad;
mod pager;
mod player;
#[cfg(feature = "preview")]
mod preview;
mod remote;
mod settings;
mod shelf;
mod shortcut;
mod textbox;
mod theme;

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gtk4::gdk;
use gtk4::glib;
use gtk4::glib::prelude::ObjectExt as _;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, CenterBox, EventControllerKey,
    Label, MenuButton, Orientation, Overlay, Popover, PropagationPhase, Stack, StackTransitionType,
};

use art::{Backdrop, ConsoleModel, Icon, Mark, Scene};
use covers::{CoverLoader, CoverRequest, CoverResult};
use dictation::DictationChoice;
use home::{HomeCallbacks, HomeView};
use library::{LibraryView, WithdrawCover};
use login::{LoginAction, LoginView};
use pad::{PadAction, PadListener};
use player::{PlayerAction, PlayerView};
use remote::RemoteView;
use settings::{SettingsAction, SettingsView};
use shortcut::Shortcut;
use textbox::TextBox;

use crate::auth::{self, AuthCoordinator, PollResult};
use crate::catalog;
use crate::config::{AppConfig, StreamResolution};
use crate::console_text::{self, Delivery, Outcome};
use crate::gamepad::GamepadManager;
use crate::i18n::{self, tr};
use crate::media::{self, StreamController};
use crate::recents::{self, Recent};
use crate::regions::{self, RegionPingResult};
use crate::smooth;
use crate::speech;
use crate::sys_opt::{self, SleepInhibitor};
use crate::types::MemorySnapshot;
use crate::types::{
    AuthSession, CloudTitle, ConnectStage, ConsoleInfo, DeviceCodePrompt, PluginDiagnostics,
    StreamEvent, StreamFailure, StreamKind, TextRequest, VideoFrame, VoiceFailure, VoiceState,
};
use crate::voice::{self, MicrophoneInfo};
use crate::xbox_api::{TitleDetails, XboxApiClient};

const APP_ID: &str = "com.thebox.app";
const STATE_DATA_KEY: &str = "the-box-app-state";
const TOAST_DURATION_MS: u64 = 2_400;
const MAX_MESSAGES_PER_WAKE: usize = 64;
const MAX_COVERS_PER_WAKE: usize = 8;
const TEARDOWN_WAIT: Duration = Duration::from_secs(4);
const TEARDOWN_POLL: Duration = Duration::from_millis(50);
const SHUTDOWN_WAIT: Duration = Duration::from_secs(3);
/// Launching wants a token that outlives a long session.
const OFFERING_REFRESH_MARGIN_SECS: u64 = 5400;
/// Reloading the dashboard only needs tokens that are still valid.
const RELOAD_REFRESH_MARGIN_SECS: u64 = 120;
/// Stands for the id of a question when it is the player who wants to write.
const CONSOLE_TEXT_ID: &str = "the-box-console";
const ESC_CONFIRM_WINDOW_MS: u64 = 2400;
/// How much the artwork darkens behind the connection screen.
const LAUNCH_DIM: f32 = 0.45;

/// Pictures waiting to be drawn: the newest one, or two when each has a turn.
type FrameSlot = Arc<Mutex<VecDeque<VideoFrame>>>;

static WAKE_PENDING: AtomicBool = AtomicBool::new(false);

thread_local! {
    static UI_STATE: RefCell<Weak<AppState>> = const { RefCell::new(Weak::new()) };
}

/// Runs `AppState::drain` soon on the GTK thread. Callable from any thread;
/// calls made before it runs collapse into one.
fn wake_ui() {
    if WAKE_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    glib::idle_add_full(glib::Priority::DEFAULT, || {
        // Cleared first, so anything sent from here on wakes again.
        WAKE_PENDING.swap(false, Ordering::AcqRel);
        if let Some(state) = UI_STATE.with(|state| state.borrow().upgrade()) {
            state.drain();
        }
        glib::ControlFlow::Break
    });
}

/// Channel to the GTK thread that wakes it after every message.
#[derive(Clone)]
struct UiSender {
    tx: Sender<UiMessage>,
}

impl UiSender {
    fn send(&self, message: UiMessage) {
        if self.tx.send(message).is_ok() {
            wake_ui();
        }
    }
}

#[derive(Clone)]
struct ActiveTarget {
    kind: StreamKind,
    target_id: String,
    display_name: String,
}

enum UiMessage {
    LoginRestore {
        generation: u64,
        result: Result<Option<AuthSession>, String>,
    },
    DevicePrompt {
        generation: u64,
        result: Result<DeviceCodePrompt, String>,
    },
    DeviceAuthorized {
        generation: u64,
        result: Result<AuthSession, String>,
    },
    DeviceExpired {
        generation: u64,
    },
    DevicePollFailed {
        generation: u64,
        message: String,
    },
    SessionRefreshed {
        generation: u64,
        result: Result<Option<AuthSession>, String>,
    },
    OfferingRefreshForLaunch {
        stream_gen: u64,
        target: ActiveTarget,
        result: Result<Option<AuthSession>, String>,
    },
    Plugins {
        generation: u64,
        diagnostics: PluginDiagnostics,
        gamepads: Vec<String>,
    },
    Consoles {
        generation: u64,
        result: Result<Vec<ConsoleInfo>, String>,
    },
    /// Enough games to start with, while the rest arrive.
    FirstTitles {
        generation: u64,
        titles: Vec<CloudTitle>,
    },
    CloudTitles {
        generation: u64,
        result: Result<(Vec<CloudTitle>, Option<String>), String>,
    },
    TitleDetails {
        product_id: String,
        details: Option<TitleDetails>,
    },
    StreamEvent {
        generation: u64,
        event: StreamEvent,
    },
    PingResults {
        generation: u64,
        results: Vec<RegionPingResult>,
    },
    GamepadsRescanned {
        names: Vec<String>,
    },
    Microphones(Vec<MicrophoneInfo>),
    /// How sending a text to the console went. It comes back if it did not.
    ConsoleText {
        stream_gen: u64,
        text: String,
        delivery: Delivery,
    },
    /// The model of the dictation is on its way, here or gone.
    DictationModel,
    MemoryMeasured {
        snapshot: MemorySnapshot,
    },
    Pad(PadAction),
}

/// Keycodes of shortcuts currently held, so keyboard auto-repeat is consumed.
#[derive(Default)]
struct ShortcutRepeatGuard {
    held: HashSet<u32>,
}

impl ShortcutRepeatGuard {
    /// Returns `false` when the key is already held.
    fn on_press(&mut self, keycode: u32) -> bool {
        self.held.insert(keycode)
    }

    fn on_release(&mut self, keycode: u32) {
        self.held.remove(&keycode);
    }

    fn clear(&mut self) {
        self.held.clear();
    }
}

struct AppState {
    window: ApplicationWindow,
    main_stack: Stack,
    main_box: GtkBox,
    topbar: CenterBox,
    brand_label: Label,
    compact: Cell<bool>,
    compact_scheduled: Cell<bool>,
    home_tab: Button,
    library_tab: Button,
    consoles_tab: Button,
    search_button: Button,
    settings_button: Button,
    clock_label: Label,
    clock_timer: RefCell<Option<glib::SourceId>>,
    account_popover: Popover,
    account_button: MenuButton,
    account_initial: Label,
    popover_gamertag: Label,
    popover_region: Label,
    reload_account_button: Button,
    logout_popover_button: Button,
    missing_banner: Label,
    toast_label: Label,
    toast_timer: RefCell<Option<glib::SourceId>>,

    backdrop: Backdrop,
    login_view: LoginView,
    home_view: HomeView,
    library_view: LibraryView,
    remote_view: RemoteView,
    player_view: PlayerView,
    settings_view: SettingsView,
    settings_root: GtkBox,
    text_box: TextBox,
    settings_open: Cell<bool>,
    pre_settings_focus: RefCell<Option<gtk4::Widget>>,

    config: RefCell<AppConfig>,
    session: RefCell<Option<AuthSession>>,
    device_prompt: RefCell<Option<DeviceCodePrompt>>,
    auth_coord: AuthCoordinator,
    gamepad: Arc<GamepadManager>,
    pad_listener: RefCell<Option<PadListener>>,
    /// The controller was used last, rather than the mouse.
    pad_mode: Cell<bool>,
    /// The bar of the game was opened with the controller.
    pad_menu: Cell<bool>,
    pad_menu_taught: Cell<bool>,
    pad_used: Cell<Option<Instant>>,
    pad_pointer: Cell<Option<(f64, f64)>>,
    pad_hint: Label,
    sleep_inhibitor: RefCell<SleepInhibitor>,
    diagnostics: RefCell<PluginDiagnostics>,

    ui_tx: UiSender,
    ui_rx: RefCell<Receiver<UiMessage>>,
    cover_rx: RefCell<Receiver<CoverResult>>,
    cover_loader: Rc<CoverLoader>,
    cover_gen: Cell<u64>,

    dashboard_gen: Cell<u64>,
    ping_gen: Cell<u64>,
    stream_gen: Cell<u64>,
    current_page: Cell<&'static str>,
    last_dashboard_page: Cell<&'static str>,
    cloud_has_titles: Cell<bool>,
    remote_has_consoles: Cell<bool>,
    cloud_loading: Cell<bool>,
    consoles_loading: Cell<bool>,
    /// Home was opened from a game of the library, so `Esc` goes back there.
    home_from_library: Cell<bool>,
    recents: RefCell<Vec<Recent>>,
    recents_changed: Cell<bool>,
    /// Settings saved while playing wait for the end to renew the session.
    pending_session_refresh: Cell<bool>,

    active_target: RefCell<Option<ActiveTarget>>,
    /// A game chosen before the account finished signing in.
    pending_launch: RefCell<Option<(u64, ActiveTarget)>>,
    active_stream: RefCell<Option<StreamController>>,
    /// Teardown of earlier streams, which a new launch waits for briefly.
    teardown_handle: RefCell<Option<thread::JoinHandle<()>>>,
    /// Replaced per stream, so a late frame from an old one lands nowhere.
    frame_slot: RefCell<FrameSlot>,
    turn_wanted: Cell<bool>,
    /// The picture is on screen and the dashboard artwork has been released.
    live: Cell<bool>,
    dmabuf_retried: Cell<bool>,
    stream_failed_seen: Cell<bool>,
    /// First `Esc` of the pair that leaves a live stream.
    exit_armed_at: Cell<Option<Instant>>,
    shortcut_guard: RefCell<ShortcutRepeatGuard>,
}

/// Runs the GTK4 application until the user closes the window.
pub fn run_app(initial_config: AppConfig) -> i32 {
    let app = Application::builder().application_id(APP_ID).build();
    app.connect_activate(move |app| {
        if let Some(existing) = app.active_window() {
            existing.present();
            return;
        }
        let state = build_app(app, initial_config.clone());
        state.restore_session_or_idle();
        state.window.present();
        if initial_config.start_fullscreen {
            state.window.fullscreen();
        }
    });
    app.run_with_args::<&str>(&[]).into()
}

/// Opens one screen with sample data, for looking at the design.
#[cfg(feature = "preview")]
pub fn run_preview(args: Vec<String>) -> i32 {
    preview::run(args)
}

/// Tells the decoder which GPU layouts this display can show directly.
fn share_dmabuf_formats(display: &gdk::Display) {
    let formats = display.dmabuf_formats();
    let modifiers = (0..formats.n_formats())
        .map(|index| formats.format(index))
        .filter(|(fourcc, _)| *fourcc == media::NV12_FOURCC)
        .map(|(_, modifier)| modifier)
        .collect();
    media::set_nv12_modifiers(modifiers);
}

fn build_app(app: &Application, initial_config: AppConfig) -> Rc<AppState> {
    if let Some(display) = gdk::Display::default() {
        theme::install(&display);
        share_dmabuf_formats(&display);
    }
    let (tx, ui_rx) = mpsc::channel::<UiMessage>();
    let ui_tx = UiSender { tx };
    let (cover_tx, cover_rx) = mpsc::channel::<CoverResult>();
    let cover_loader = Rc::new(CoverLoader::new(cover_tx, wake_ui));
    let gamepad = Arc::new(GamepadManager::new());
    let frame_slot: FrameSlot = FrameSlot::default();

    let state: Rc<AppState> = Rc::new_cyclic(|weak: &std::rc::Weak<AppState>| {
        let on_login: Rc<dyn Fn(LoginAction)> = {
            let weak = weak.clone();
            Rc::new(move |action| {
                if let Some(state) = weak.upgrade() {
                    state.handle_login_action(action);
                }
            })
        };
        let login_view = LoginView::new(on_login);

        let backdrop = Backdrop::default();
        let with_state = |weak: &Weak<AppState>, run: fn(&Rc<AppState>)| {
            let weak = weak.clone();
            move || {
                if let Some(state) = weak.upgrade() {
                    run(&state);
                }
            }
        };
        let home_view = {
            let (play, connect, image, details) =
                (weak.clone(), weak.clone(), weak.clone(), weak.clone());
            let callbacks = HomeCallbacks {
                play: Box::new(move |title| {
                    if let Some(state) = play.upgrade() {
                        state.handle_play_title(title);
                    }
                }),
                connect: Box::new(move |console| {
                    if let Some(state) = connect.upgrade() {
                        state.handle_console(console);
                    }
                }),
                library: Box::new(with_state(weak, |state| state.show_page("cloud"))),
                reload: Box::new(with_state(weak, AppState::request_dashboard_reload)),
                image: Box::new(move |url, alternate, priority| {
                    if let Some(state) = image.upgrade() {
                        state.enqueue_cover(url, alternate, priority);
                    }
                }),
                details: Box::new(move |product_id| {
                    if let Some(state) = details.upgrade() {
                        state.load_details(product_id);
                    }
                }),
            };
            HomeView::new(backdrop.clone(), callbacks)
        };

        let on_open: Rc<dyn Fn(CloudTitle)> = {
            let weak = weak.clone();
            Rc::new(move |title| {
                if let Some(state) = weak.upgrade() {
                    state.open_from_library(title);
                }
            })
        };
        let on_cover: Rc<dyn Fn(String, Option<String>, u8)> = {
            let weak = weak.clone();
            Rc::new(move |url, alternate, priority| {
                if let Some(state) = weak.upgrade() {
                    state.enqueue_cover(url, alternate, priority);
                }
            })
        };
        let on_refresh: Rc<dyn Fn()> =
            Rc::new(with_state(weak, AppState::request_dashboard_reload));
        let on_cover_gone: WithdrawCover = {
            let loader = Rc::clone(&cover_loader);
            Rc::new(move |url, priority| loader.withdraw(url, priority))
        };
        let library_view =
            LibraryView::new(on_open, on_cover, on_cover_gone, Rc::clone(&on_refresh));

        let on_connect: Rc<dyn Fn(ConsoleInfo)> = {
            let weak = weak.clone();
            Rc::new(move |console| {
                if let Some(state) = weak.upgrade() {
                    state.handle_console(console);
                }
            })
        };
        let remote_view = RemoteView::new(on_connect, on_refresh);

        let on_player_action: Rc<dyn Fn(PlayerAction)> = {
            let weak = weak.clone();
            Rc::new(move |action| {
                if let Some(state) = weak.upgrade() {
                    state.handle_player_action(action);
                }
            })
        };
        let player_view = PlayerView::new(on_player_action);

        let on_settings_action: Rc<dyn Fn(SettingsAction)> = {
            let weak = weak.clone();
            Rc::new(move |action| {
                if let Some(state) = weak.upgrade() {
                    state.handle_settings_action(action);
                }
            })
        };
        let settings_view = SettingsView::new(&initial_config, on_settings_action);

        // Main vertical shell: top bar, missing software notice, page stack.
        let main_box = GtkBox::new(Orientation::Vertical, 0);
        main_box.add_css_class("shell");
        main_box.set_hexpand(true);
        main_box.set_vexpand(true);

        let topbar = CenterBox::new();
        topbar.add_css_class("topbar");
        topbar.set_valign(Align::Start);

        let brand_box = GtkBox::new(Orientation::Horizontal, 10);
        brand_box.add_css_class("brand");
        brand_box.append(&Mark::new(24));
        let brand_label = Label::new(Some("The Box"));
        brand_box.append(&brand_label);

        let tabs = GtkBox::new(Orientation::Horizontal, 4);
        tabs.add_css_class("tabs");
        let tab = |run: fn(&Rc<AppState>)| {
            let button = Button::new();
            button.add_css_class("tab");
            let run = with_state(weak, run);
            button.connect_clicked(move |_| run());
            tabs.append(&button);
            button
        };
        let home_tab = tab(|state| state.show_page("home"));
        let library_tab = tab(|state| state.show_page("cloud"));
        let consoles_tab = tab(|state| state.show_page("remote"));

        let right_box = GtkBox::new(Orientation::Horizontal, 4);
        right_box.set_halign(Align::End);
        let icon_button = |path: &str, run: fn(&Rc<AppState>)| {
            let button = Button::new();
            button.set_child(Some(&Icon::new(path, 20)));
            button.add_css_class("icon");
            button.set_valign(Align::Center);
            let run = with_state(weak, run);
            button.connect_clicked(move |_| run());
            right_box.append(&button);
            button
        };
        let search_button = icon_button(icons::SEARCH, AppState::open_search);
        let settings_button = icon_button(icons::SETTINGS, AppState::toggle_settings);

        let account_popover = Popover::new();
        account_popover.add_css_class("account");
        account_popover.set_has_arrow(false);
        account_popover.set_halign(Align::End);
        let popover_box = GtkBox::new(Orientation::Vertical, 0);
        let popover_label = |class: &str| {
            let label = Label::new(None);
            label.add_css_class(class);
            label.set_xalign(0.0);
            popover_box.append(&label);
            label
        };
        let popover_gamertag = popover_label("account-name");
        let popover_region = popover_label("account-region");
        let popover_button = |run: fn(&Rc<AppState>)| {
            let button = Button::with_label("");
            layout::align_button_label(&button);
            button.add_css_class("account-item");
            let run = with_state(weak, run);
            button.connect_clicked(move |_| run());
            popover_box.append(&button);
            button
        };
        let reload_account_button = popover_button(|state| {
            state.account_popover.popdown();
            state.request_dashboard_reload();
        });
        let logout_popover_button = popover_button(|state| {
            state.account_popover.popdown();
            state.logout();
        });
        account_popover.set_child(Some(&popover_box));

        let account_initial = Label::new(None);
        account_initial.add_css_class("avatar");
        let account_button = MenuButton::new();
        account_button.add_css_class("account-button");
        account_button.set_valign(Align::Center);
        account_button.set_child(Some(&account_initial));
        account_button.set_popover(Some(&account_popover));
        let clock_label = Label::new(None);
        clock_label.add_css_class("clock");
        right_box.append(&account_button);
        right_box.append(&clock_label);

        topbar.set_start_widget(Some(&brand_box));
        topbar.set_center_widget(Some(&tabs));
        topbar.set_end_widget(Some(&right_box));

        let missing_banner = Label::new(None);
        missing_banner.add_css_class("notice");
        missing_banner.add_css_class("missing");
        missing_banner.set_wrap(true);
        missing_banner.set_selectable(true);
        missing_banner.set_xalign(0.0);
        missing_banner.set_visible(false);

        let main_stack = Stack::new();
        main_stack.set_transition_type(StackTransitionType::Crossfade);
        main_stack.set_transition_duration(140);
        // A hidden page must not decide how narrow the window can get.
        main_stack.set_hhomogeneous(false);
        main_stack.set_vhomogeneous(false);
        main_stack.set_hexpand(true);
        main_stack.set_vexpand(true);
        let login_root = login_view.root().clone();
        let home_root = home_view.root().clone();
        let library_root = library_view.root().clone();
        let remote_root = remote_view.root().clone();
        let player_root = player_view.root().clone();
        let _ = main_stack.add_named(&login_root, Some("login"));
        let _ = main_stack.add_named(&home_root, Some("home"));
        let _ = main_stack.add_named(&library_root, Some("cloud"));
        let _ = main_stack.add_named(&remote_root, Some("remote"));
        let _ = main_stack.add_named(&player_root, Some("player"));
        main_stack.set_visible_child_name("login");

        main_box.append(&topbar);
        main_box.append(&missing_banner);
        main_box.append(&main_stack);

        let settings_root = settings_view.root().clone();
        settings_root.set_visible(false);
        let text_box = TextBox::new(
            {
                let weak = weak.clone();
                Rc::new(move |text| {
                    if let Some(state) = weak.upgrade() {
                        state.answer_text(text);
                    }
                })
            },
            {
                let weak = weak.clone();
                move || {
                    if let Some(state) = weak.upgrade() {
                        state.download_dictation();
                    }
                }
            },
        );

        let toast_label = Label::new(None);
        toast_label.add_css_class("toast");
        toast_label.set_halign(Align::Center);
        toast_label.set_valign(Align::End);
        toast_label.set_margin_bottom(28);
        toast_label.set_margin_start(16);
        toast_label.set_margin_end(16);
        toast_label.set_wrap(true);
        toast_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        toast_label.set_max_width_chars(60);
        toast_label.set_lines(2);
        toast_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        toast_label.set_justify(gtk4::Justification::Center);
        toast_label.set_xalign(0.5);
        toast_label.set_can_target(false);
        toast_label.set_visible(false);

        let pad_hint = Label::new(None);
        pad_hint.add_css_class("pad-hint");
        pad_hint.set_halign(Align::End);
        pad_hint.set_valign(Align::End);
        pad_hint.set_can_target(false);
        pad_hint.set_visible(false);

        let root_overlay = Overlay::new();
        root_overlay.set_child(Some(&backdrop));
        root_overlay.add_overlay(&main_box);
        root_overlay.set_measure_overlay(&main_box, true);
        root_overlay.add_overlay(&pad_hint);
        root_overlay.add_overlay(&settings_root);
        root_overlay.add_overlay(text_box.root());
        root_overlay.add_overlay(&toast_label);

        let window = ApplicationWindow::builder()
            .application(app)
            .title("The Box")
            .default_width(1280)
            .default_height(720)
            .build();
        window.set_child(Some(&root_overlay));

        AppState {
            window,
            main_stack,
            main_box,
            topbar,
            brand_label,
            compact: Cell::new(false),
            compact_scheduled: Cell::new(false),
            home_tab,
            library_tab,
            consoles_tab,
            search_button,
            settings_button,
            clock_label,
            clock_timer: RefCell::new(None),
            account_popover,
            account_button,
            account_initial,
            popover_gamertag,
            popover_region,
            reload_account_button,
            logout_popover_button,
            missing_banner,
            toast_label,
            toast_timer: RefCell::new(None),
            backdrop,
            login_view,
            home_view,
            library_view,
            remote_view,
            player_view,
            settings_view,
            settings_root,
            text_box,
            settings_open: Cell::new(false),
            pre_settings_focus: RefCell::new(None),
            config: RefCell::new(initial_config),
            session: RefCell::new(None),
            device_prompt: RefCell::new(None),
            auth_coord: AuthCoordinator::new(),
            gamepad,
            pad_listener: RefCell::new(None),
            pad_mode: Cell::new(false),
            pad_menu: Cell::new(false),
            pad_menu_taught: Cell::new(false),
            pad_used: Cell::new(None),
            pad_pointer: Cell::new(None),
            pad_hint,
            sleep_inhibitor: RefCell::new(SleepInhibitor::default()),
            diagnostics: RefCell::new(PluginDiagnostics::default()),
            ui_tx,
            ui_rx: RefCell::new(ui_rx),
            cover_rx: RefCell::new(cover_rx),
            cover_loader,
            cover_gen: Cell::new(0),
            dashboard_gen: Cell::new(0),
            ping_gen: Cell::new(0),
            stream_gen: Cell::new(0),
            current_page: Cell::new("login"),
            last_dashboard_page: Cell::new("home"),
            cloud_has_titles: Cell::new(false),
            remote_has_consoles: Cell::new(false),
            cloud_loading: Cell::new(false),
            consoles_loading: Cell::new(false),
            home_from_library: Cell::new(false),
            recents: RefCell::default(),
            recents_changed: Cell::new(false),
            pending_session_refresh: Cell::new(false),
            active_target: RefCell::new(None),
            pending_launch: RefCell::new(None),
            active_stream: RefCell::new(None),
            teardown_handle: RefCell::new(None),
            frame_slot: RefCell::new(frame_slot),
            turn_wanted: Cell::new(false),
            live: Cell::new(false),
            dmabuf_retried: Cell::new(false),
            stream_failed_seen: Cell::new(false),
            exit_armed_at: Cell::new(None),
            shortcut_guard: RefCell::default(),
        }
    });

    unsafe {
        state.window.set_data(STATE_DATA_KEY, Rc::clone(&state));
    }
    UI_STATE.with(|current| current.replace(Rc::downgrade(&state)));
    state.install_controllers();
    state.refresh_labels();
    state.update_account_header();
    {
        let weak = Rc::downgrade(&state);
        state.window.connect_fullscreened_notify(move |window| {
            if let Some(state) = weak.upgrade() {
                state.player_view.set_fullscreen(window.is_fullscreen());
            }
        });
    }
    state
        .player_view
        .set_fullscreen(state.window.is_fullscreen());
    state
}

/// The missing software notice must never take space from the stream.
fn should_show_missing_banner(page: &str, has_missing_packages: bool) -> bool {
    has_missing_packages && page != "player"
}

/// Whether the window is narrow enough for the compact top bar.
pub fn is_compact_width(width: i32) -> bool {
    width > 0 && width < 900
}

/// A repeated request for the stream that is already connecting is dropped.
fn is_duplicate_launch(
    current: Option<(StreamKind, &str)>,
    requested: (StreamKind, &str),
    connecting: bool,
) -> bool {
    connecting && current == Some(requested)
}

/// Returns `true` when the offering token for `kind` is within the refresh
/// margin (90 min) or has already expired, or when the session still lacks the
/// transfer token that both stream kinds need.
pub fn needs_offering_refresh(session: &AuthSession, kind: StreamKind, now_unix: u64) -> bool {
    if session.msal_lpt.is_none() {
        return true;
    }
    let expiry = match kind {
        StreamKind::Cloud => session.xcloud_expires_at,
        StreamKind::Home => session.xhome_expires_at,
    };
    match expiry {
        Some(expires_at) => expires_at <= now_unix.saturating_add(OFFERING_REFRESH_MARGIN_SECS),
        None => false,
    }
}

/// Keeps a still valid offering when refreshing it failed on the network.
fn merge_refreshed_session(
    previous: Option<&AuthSession>,
    mut refreshed: AuthSession,
    now_unix: u64,
) -> AuthSession {
    let Some(previous) = previous else {
        return refreshed;
    };
    let deadline = now_unix.saturating_add(RELOAD_REFRESH_MARGIN_SECS);
    let usable = |token: &Option<String>, expiry: Option<u64>| {
        token.is_some() && !expiry.is_some_and(|at| at <= deadline)
    };
    if refreshed.xhome_token.is_none()
        && refreshed.xhome_network_error
        && usable(&previous.xhome_token, previous.xhome_expires_at)
    {
        refreshed.xhome_token = previous.xhome_token.clone();
        refreshed.xhome_host = previous.xhome_host.clone();
        refreshed.xhome_expires_at = previous.xhome_expires_at;
        refreshed.xhome_network_error = false;
        refreshed.resolved_region = refreshed
            .resolved_region
            .or_else(|| previous.resolved_region.clone());
    }
    if refreshed.xcloud_token.is_none()
        && refreshed.xcloud_network_error
        && usable(&previous.xcloud_token, previous.xcloud_expires_at)
    {
        refreshed.xcloud_token = previous.xcloud_token.clone();
        refreshed.xcloud_host = previous.xcloud_host.clone();
        refreshed.xcloud_expires_at = previous.xcloud_expires_at;
        refreshed.xcloud_regions = previous.xcloud_regions.clone();
        refreshed.xcloud_network_error = false;
        // The Cloud region takes precedence over the Remote Play one.
        refreshed.resolved_region = previous
            .resolved_region
            .clone()
            .or(refreshed.resolved_region);
    }
    refreshed
}

/// Whether any offering that has a token is expired or about to be, or one
/// could not be reached and is worth retrying.
fn offering_expired(session: &AuthSession, now_unix: u64) -> bool {
    if session.xcloud_network_error || session.xhome_network_error {
        return true;
    }
    let deadline = now_unix.saturating_add(RELOAD_REFRESH_MARGIN_SECS);
    [
        (&session.xcloud_token, session.xcloud_expires_at),
        (&session.xhome_token, session.xhome_expires_at),
    ]
    .into_iter()
    .any(|(token, expiry)| token.is_some() && expiry.is_some_and(|at| at <= deadline))
}

/// Late progress from a failed stream must not overwrite the error panel.
/// `Disconnected` still runs so the session is cleaned up.
fn should_ignore_stream_event_after_failure(failed: bool, event: &StreamEvent) -> bool {
    failed
        && matches!(
            event,
            StreamEvent::Connected
                | StreamEvent::Progress(_)
                | StreamEvent::Connecting(_)
                | StreamEvent::Stats(_)
                | StreamEvent::Voice(_)
                | StreamEvent::AskText(_)
        )
}

/// While streaming, the first `Esc` only arms the exit; a second one in time
/// leaves. With no live stream `Esc` leaves at once.
fn esc_leaves_stream(streaming: bool, ms_since_first: Option<u64>) -> bool {
    !streaming || ms_since_first.is_some_and(|ms| ms < ESC_CONFIRM_WINDOW_MS)
}

fn renew_frame_slot(slot: &RefCell<FrameSlot>) {
    slot.replace(FrameSlot::default());
}

fn auth_config_changed(old: &AppConfig, new: &AppConfig) -> bool {
    old.resolved_bypass_ip() != new.resolved_bypass_ip()
        || !old
            .preferred_region
            .trim()
            .eq_ignore_ascii_case(new.preferred_region.trim())
        || old.site_locale.trim() != new.site_locale.trim()
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn build_stream_api(
    session: &AuthSession,
    kind: StreamKind,
    config: &AppConfig,
) -> Result<XboxApiClient, String> {
    let locale = config.sanitized_locale();
    match kind {
        StreamKind::Cloud => {
            let host = session.xcloud_host.clone().ok_or_else(|| {
                tr(
                    "No hay servidor de Cloud Gaming. Configura Country Bypass en F9 e inicia sesión de nuevo.",
                    "No Cloud Gaming server is available. Configure Country Bypass in F9 and sign in again.",
                    "Nenhum servidor de Cloud Gaming disponível. Configure Country Bypass no F9 e entre novamente.",
                )
                .to_string()
            })?;
            let token = session.xcloud_token.clone().ok_or_else(|| {
                tr(
                    "Esta cuenta no tiene acceso a Cloud Gaming. Prueba Country Bypass en F9.",
                    "This account does not have Cloud Gaming access. Try Country Bypass in F9.",
                    "Esta conta não tem acesso ao Cloud Gaming. Tente Country Bypass no F9.",
                )
                .to_string()
            })?;
            let force_1080p = matches!(
                config.stream_resolution,
                StreamResolution::P1080 | StreamResolution::P1080Hq
            );
            Ok(XboxApiClient::new(host, token, locale, force_1080p)
                .with_bypass_ip(config.resolved_bypass_ip()))
        }
        StreamKind::Home => {
            let token = session.xhome_token.clone().ok_or_else(|| {
                tr(
                    "Remote Play no está disponible para esta cuenta.",
                    "Remote Play is not available for this account.",
                    "Remote Play não está disponível para esta conta.",
                )
                .to_string()
            })?;
            let force_1080p = matches!(
                config.remote_play_resolution,
                StreamResolution::P1080 | StreamResolution::P1080Hq
            );
            Ok(XboxApiClient::new(
                session.xhome_host.clone(),
                token,
                locale,
                force_1080p,
            ))
        }
    }
}

fn spawn_device_poll(
    tx: UiSender,
    auth_coord: AuthCoordinator,
    generation: u64,
    prompt: DeviceCodePrompt,
    bypass_ip: Option<String>,
    preferred_region: String,
) {
    let mut interval = prompt.interval.max(1);
    let lifetime = Duration::from_secs(prompt.expires_in);
    let device_code = prompt.device_code;
    let started = Instant::now();
    thread::spawn(move || loop {
        if auth_coord.generation() != generation {
            return;
        }
        thread::sleep(Duration::from_secs(interval));
        if auth_coord.generation() != generation {
            return;
        }
        match auth::poll_device_code_once(&device_code) {
            Ok(PollResult::Pending) => continue,
            Ok(PollResult::SlowDown) => {
                interval = interval.saturating_add(5);
                continue;
            }
            Ok(PollResult::Expired) => {
                tx.send(UiMessage::DeviceExpired { generation });
                return;
            }
            Ok(PollResult::Authorized(tokens)) => {
                if auth_coord.generation() != generation {
                    return;
                }
                match auth_coord.save_tokens_checked(generation, &tokens) {
                    Ok(false) => return,
                    Ok(true) => {
                        let result = match auth_coord.authenticate_from_store_checked(
                            generation,
                            bypass_ip.as_deref(),
                            &preferred_region,
                        ) {
                            Ok(Some(session)) => Ok(session),
                            Ok(None) => return,
                            Err(err) => Err(err),
                        };
                        tx.send(UiMessage::DeviceAuthorized { generation, result });
                        return;
                    }
                    Err(err) => {
                        tx.send(UiMessage::DeviceAuthorized {
                            generation,
                            result: Err(err),
                        });
                        return;
                    }
                }
            }
            // A network hiccup must not abort the sign-in while the code lives.
            Err(message)
                if auth::is_transient_poll_error(&message) && started.elapsed() < lifetime =>
            {
                continue;
            }
            Err(message) => {
                tx.send(UiMessage::DevicePollFailed {
                    generation,
                    message,
                });
                return;
            }
        }
    });
}

fn copy_to_clipboard(text: &str) {
    let _ = gdk::Display::default().map(|display| display.clipboard().set_text(text));
}

impl AppState {
    fn install_controllers(self: &Rc<Self>) {
        let key_controller = EventControllerKey::new();
        key_controller.set_propagation_phase(PropagationPhase::Capture);
        let weak_keys = Rc::downgrade(self);
        key_controller.connect_key_pressed(move |controller, key, keycode, modifiers| {
            let Some(state) = weak_keys.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if state.settings_open.get() && state.settings_view.wants_shortcut() {
                let alone = controller
                    .current_event()
                    .and_then(|event| event.downcast::<gdk::KeyEvent>().ok())
                    .is_some_and(|event| event.is_modifier());
                if !alone && state.shortcut_guard.borrow_mut().on_press(keycode) {
                    let pressed = Shortcut::new(key, modifiers);
                    state.settings_view.take_shortcut(pressed);
                }
                return glib::Propagation::Stop;
            }
            let ctrl = modifiers.contains(gdk::ModifierType::CONTROL_MASK);
            let shift = modifiers.contains(gdk::ModifierType::SHIFT_MASK);
            let settings_key =
                key == gdk::Key::F9 || (ctrl && shift && matches!(key, gdk::Key::X | gdk::Key::x));
            let smooth_key = key == gdk::Key::F10
                && state.current_page.get() == "player"
                && !state.settings_open.get();
            let hud_key = ctrl && shift && matches!(key, gdk::Key::S | gdk::Key::s);
            let search_key = ctrl
                && !shift
                && matches!(key, gdk::Key::F | gdk::Key::f)
                && state.on_dashboard()
                && !state.settings_open.get();
            // It may be a plain letter, which has to reach the text fields.
            let microphone_key = state.current_page.get() == "player"
                && !state.settings_open.get()
                && !state.text_box.is_open()
                && Shortcut::new(key, modifiers) == state.microphone_shortcut();
            let write_key = ctrl
                && shift
                && matches!(key, gdk::Key::T | gdk::Key::t)
                && state.can_write_to_console();
            let is_shortcut = settings_key
                || hud_key
                || smooth_key
                || microphone_key
                || write_key
                || search_key
                || matches!(key, gdk::Key::F11 | gdk::Key::Escape);
            if is_shortcut && !state.shortcut_guard.borrow_mut().on_press(keycode) {
                return glib::Propagation::Stop;
            }
            if settings_key {
                state.toggle_settings();
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::F11 {
                state.toggle_fullscreen();
                return glib::Propagation::Stop;
            }
            if smooth_key {
                state.toggle_smoothness();
                return glib::Propagation::Stop;
            }
            if hud_key {
                state.toggle_hud();
                return glib::Propagation::Stop;
            }
            if microphone_key {
                state.toggle_microphone();
                return glib::Propagation::Stop;
            }
            if write_key {
                state.write_to_console(String::new());
                return glib::Propagation::Stop;
            }
            if search_key {
                state.open_search();
                return glib::Propagation::Stop;
            }
            let turn = match key {
                gdk::Key::Page_Down => 1,
                gdk::Key::Page_Up => -1,
                _ => 0,
            };
            if turn != 0 && state.can_turn_page() {
                state.library_view.turn_page(turn);
                return glib::Propagation::Stop;
            }
            if key != gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            if state.text_box.is_open() {
                if !state.text_box.cancel_dictation() {
                    state.answer_text(None);
                }
                return glib::Propagation::Stop;
            }
            if state.settings_open.get() {
                state.request_close_settings();
                return glib::Propagation::Stop;
            }
            if state.current_page.get() == "player" {
                state.handle_player_escape();
                return glib::Propagation::Stop;
            }
            if state.go_back() {
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        let weak_release = Rc::downgrade(self);
        key_controller.connect_key_released(move |_, _key, keycode, _modifiers| {
            if let Some(state) = weak_release.upgrade() {
                state.shortcut_guard.borrow_mut().on_release(keycode);
            }
        });
        self.window.add_controller(key_controller);

        // A release missed on focus loss must not swallow the next press.
        let weak_active = Rc::downgrade(self);
        self.window.connect_is_active_notify(move |window| {
            let Some(state) = weak_active.upgrade() else {
                return;
            };
            state.sync_pad();
            if !window.is_active() {
                state.shortcut_guard.borrow_mut().clear();
            }
        });

        let weak_focus = Rc::downgrade(self);
        self.window.connect_focus_widget_notify(move |_| {
            if let Some(state) = weak_focus.upgrade() {
                state.track_pad_menu();
                state.sync_pad();
            }
        });
        pad::watch_pointer(self);

        let weak_realize = Rc::downgrade(self);
        self.window.connect_realize(move |window| {
            let Some(surface) = window.surface() else {
                return;
            };
            let weak_layout = weak_realize.clone();
            surface.connect_layout(move |_, width, _height| {
                if let Some(state) = weak_layout.upgrade() {
                    state.track_window_width(width);
                }
            });
        });

        let weak_close = Rc::downgrade(self);
        self.window.connect_close_request(move |window| {
            if let Some(state) = weak_close.upgrade() {
                state.shutdown();
            }
            let owner: Option<Rc<AppState>> = unsafe { window.steal_data(STATE_DATA_KEY) };
            drop(owner);
            glib::Propagation::Proceed
        });
    }

    fn handle_player_escape(self: &Rc<Self>) {
        let streaming = self.player_view.is_streaming() && !self.stream_failed_seen.get();
        let since_first = self
            .exit_armed_at
            .get()
            .map(|at| u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX));
        if esc_leaves_stream(streaming, since_first) {
            self.leave_player();
            return;
        }
        self.exit_armed_at.set(Some(Instant::now()));
        self.show_toast(tr(
            "Pulsa Esc otra vez para desconectar",
            "Press Esc again to disconnect",
            "Pressione Esc novamente para desconectar",
        ));
    }

    fn track_window_width(self: &Rc<Self>, width: i32) {
        let compact = is_compact_width(width);
        if self.compact.get() == compact {
            return;
        }
        self.compact.set(compact);
        if self.compact_scheduled.replace(true) {
            return;
        }
        // Deferred: widgets must not be resized from inside a layout pass.
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(state) = weak.upgrade() {
                state.compact_scheduled.set(false);
                state.apply_compact();
            }
        });
    }

    fn apply_compact(&self) {
        let compact = self.compact.get();
        if compact {
            self.main_box.add_css_class("compact");
        } else {
            self.main_box.remove_css_class("compact");
        }
        self.brand_label.set_visible(!compact);
        self.library_view.set_compact(compact);
    }

    fn can_turn_page(&self) -> bool {
        self.current_page.get() == "cloud" && !self.settings_open.get()
    }

    fn on_dashboard(&self) -> bool {
        matches!(self.current_page.get(), "home" | "cloud" | "remote")
    }

    /// `Esc` on the dashboard: back to where the screen was opened from.
    fn go_back(&self) -> bool {
        if self.account_popover.is_visible() {
            return false;
        }
        match self.current_page.get() {
            "home" if self.home_from_library.get() => self.show_page("cloud"),
            "cloud" if self.library_view.clear_search() => {}
            "cloud" | "remote" => self.show_page("home"),
            _ => return false,
        }
        true
    }

    fn open_search(self: &Rc<Self>) {
        self.show_page("cloud");
        self.library_view.focus_search();
    }

    fn open_from_library(self: &Rc<Self>, title: CloudTitle) {
        self.home_view.open_title(title);
        self.show_page("home");
        self.home_from_library.set(true);
        self.home_view.focus_action();
    }

    /// Shows the time and wakes again on the next minute, only while the bar
    /// that holds it is on screen.
    fn update_clock(&self) {
        if let Some(id) = self.clock_timer.borrow_mut().take() {
            id.remove();
        }
        if !self.on_dashboard() {
            return;
        }
        let Ok(now) = glib::DateTime::now_local() else {
            return;
        };
        let text = now.format("%H:%M").unwrap_or_default();
        self.clock_label.set_text(&text);
        let left = 60 - now.second().clamp(0, 59) as u64;
        let id = glib::timeout_add_local_once(Duration::from_secs(left), || {
            if let Some(state) = UI_STATE.with(|state| state.borrow().upgrade()) {
                state.clock_timer.borrow_mut().take();
                state.update_clock();
            }
        });
        self.clock_timer.replace(Some(id));
    }

    fn load_details(&self, product_id: String) {
        let locale = self.config.borrow().sanitized_locale();
        let tx = self.ui_tx.clone();
        thread::spawn(move || {
            // The product catalog is public, so no token goes with it.
            let client = XboxApiClient::new(String::new(), String::new(), locale, false);
            let details = client.title_details(&product_id).ok();
            tx.send(UiMessage::TitleDetails {
                product_id,
                details,
            });
        });
    }

    fn stop_all_timers(&self) {
        if let Some(id) = self.clock_timer.borrow_mut().take() {
            id.remove();
        }
        if let Some(id) = self.toast_timer.borrow_mut().take() {
            id.remove();
        }
    }

    fn shutdown(&self) {
        self.window.set_visible(false);
        if let Some(display) = gdk::Display::default() {
            display.flush();
        }
        if let Some(controller) = self.active_stream.borrow().as_ref() {
            controller.request_stop();
        }
        let _ = self.auth_coord.invalidate();
        let cover_gen = self.cover_gen.get().wrapping_add(1);
        self.cover_gen.set(cover_gen);
        self.cover_loader.cancel_before(cover_gen);
        self.cover_loader.stop();
        let controller = self.active_stream.borrow_mut().take();
        if let Some(controller) = controller {
            self.spawn_teardown(controller);
        }
        if let Some(handle) = self.teardown_handle.borrow_mut().take() {
            let deadline = Instant::now() + SHUTDOWN_WAIT;
            while !handle.is_finished() && Instant::now() < deadline {
                thread::sleep(TEARDOWN_POLL);
            }
        }
        renew_frame_slot(&self.frame_slot);
        self.gamepad.stop_all_rumble();
        self.pad_listener.take();
        self.sleep_inhibitor.borrow_mut().release();
        self.stop_all_timers();
    }

    /// Handles what the background threads left, a bounded amount at a time so
    /// that drawing and input keep their turn.
    fn drain(self: &Rc<Self>) {
        self.present_frame(false);
        let mut more = true;
        for _ in 0..MAX_MESSAGES_PER_WAKE {
            let message = self.ui_rx.borrow().try_recv();
            let Ok(message) = message else {
                more = false;
                break;
            };
            self.handle_message(message);
        }
        let mut more_covers = true;
        for _ in 0..MAX_COVERS_PER_WAKE {
            let cover = self.cover_rx.borrow().try_recv();
            let Ok(cover) = cover else {
                more_covers = false;
                break;
            };
            self.handle_cover_result(cover);
        }
        if more || more_covers {
            wake_ui();
        }
    }

    /// `on_turn` tells the screen is about to be drawn right now.
    fn present_frame(self: &Rc<Self>, on_turn: bool) {
        if self.current_page.get() != "player" || self.stream_failed_seen.get() {
            return;
        }
        let frame = {
            let slot = self.frame_slot.borrow();
            let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
            // The picture on its way to the screen would never be seen.
            let taken = slot.front().is_some_and(|frame| frame.in_turn)
                && self.player_view.is_drawing(on_turn);
            if taken {
                None
            } else {
                slot.pop_front()
            }
        };
        let Some(frame) = frame else {
            self.present_on_next_turn();
            return;
        };
        match self.player_view.show_frame(frame, on_turn) {
            Ok(()) => self.enter_live(),
            Err(message) => self.retry_without_dmabuf(message),
        }
    }

    /// Comes back once the screen has taken the picture it already has.
    fn present_on_next_turn(self: &Rc<Self>) {
        if !self.frame_is_waiting() || self.turn_wanted.replace(true) {
            return;
        }
        let state = Rc::downgrade(self);
        self.window.add_tick_callback(move |_, _| {
            let Some(state) = state.upgrade() else {
                return glib::ControlFlow::Break;
            };
            state.present_frame(true);
            if state.current_page.get() == "player" && state.frame_is_waiting() {
                return glib::ControlFlow::Continue;
            }
            state.turn_wanted.set(false);
            glib::ControlFlow::Break
        });
    }

    fn frame_is_waiting(&self) -> bool {
        let slot = self.frame_slot.borrow();
        let slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
        !slot.is_empty()
    }

    /// Frees the dashboard artwork once the game covers it.
    fn enter_live(&self) {
        if self.live.replace(true) {
            return;
        }
        self.cancel_covers();
        self.library_view.release_covers();
        self.home_view.release_images();
        self.backdrop.set_scene(Scene::Plain);
        self.backdrop.set_visible(false);
        self.sync_pad();
        sys_opt::trim_memory();
    }

    /// The display refused the decoder's memory: start over with frames that
    /// GTK always accepts. It happens at most once per run.
    fn retry_without_dmabuf(self: &Rc<Self>, message: String) {
        media::disable_dmabuf();
        let target = self.active_target.borrow_mut().take();
        match target {
            Some(target) if !self.dmabuf_retried.replace(true) => self.launch_target(target),
            target => {
                self.active_target.replace(target);
                self.fail_current_stream(&StreamFailure {
                    stage: ConnectStage::Video,
                    code: "video_display_failed",
                    detail: message,
                    retryable: true,
                });
            }
        }
    }

    fn cancel_covers(&self) {
        let generation = self.cover_gen.get().wrapping_add(1);
        self.cover_gen.set(generation);
        self.cover_loader.cancel_before(generation);
    }

    fn handle_cover_result(&self, result: CoverResult) {
        if result.generation != self.cover_gen.get() {
            return;
        }
        match result.result {
            Ok(texture) => {
                self.library_view.set_cover(&result.url, &texture);
                self.home_view.set_image(&result.url, &texture);
            }
            Err(_) => {
                self.library_view.set_cover_failed(&result.url);
                self.home_view.set_image_failed(&result.url);
            }
        }
    }

    fn enqueue_cover(&self, url: String, alternate: Option<String>, priority: u8) {
        // A game needs the network; pages ask again when they come back.
        if self.current_page.get() == "player" {
            return;
        }
        self.cover_loader.enqueue(CoverRequest {
            generation: self.cover_gen.get(),
            url,
            fallback: alternate,
            priority,
        });
    }

    fn handle_message(self: &Rc<Self>, message: UiMessage) {
        match message {
            UiMessage::LoginRestore { generation, result } => {
                if generation != self.auth_coord.generation() {
                    return;
                }
                match result {
                    Ok(Some(session)) if self.current_page.get() == "login" => {
                        self.enter_dashboard(session)
                    }
                    Ok(Some(session)) => self.session_arrived(session),
                    Ok(None) => {
                        self.login_view.reset();
                        self.session_missing(tr(
                            "Se canceló el inicio de sesión.",
                            "The sign-in was cancelled.",
                            "O login foi cancelado.",
                        ));
                    }
                    Err(err) => {
                        self.login_view.reset();
                        let expired = auth::is_expired_grant(&err);
                        self.session_missing(&err);
                        if !expired && self.current_page.get() != "login" {
                            return;
                        }
                        self.show_page("login");
                        if expired {
                            self.login_view.show_error(tr(
                                "Tu sesión caducó. Inicia sesión de nuevo.",
                                "Your session expired. Sign in again.",
                                "Sua sessão expirou. Entre novamente.",
                            ));
                        } else {
                            self.login_view.show_error(&err);
                        }
                        self.login_view
                            .set_restore_available(!expired && auth::has_saved_tokens());
                    }
                }
            }
            UiMessage::DevicePrompt { generation, result } => {
                if generation != self.auth_coord.generation() {
                    return;
                }
                match result {
                    Ok(prompt) => {
                        self.device_prompt.replace(Some(prompt.clone()));
                        self.login_view.set_busy(false);
                        self.login_view.show_prompt(&prompt);
                        let config = self.config.borrow().clone();
                        let bypass_ip = config.resolved_bypass_ip();
                        let preferred_region = config.preferred_region.clone();
                        spawn_device_poll(
                            self.ui_tx.clone(),
                            self.auth_coord.clone(),
                            generation,
                            prompt,
                            bypass_ip,
                            preferred_region,
                        );
                    }
                    Err(err) => {
                        self.device_prompt.borrow_mut().take();
                        self.login_view.reset();
                        self.login_view.show_error(&err);
                    }
                }
            }
            UiMessage::DeviceAuthorized { generation, result } => {
                if generation != self.auth_coord.generation() {
                    return;
                }
                match result {
                    Ok(session) => self.enter_dashboard(session),
                    Err(err) => {
                        self.device_prompt.borrow_mut().take();
                        self.login_view.reset();
                        self.login_view.show_error(&err);
                    }
                }
            }
            UiMessage::DeviceExpired { generation } => {
                if generation != self.auth_coord.generation() {
                    return;
                }
                self.device_prompt.borrow_mut().take();
                self.login_view.reset();
                self.login_view.show_error(tr(
                    "Ese código ya caducó. Pide otro.",
                    "That code has expired. Get a new one.",
                    "Esse código já expirou. Peça outro.",
                ));
            }
            UiMessage::DevicePollFailed {
                generation,
                message,
            } => {
                if generation != self.auth_coord.generation() {
                    return;
                }
                self.device_prompt.borrow_mut().take();
                self.login_view.reset();
                let prefix = tr(
                    "No pudimos iniciar sesión",
                    "We could not sign you in",
                    "Não foi possível entrar",
                );
                self.login_view.show_error(&format!("{prefix}: {message}"));
            }
            UiMessage::SessionRefreshed { generation, result } => {
                if generation != self.auth_coord.generation() {
                    return;
                }
                match result {
                    Ok(Some(session)) => {
                        let session = merge_refreshed_session(
                            self.session.borrow().as_ref(),
                            session,
                            unix_now(),
                        );
                        self.session_arrived(session);
                    }
                    Ok(None) => self.set_consoles_loading(false),
                    Err(err) => {
                        self.set_consoles_loading(false);
                        self.fail_pending_launch(&err);
                        let prefix = tr(
                            "No se pudo actualizar la sesión",
                            "Could not refresh session",
                            "Não foi possível atualizar a sessão",
                        );
                        self.show_toast(&format!("{prefix}: {err}"));
                    }
                }
            }
            UiMessage::OfferingRefreshForLaunch {
                stream_gen,
                target,
                result,
            } => {
                if stream_gen != self.stream_gen.get() {
                    return;
                }
                match result {
                    Ok(Some(session)) => {
                        let session = merge_refreshed_session(
                            self.session.borrow().as_ref(),
                            session,
                            unix_now(),
                        );
                        self.session.replace(Some(session.clone()));
                        self.update_account_header();
                        self.start_stream_controller(stream_gen, target, session);
                    }
                    Ok(None) => {
                        let failure = StreamFailure {
                            stage: ConnectStage::Session,
                            code: "auth_refresh_cancelled",
                            detail: tr(
                                "No se pudo renovar la sesión de la oferta.",
                                "Could not refresh the offering session.",
                                "Não foi possível renovar a sessão da oferta.",
                            )
                            .to_string(),
                            retryable: true,
                        };
                        self.fail_current_stream(&failure);
                    }
                    Err(err) => {
                        let failure = StreamFailure {
                            stage: ConnectStage::Session,
                            code: "auth_refresh_failed",
                            detail: err,
                            retryable: true,
                        };
                        self.fail_current_stream(&failure);
                    }
                }
            }
            UiMessage::Plugins {
                generation,
                diagnostics,
                gamepads,
            } => {
                if generation != self.dashboard_gen.get() {
                    return;
                }
                *self.diagnostics.borrow_mut() = diagnostics.clone();
                self.settings_view.set_plugins(&diagnostics);
                self.settings_view.set_gamepads(&gamepads);
                self.render_missing_banner();
            }
            UiMessage::Consoles { generation, result } => {
                if generation != self.dashboard_gen.get() {
                    return;
                }
                match result {
                    Ok(consoles) => {
                        self.remote_has_consoles.set(!consoles.is_empty());
                        self.home_view.set_consoles(consoles.clone());
                        self.remote_view.set_consoles(consoles);
                        self.remote_view.set_error(None);
                        self.set_consoles_loading(false);
                    }
                    Err(err) => {
                        self.set_consoles_loading(false);
                        if self.remote_has_consoles.get() {
                            self.remote_view.set_error(None);
                            self.show_toast(tr(
                                "No se pudieron actualizar las consolas; mostrando las últimas cargadas.",
                                "Could not refresh consoles; showing the last loaded list.",
                                "Não foi possível atualizar os consoles; mostrando os últimos carregados.",
                            ));
                        } else {
                            self.remote_view.set_error(Some(&err));
                        }
                    }
                }
            }
            UiMessage::FirstTitles { generation, titles } => {
                if generation != self.dashboard_gen.get() || self.cloud_has_titles.get() {
                    return;
                }
                self.cloud_has_titles.set(true);
                let titles = Rc::new(titles);
                self.library_view.set_partial(true);
                self.library_view.set_titles(Rc::clone(&titles));
                self.home_view.set_problem(None);
                self.home_view.set_titles(titles);
            }
            UiMessage::CloudTitles { generation, result } => {
                if generation != self.dashboard_gen.get() {
                    return;
                }
                self.library_view.set_partial(false);
                match result {
                    Ok((titles, warning)) => {
                        self.cloud_has_titles.set(!titles.is_empty());
                        self.library_view.set_entitlement_missing(false);
                        // Incomplete data must not outlive this time.
                        if warning.is_none() {
                            let locale = self.config.borrow().sanitized_locale();
                            catalog::save(&locale, &titles);
                        }
                        let titles = Rc::new(titles);
                        self.library_view.set_titles(Rc::clone(&titles));
                        self.home_view.set_problem(None);
                        self.home_view.set_titles(titles);
                        self.library_view.set_hydration_warning(warning.as_deref());
                        self.library_view.set_offline_cached(false);
                        self.library_view.set_error(None);
                        self.set_cloud_loading(false);
                    }
                    Err(err) => {
                        if self.cloud_has_titles.get() {
                            self.set_cloud_loading(false);
                            self.library_view.set_error(None);
                            self.library_view.set_offline_cached(true);
                        } else {
                            self.library_view.set_entitlement_missing(false);
                            self.library_view.set_hydration_warning(None);
                            self.library_view.set_offline_cached(false);
                            self.library_view.set_error(Some(&err));
                            self.home_view.set_problem(Some((
                                tr(
                                    "No pudimos traer tus juegos",
                                    "We could not get your games",
                                    "Não foi possível buscar seus jogos",
                                )
                                .to_string(),
                                err,
                            )));
                            self.set_cloud_loading(false);
                        }
                    }
                }
            }
            UiMessage::TitleDetails {
                product_id,
                details,
            } => self.home_view.set_details(&product_id, details),
            UiMessage::StreamEvent { generation, event } => {
                if generation != self.stream_gen.get() {
                    return;
                }
                self.handle_stream_event(event);
            }
            UiMessage::PingResults {
                generation,
                results,
            } => {
                if generation != self.ping_gen.get() {
                    return;
                }
                let offered = self.session.borrow().as_ref().map(|session| {
                    let names = session.xcloud_regions.iter();
                    names.map(|region| region.name.clone()).collect()
                });
                self.settings_view
                    .set_ping_results(&results, offered.unwrap_or_default());
                self.settings_view.set_ping_running(false);
            }
            UiMessage::GamepadsRescanned { names } => {
                self.settings_view.set_gamepads(&names);
            }
            UiMessage::MemoryMeasured { snapshot } => {
                self.settings_view.set_memory_snapshot(&snapshot);
            }
            UiMessage::Microphones(list) => self.settings_view.set_microphones(list),
            UiMessage::ConsoleText {
                stream_gen,
                text,
                delivery,
            } => {
                if stream_gen == self.stream_gen.get() {
                    self.show_console_text(text, &delivery);
                }
            }
            UiMessage::DictationModel => {
                self.settings_view.refresh_dictation();
                self.text_box.refresh_dictation();
            }
            UiMessage::Pad(action) => self.handle_pad(action),
        }
    }

    fn handle_stream_event(self: &Rc<Self>, event: StreamEvent) {
        if should_ignore_stream_event_after_failure(self.stream_failed_seen.get(), &event) {
            return;
        }
        match event {
            StreamEvent::Progress(stage) => self.player_view.progress(stage),
            StreamEvent::Connecting(message) => self.player_view.set_status_detail(&message),
            StreamEvent::Connected => {
                self.player_view.set_connected();
                self.enter_live();
                self.remember_active_target();
                self.teach_pad_menu();
            }
            StreamEvent::Stats(stats) => {
                let rss = crate::sys_opt::measure_app_rss_mb();
                self.player_view.set_stats(&stats, rss);
                if !stats.decoder.trim().is_empty() {
                    self.settings_view.set_active_decoder(Some(&stats.decoder));
                }
            }
            StreamEvent::Failed(failure) => {
                self.fail_current_stream(&failure);
            }
            StreamEvent::Error(message) => {
                if !self.stream_failed_seen.get() {
                    let failure = StreamFailure {
                        stage: ConnectStage::Session,
                        code: "stream_error",
                        detail: message,
                        retryable: true,
                    };
                    self.fail_current_stream(&failure);
                }
            }
            StreamEvent::AppMenu => self.open_pad_menu(),
            StreamEvent::Voice(voice) => self.show_voice(voice),
            StreamEvent::AskText(request) => self.ask_text(request),
            StreamEvent::ForgetText(id) => {
                if self.text_box.is_about(&id) {
                    self.close_text_box();
                }
            }
            StreamEvent::Disconnected => {
                if !self.stream_failed_seen.get() {
                    self.stop_active_stream_async();
                    self.player_view.reset();
                    self.return_to_dashboard();
                    self.show_toast(tr(
                        "La partida terminó",
                        "The session ended",
                        "A sessão terminou",
                    ));
                } else {
                    self.stop_active_stream_async();
                }
            }
            StreamEvent::Vibration(_) => {}
            StreamEvent::Frame(_) => {}
        }
    }

    fn remember_active_target(&self) {
        let Some(target) = self.active_target.borrow().clone() else {
            return;
        };
        let entry = Recent {
            kind: target.kind,
            id: target.target_id,
        };
        let mut recents = self.recents.borrow_mut();
        recents::promote(&mut recents, entry);
        recents::save(&recents);
        self.recents_changed.set(true);
    }

    fn set_cloud_loading(&self, loading: bool) {
        self.cloud_loading.set(loading);
        self.library_view.set_loading(loading);
        self.update_home_loading();
    }

    fn set_consoles_loading(&self, loading: bool) {
        self.consoles_loading.set(loading);
        self.remote_view.set_loading(loading);
        self.update_home_loading();
    }

    fn update_home_loading(&self) {
        self.home_view
            .set_loading(self.cloud_loading.get() || self.consoles_loading.get());
    }

    fn fail_current_stream(&self, failure: &StreamFailure) {
        self.stream_failed_seen.set(true);
        self.close_text_box();
        renew_frame_slot(&self.frame_slot);
        self.backdrop.set_visible(true);
        self.sync_awake();
        self.sync_pad();
        let log = media::sanitized_stream_log().unwrap_or_default();
        self.player_view.set_diagnostic_log(&log);
        self.player_view.show_error(failure);
    }

    fn handle_login_action(self: &Rc<Self>, action: LoginAction) {
        match action {
            LoginAction::Start => {
                let generation = self.auth_coord.invalidate();
                self.device_prompt.borrow_mut().take();
                self.login_view.reset();
                self.login_view.set_busy(true);
                self.login_view.set_status(tr(
                    "Pidiendo un código a Microsoft…",
                    "Asking Microsoft for a code…",
                    "Pedindo um código à Microsoft…",
                ));
                let tx = self.ui_tx.clone();
                thread::spawn(move || {
                    let result = auth::start_device_code_auth();
                    tx.send(UiMessage::DevicePrompt { generation, result });
                });
            }
            LoginAction::Restore => {
                if auth::has_saved_tokens() {
                    self.restore_saved_session();
                } else {
                    self.login_view.reset();
                }
            }
            LoginAction::Cancel => {
                self.auth_coord.invalidate();
                self.device_prompt.borrow_mut().take();
                self.login_view.reset();
            }
            LoginAction::OpenBrowser => {
                let uri = self
                    .device_prompt
                    .borrow()
                    .as_ref()
                    .map(|prompt| prompt.verification_uri.trim().to_string())
                    .filter(|uri| !uri.is_empty());
                if let Some(uri) = uri {
                    if sys_opt::open_external(uri.as_ref()).is_err() {
                        self.show_toast(tr(
                            "No se pudo abrir el navegador. Escribe la dirección a mano.",
                            "Could not open the browser. Type the address yourself.",
                            "Não foi possível abrir o navegador. Digite o endereço.",
                        ));
                    }
                }
            }
            LoginAction::CopyCode => {
                let code = self
                    .device_prompt
                    .borrow()
                    .as_ref()
                    .map(|prompt| prompt.user_code.trim().to_string())
                    .filter(|code| !code.is_empty());
                if let Some(code) = code {
                    copy_to_clipboard(&code);
                    self.show_toast(tr("Código copiado", "Code copied", "Código copiado"));
                }
            }
        }
    }

    fn restore_session_or_idle(self: &Rc<Self>) {
        self.show_page("login");
        if !auth::has_saved_tokens() {
            self.login_view.reset();
            return;
        }
        let locale = self.config.borrow().sanitized_locale();
        match catalog::load(&locale) {
            Some(titles) => {
                self.show_saved_dashboard(titles);
                self.restore_session();
            }
            None => self.restore_saved_session(),
        }
    }

    /// Shows the games of the last time while the account signs in.
    fn show_saved_dashboard(self: &Rc<Self>, titles: Vec<CloudTitle>) {
        self.load_recents();
        let titles = Rc::new(titles);
        self.cloud_has_titles.set(true);
        self.library_view.set_titles(Rc::clone(&titles));
        self.home_view.set_titles(titles);
        self.set_consoles_loading(true);
        self.show_page("home");
        self.home_view.focus_start();
    }

    fn load_recents(&self) {
        let recents = recents::load();
        self.home_view.set_recents(recents.clone());
        self.recents.replace(recents);
    }

    /// Continues with whatever was waiting for the account.
    fn session_arrived(self: &Rc<Self>, session: AuthSession) {
        self.session.replace(Some(session.clone()));
        self.update_account_header();
        self.reload_dashboard();
        if let Some((generation, target)) = self.pending_launch.take() {
            self.start_stream_controller(generation, target, session);
        }
    }

    /// The account could not sign in while its saved games were on screen.
    fn session_missing(self: &Rc<Self>, reason: &str) {
        if self.current_page.get() == "login" {
            return;
        }
        self.set_consoles_loading(false);
        self.library_view.set_offline_cached(true);
        self.remote_view.set_error(Some(reason));
        if !self.fail_pending_launch(reason) {
            self.show_toast(tr(
                "Sin conexión con Xbox. Ves los juegos de la última vez.",
                "Cannot reach Xbox. These are the games from last time.",
                "Sem conexão com o Xbox. Estes são os jogos da última vez.",
            ));
        }
    }

    /// Whether a game was waiting for the account.
    fn fail_pending_launch(&self, reason: &str) -> bool {
        let Some((generation, _)) = self.pending_launch.take() else {
            return false;
        };
        if generation == self.stream_gen.get() {
            self.fail_current_stream(&StreamFailure {
                stage: ConnectStage::Session,
                code: "auth_refresh_failed",
                detail: reason.to_string(),
                retryable: true,
            });
        }
        true
    }

    fn restore_saved_session(self: &Rc<Self>) {
        self.login_view.reset();
        self.login_view.set_busy(true);
        self.login_view.set_status(tr(
            "Entrando con tu cuenta…",
            "Signing you in…",
            "Entrando com sua conta…",
        ));
        self.restore_session();
    }

    fn restore_session(self: &Rc<Self>) {
        let generation = self.auth_coord.invalidate();
        let auth_coord = self.auth_coord.clone();
        let config = self.config.borrow().clone();
        let bypass_ip = config.resolved_bypass_ip();
        let preferred_region = config.preferred_region;
        let tx = self.ui_tx.clone();
        thread::spawn(move || {
            let result = auth_coord.authenticate_from_store_checked(
                generation,
                bypass_ip.as_deref(),
                &preferred_region,
            );
            tx.send(UiMessage::LoginRestore { generation, result });
        });
    }

    fn enter_dashboard(self: &Rc<Self>, session: AuthSession) {
        self.device_prompt.borrow_mut().take();
        self.login_view.reset();
        self.session.replace(Some(session));
        self.update_account_header();
        self.load_recents();
        self.reload_dashboard();
        self.show_page("home");
        self.home_view.focus_start();
    }

    fn refresh_session_background(self: &Rc<Self>) {
        let generation = self.auth_coord.invalidate();
        let auth_coord = self.auth_coord.clone();
        let config = self.config.borrow().clone();
        let bypass_ip = config.resolved_bypass_ip();
        let preferred_region = config.preferred_region;
        let tx = self.ui_tx.clone();
        thread::spawn(move || {
            let result = auth_coord.authenticate_from_store_checked(
                generation,
                bypass_ip.as_deref(),
                &preferred_region,
            );
            tx.send(UiMessage::SessionRefreshed { generation, result });
        });
    }

    /// User-initiated reload: renews expired tokens first. The refresh itself
    /// ends in `reload_dashboard`, never back here.
    fn request_dashboard_reload(self: &Rc<Self>) {
        if self.session.borrow().is_none() {
            self.remote_view.set_error(None);
            self.set_consoles_loading(true);
            self.restore_session();
            return;
        }
        let expired = self
            .session
            .borrow()
            .as_ref()
            .is_some_and(|session| offering_expired(session, unix_now()));
        if expired {
            self.set_consoles_loading(true);
            self.refresh_session_background();
        } else {
            self.reload_dashboard();
        }
    }

    fn reload_dashboard(self: &Rc<Self>) {
        let Some(session) = self.session.borrow().clone() else {
            return;
        };
        let generation = self.dashboard_gen.get().wrapping_add(1);
        self.dashboard_gen.set(generation);
        let config = self.config.borrow().clone();
        let tx = self.ui_tx.clone();

        // Worker 1: runtime plugin diagnostics and connected gamepads.
        {
            let tx = tx.clone();
            let gamepad = Arc::clone(&self.gamepad);
            thread::spawn(move || {
                let diagnostics = media::check_runtime_plugins();
                let gamepads = gamepad.connected_names();
                tx.send(UiMessage::Plugins {
                    generation,
                    diagnostics,
                    gamepads,
                });
            });
        }

        // Worker 2: Remote Play consoles.
        if let Some(token) = session.xhome_token.clone() {
            self.remote_view.set_offering_unavailable(false, None);
            self.set_consoles_loading(true);
            self.remote_view.set_error(None);
            let tx = tx.clone();
            let host = session.xhome_host.clone();
            let locale = config.sanitized_locale();
            let force_1080p = matches!(
                config.remote_play_resolution,
                StreamResolution::P1080 | StreamResolution::P1080Hq
            );
            thread::spawn(move || {
                let client = XboxApiClient::new(host, token, locale, force_1080p);
                let result = client.list_consoles();
                tx.send(UiMessage::Consoles { generation, result });
            });
        } else if session.xhome_network_error {
            self.remote_has_consoles.set(false);
            self.remote_view.set_consoles(Vec::new());
            self.home_view.set_consoles(Vec::new());
            self.set_consoles_loading(false);
            self.remote_view.set_offering_unavailable(false, None);
            self.remote_view.set_error(Some(tr(
                "No se pudo contactar con Remote Play. Revisa tu conexión y vuelve a intentarlo.",
                "Could not reach Remote Play. Check your connection and try again.",
                "Não foi possível contatar o Remote Play. Verifique sua conexão e tente novamente.",
            )));
        } else {
            self.remote_has_consoles.set(false);
            self.remote_view.set_consoles(Vec::new());
            self.home_view.set_consoles(Vec::new());
            self.remote_view.set_error(None);
            self.set_consoles_loading(false);
            self.remote_view.set_offering_unavailable(
                true,
                Some(tr(
                    "Inicia sesión con una cuenta que tenga consolas vinculadas o activa Remote Play en tu consola.",
                    "Sign in with an account that has linked consoles or enable Remote Play on your console.",
                    "Entre com uma conta que tenha consoles vinculados ou ative o Remote Play no seu console.",
                )),
            );
        }

        // Worker 3: Cloud Gaming catalog.
        if let (Some(token), Some(host)) =
            (session.xcloud_token.clone(), session.xcloud_host.clone())
        {
            self.library_view.set_entitlement_missing(false);
            self.set_cloud_loading(true);
            self.library_view.set_error(None);
            let tx = tx.clone();
            let locale = config.sanitized_locale();
            let force_1080p = matches!(
                config.stream_resolution,
                StreamResolution::P1080 | StreamResolution::P1080Hq
            );
            let bypass_ip = config.resolved_bypass_ip();
            let empty = !self.cloud_has_titles.get();
            thread::spawn(move || {
                let client =
                    XboxApiClient::new(host, token, locale, force_1080p).with_bypass_ip(bypass_ip);
                let first = |titles| tx.send(UiMessage::FirstTitles { generation, titles });
                let first: Option<&(dyn Fn(Vec<CloudTitle>) + Sync)> =
                    if empty { Some(&first) } else { None };
                let result = client.list_cloud_titles_with_status(first);
                tx.send(UiMessage::CloudTitles { generation, result });
            });
        } else {
            let network_error = session.xcloud_token.is_none() && session.xcloud_network_error;
            if network_error && self.cloud_has_titles.get() {
                self.set_cloud_loading(false);
                self.library_view.set_offline_cached(true);
                return;
            }
            self.cloud_has_titles.set(false);
            self.library_view.set_titles(Rc::default());
            self.home_view.set_titles(Rc::default());
            self.library_view.set_entitlement_missing(!network_error);
            self.set_cloud_loading(false);
            self.library_view.set_error(network_error.then(|| {
                tr(
                    "No se pudo contactar con Cloud Gaming. Revisa tu conexión y vuelve a intentarlo.",
                    "Could not reach Cloud Gaming. Check your connection and try again.",
                    "Não foi possível contatar o Cloud Gaming. Verifique sua conexão e tente novamente.",
                )
            }));
            let (title, text) = if network_error {
                (
                    tr(
                        "No hay conexión con Xbox",
                        "Cannot reach Xbox",
                        "Sem conexão com o Xbox",
                    ),
                    tr(
                        "Revisa tu internet y vuelve a intentarlo.",
                        "Check your internet and try again.",
                        "Verifique sua internet e tente novamente.",
                    ),
                )
            } else {
                library::cloud_unavailable_text()
            };
            self.home_view
                .set_problem(Some((title.to_string(), text.to_string())));
            self.library_view.set_hydration_warning(None);
            self.library_view.set_offline_cached(false);
        }
    }

    fn handle_play_title(self: &Rc<Self>, title: CloudTitle) {
        let display_name = if title.name.trim().is_empty() {
            title.title_id.clone()
        } else {
            title.name.clone()
        };
        self.launch_target(ActiveTarget {
            kind: StreamKind::Cloud,
            target_id: title.title_id,
            display_name,
        });
    }

    fn handle_console(self: &Rc<Self>, console: ConsoleInfo) {
        let display_name = remote::display_console_name(&console);
        self.backdrop.set_scene(home::console_scene(&console));
        self.launch_target(ActiveTarget {
            kind: StreamKind::Home,
            target_id: console.server_id,
            display_name,
        });
    }

    fn launch_target(self: &Rc<Self>, target: ActiveTarget) {
        let session = self.session.borrow().clone();
        if session.is_none() && !auth::has_saved_tokens() {
            self.show_toast(tr(
                "Inicia sesión para poder jugar.",
                "Sign in to play.",
                "Entre para poder jogar.",
            ));
            return;
        }
        let connecting = self.current_page.get() == "player"
            && !self.player_view.is_streaming()
            && !self.stream_failed_seen.get();
        let duplicate = is_duplicate_launch(
            self.active_target
                .borrow()
                .as_ref()
                .map(|active| (active.kind, active.target_id.as_str())),
            (target.kind, target.target_id.as_str()),
            connecting,
        );
        if duplicate {
            return;
        }
        let generation = self.stream_gen.get().wrapping_add(1);
        self.stream_gen.set(generation);
        self.active_target.replace(Some(target.clone()));
        self.stop_active_stream_async();
        renew_frame_slot(&self.frame_slot);
        self.exit_armed_at.set(None);
        self.stream_failed_seen.set(false);
        self.show_page("player");
        self.live.set(false);
        self.sync_pad();
        self.sync_awake();
        self.backdrop.set_visible(true);
        self.backdrop.set_dim(LAUNCH_DIM);
        self.player_view.begin(target.kind, &target.display_name);
        self.player_view.set_settings_open(false);
        let hud_visible = self.config.borrow().show_stats_hud;
        self.player_view.set_hud_visible(hud_visible);

        let Some(session) = session else {
            // It starts by itself as soon as the account signs in.
            self.pending_launch.replace(Some((generation, target)));
            if !self.consoles_loading.get() {
                self.set_consoles_loading(true);
                self.restore_session();
            }
            return;
        };

        if needs_offering_refresh(&session, target.kind, unix_now()) {
            let auth_coord = self.auth_coord.clone();
            let auth_generation = self.auth_coord.generation();
            let config = self.config.borrow().clone();
            let bypass_ip = config.resolved_bypass_ip();
            let preferred_region = config.preferred_region;
            let tx = self.ui_tx.clone();
            let worker_target = target.clone();
            thread::spawn(move || {
                let result = auth_coord.authenticate_from_store_checked(
                    auth_generation,
                    bypass_ip.as_deref(),
                    &preferred_region,
                );
                tx.send(UiMessage::OfferingRefreshForLaunch {
                    stream_gen: generation,
                    target: worker_target,
                    result,
                });
            });
            return;
        }

        self.start_stream_controller(generation, target, session);
    }

    fn start_stream_controller(
        self: &Rc<Self>,
        generation: u64,
        target: ActiveTarget,
        session: AuthSession,
    ) {
        self.start_when_torn_down(generation, target, session, Instant::now() + TEARDOWN_WAIT);
    }

    /// Lets the previous session finish its `DELETE` before creating a new one,
    /// polling so the GTK thread never blocks.
    fn start_when_torn_down(
        self: &Rc<Self>,
        generation: u64,
        target: ActiveTarget,
        session: AuthSession,
        deadline: Instant,
    ) {
        if generation != self.stream_gen.get() {
            return;
        }
        let busy = self
            .teardown_handle
            .borrow()
            .as_ref()
            .is_some_and(|handle| !handle.is_finished());
        if busy && Instant::now() < deadline {
            let weak = Rc::downgrade(self);
            glib::timeout_add_local_once(TEARDOWN_POLL, move || {
                if let Some(state) = weak.upgrade() {
                    state.start_when_torn_down(generation, target, session, deadline);
                }
            });
            return;
        }
        let config = self.config.borrow().clone();
        let api = match build_stream_api(&session, target.kind, &config) {
            Ok(api) => api,
            Err(message) => {
                let failure = StreamFailure {
                    stage: ConnectStage::Session,
                    code: "api_unavailable",
                    detail: message,
                    retryable: true,
                };
                self.fail_current_stream(&failure);
                return;
            }
        };
        let frame_slot = Arc::clone(&self.frame_slot.borrow());
        let tx = self.ui_tx.clone();
        let present = Arc::new(move |frame: VideoFrame| {
            if let Ok(mut slot) = frame_slot.lock() {
                let keep = usize::from(frame.in_turn);
                while slot.len() > keep {
                    slot.pop_front();
                    smooth::note_dropped();
                }
                slot.push_back(frame);
            }
            wake_ui();
        });
        let smoother = smooth::Smoother::start(present.clone());
        let on_event: Arc<dyn Fn(StreamEvent) + Send + Sync + 'static> =
            Arc::new(move |event: StreamEvent| match event {
                StreamEvent::Frame(frame) => {
                    if let Some(frame) = smoother.take(frame) {
                        present(frame);
                    }
                }
                other => {
                    tx.send(UiMessage::StreamEvent {
                        generation,
                        event: other,
                    });
                }
            });
        if target.kind == StreamKind::Cloud {
            let region = session.resolved_region.as_deref().unwrap_or_default();
            self.player_view.set_server(region);
        }
        let msal_lpt = session.msal_lpt.clone();
        match StreamController::start(
            api,
            target.kind,
            target.target_id,
            msal_lpt,
            config,
            Arc::clone(&self.gamepad),
            on_event,
        ) {
            Ok(controller) => {
                if generation == self.stream_gen.get() {
                    *self.active_stream.borrow_mut() = Some(controller);
                } else {
                    self.spawn_teardown(controller);
                }
            }
            Err(message) => {
                let failure = StreamFailure {
                    stage: ConnectStage::Session,
                    code: "stream_start_failed",
                    detail: message,
                    retryable: true,
                };
                self.fail_current_stream(&failure);
            }
        }
    }

    fn stop_active_stream_async(&self) {
        self.close_text_box();
        let controller = self.active_stream.borrow_mut().take();
        if let Some(controller) = controller {
            self.spawn_teardown(controller);
        }
        renew_frame_slot(&self.frame_slot);
        self.gamepad.stop_all_rumble();
    }

    /// Stops a controller off the GTK thread, chaining any earlier teardown so
    /// that one handle covers every session still closing.
    fn spawn_teardown(&self, controller: StreamController) {
        controller.request_stop();
        let previous = self.teardown_handle.borrow_mut().take();
        let handle = thread::spawn(move || {
            let mut controller = controller;
            controller.stop();
            if let Some(previous) = previous {
                let _ = previous.join();
            }
        });
        *self.teardown_handle.borrow_mut() = Some(handle);
    }

    fn handle_player_action(self: &Rc<Self>, action: PlayerAction) {
        match action {
            PlayerAction::Cancel | PlayerAction::Disconnect | PlayerAction::Back => {
                self.leave_player();
            }
            PlayerAction::Retry => {
                let target = self.active_target.borrow().clone();
                if let Some(target) = target {
                    self.launch_target(target);
                }
            }
            PlayerAction::OpenLog => self.open_stream_log(),
            PlayerAction::CopyLog => self.copy_stream_log(),
            PlayerAction::ToggleHud => self.toggle_hud(),
            PlayerAction::ToggleMicrophone => self.toggle_microphone(),
            PlayerAction::WriteToConsole => self.write_to_console(String::new()),
            PlayerAction::ToggleFullscreen => self.toggle_fullscreen(),
            PlayerAction::Settings => self.open_settings(),
            PlayerAction::Keyframe => {
                let requested = {
                    let stream = self.active_stream.borrow();
                    match stream.as_ref() {
                        Some(controller) => {
                            controller.request_keyframe();
                            true
                        }
                        None => false,
                    }
                };
                if requested {
                    self.show_toast(tr(
                        "Refrescando la imagen",
                        "Refreshing the picture",
                        "Atualizando a imagem",
                    ));
                }
            }
        }
    }

    fn leave_player(self: &Rc<Self>) {
        let generation = self.stream_gen.get().wrapping_add(1);
        self.stream_gen.set(generation);
        self.stop_active_stream_async();
        self.active_target.borrow_mut().take();
        self.exit_armed_at.set(None);
        self.player_view.reset();
        self.return_to_dashboard();
    }

    fn return_to_dashboard(self: &Rc<Self>) {
        self.live.set(false);
        self.backdrop.set_visible(true);
        self.backdrop.set_dim(0.0);
        if self.recents_changed.replace(false) {
            self.home_view.set_recents(self.recents.borrow().clone());
            self.home_from_library.set(false);
        }
        self.show_page(self.last_dashboard_page.get());
        self.focus_page();
        self.sync_pad();
        self.sync_awake();
        if self.pending_session_refresh.replace(false) {
            self.refresh_session_background();
        }
    }

    fn show_page(&self, page: &'static str) {
        self.current_page.set(page);
        self.main_stack.set_visible_child_name(page);
        let is_dashboard = self.on_dashboard();
        self.topbar.set_visible(is_dashboard);
        self.render_missing_banner();
        if is_dashboard {
            self.last_dashboard_page.set(page);
        }
        for (button, name) in [
            (&self.home_tab, "home"),
            (&self.library_tab, "cloud"),
            (&self.consoles_tab, "remote"),
        ] {
            if name == page {
                button.add_css_class("current");
            } else {
                button.remove_css_class("current");
            }
        }
        self.home_view.set_active(page == "home");
        match page {
            "login" => self
                .backdrop
                .set_scene(Scene::Console(ConsoleModel::SeriesX, true)),
            "cloud" => {
                self.home_from_library.set(false);
                self.backdrop.set_scene(Scene::Plain);
                self.library_view.request_visible_covers();
            }
            "remote" => self.backdrop.set_scene(Scene::Plain),
            // Home sets its own, and a launch keeps what was behind it.
            _ => {}
        }
        self.render_pad_hint();
        self.update_clock();
    }

    fn logout(self: &Rc<Self>) {
        let clear_result = self.auth_coord.clear();
        let dashboard_gen = self.dashboard_gen.get().wrapping_add(1);
        self.dashboard_gen.set(dashboard_gen);
        self.cancel_covers();
        let stream_gen = self.stream_gen.get().wrapping_add(1);
        self.stream_gen.set(stream_gen);
        self.stop_active_stream_async();
        self.session.borrow_mut().take();
        self.device_prompt.borrow_mut().take();
        self.active_target.borrow_mut().take();
        self.cloud_has_titles.set(false);
        self.remote_has_consoles.set(false);
        self.recents.borrow_mut().clear();
        self.recents_changed.set(false);
        self.pending_session_refresh.set(false);
        self.pending_launch.take();
        recents::forget();
        catalog::forget();
        self.home_view.reset();
        self.library_view.set_partial(false);
        self.library_view.release_covers();
        self.library_view.set_titles(Rc::default());
        self.set_cloud_loading(false);
        self.library_view.set_error(None);
        self.library_view.set_hydration_warning(None);
        self.library_view.set_offline_cached(false);
        self.library_view.set_entitlement_missing(false);
        self.remote_view.set_consoles(Vec::new());
        self.set_consoles_loading(false);
        self.remote_view.set_error(None);
        self.remote_view.set_offering_unavailable(false, None);
        self.player_view.reset();
        self.live.set(false);
        self.backdrop.set_visible(true);
        self.backdrop.set_dim(0.0);
        self.login_view.reset();
        if let Err(err) = clear_result {
            let prefix = tr(
                "No se pudieron borrar las credenciales guardadas",
                "Could not delete the saved credentials",
                "Não foi possível apagar as credenciais salvas",
            );
            self.login_view.show_error(&format!("{prefix}: {err}"));
        }
        if self.settings_open.get() {
            self.close_settings();
        }
        self.account_popover.popdown();
        self.update_account_header();
        self.show_page("login");
    }

    fn update_account_header(&self) {
        let session = self.session.borrow();
        let name = session
            .as_ref()
            .and_then(|session| session.gamertag.clone())
            .unwrap_or_else(|| tr("Cuenta Xbox", "Xbox account", "Conta Xbox").to_string());
        let region = session
            .as_ref()
            .and_then(|session| session.resolved_region.as_deref())
            .map(str::trim)
            .filter(|region| !region.is_empty())
            .map(|region| format!("{} {region}", tr("Servidor", "Server", "Servidor")));
        let initial = name.chars().next().map(|first| first.to_uppercase());
        self.account_initial
            .set_text(&initial.map(|first| first.to_string()).unwrap_or_default());
        self.popover_gamertag.set_text(&name);
        self.popover_region.set_visible(region.is_some());
        self.popover_region.set_text(&region.unwrap_or_default());
    }

    fn render_missing_banner(&self) {
        let diagnostics = self.diagnostics.borrow();
        if !should_show_missing_banner(
            self.current_page.get(),
            !diagnostics.missing_packages.is_empty(),
        ) {
            self.missing_banner.set_visible(false);
            return;
        }
        let prefix = tr(
            "Faltan componentes de vídeo. Instálalos con",
            "Some video components are missing. Install them with",
            "Faltam componentes de vídeo. Instale com",
        );
        let text = format!(
            "{prefix}: {}",
            crate::packages::install_command(&diagnostics.missing_packages)
        );
        self.missing_banner.set_text(&text);
        self.missing_banner.set_visible(true);
    }

    fn refresh_labels(&self) {
        self.home_tab.set_label(tr("Inicio", "Home", "Início"));
        self.library_tab
            .set_label(tr("Biblioteca", "Library", "Biblioteca"));
        self.consoles_tab
            .set_label(tr("Consolas", "Consoles", "Consoles"));
        for (button, text) in [
            (
                self.search_button.upcast_ref::<gtk4::Widget>(),
                tr("Buscar (Ctrl+F)", "Search (Ctrl+F)", "Buscar (Ctrl+F)"),
            ),
            (
                self.settings_button.upcast_ref(),
                tr("Ajustes (F9)", "Settings (F9)", "Ajustes (F9)"),
            ),
            (
                self.account_button.upcast_ref(),
                tr("Tu cuenta", "Your account", "Sua conta"),
            ),
        ] {
            button.set_tooltip_text(Some(text));
            button.update_property(&[gtk4::accessible::Property::Label(text)]);
        }
        self.reload_account_button
            .set_label(tr("Recargar", "Reload", "Recarregar"));
        self.logout_popover_button
            .set_label(tr("Cerrar sesión", "Sign out", "Sair"));
        self.login_view.refresh_labels();
        self.home_view.refresh_labels();
        self.library_view.refresh_labels();
        self.remote_view.refresh_labels();
        self.player_view
            .set_microphone_shortcut(self.microphone_shortcut().label());
        self.player_view.refresh_labels();
        self.settings_view.refresh_labels();
        self.text_box.refresh_labels();
        self.update_account_header();
        self.render_missing_banner();
        self.render_pad_hint();
    }

    fn ask_text(self: &Rc<Self>, request: TextRequest) {
        if !self.player_view.is_streaming() {
            return;
        }
        // The game only waits for the last text it asked for.
        if self.text_box.is_open() {
            self.answer_text(None);
        }
        self.main_box.set_can_focus(false);
        self.settings_root.set_can_focus(false);
        let dictation = DictationChoice::from_config(&self.config.borrow());
        self.text_box.open(request, dictation);
        self.sync_pad();
    }

    /// The player's own console never asks for a text, so the player opens the box.
    fn can_write_to_console(&self) -> bool {
        let home = |target: &ActiveTarget| target.kind == StreamKind::Home;
        self.current_page.get() == "player"
            && self.player_view.is_streaming()
            && !self.settings_open.get()
            && !self.text_box.is_open()
            && self.active_target.borrow().as_ref().is_some_and(home)
    }

    fn write_to_console(self: &Rc<Self>, text: String) {
        if !self.can_write_to_console() {
            return;
        }
        self.ask_text(TextRequest {
            id: CONSOLE_TEXT_ID.to_string(),
            title: tr(
                "Escribe en tu Xbox",
                "Type on your Xbox",
                "Escreva no seu Xbox",
            )
            .to_string(),
            description: tr(
                "Abre primero el teclado en la consola. El texto aparecerá ahí.",
                "Open the keyboard on the console first. The text will show up there.",
                "Abra primeiro o teclado no console. O texto vai aparecer lá.",
            )
            .to_string(),
            text,
            max_length: 0,
        });
    }

    fn send_to_console(self: &Rc<Self>, text: String) {
        let target = self.active_target.borrow().clone();
        let Some(target) = target.filter(|_| !text.trim().is_empty()) else {
            return;
        };
        self.show_toast(tr(
            "Enviando a tu Xbox…",
            "Sending to your Xbox…",
            "Enviando para o seu Xbox…",
        ));
        let auth_coord = self.auth_coord.clone();
        let auth_generation = auth_coord.generation();
        let stream_gen = self.stream_gen.get();
        let tx = self.ui_tx.clone();
        thread::spawn(move || {
            let failed = |trace: String| Delivery {
                outcome: Outcome::Offline,
                trace: format!("sign-in: {trace}"),
            };
            let delivery = match auth_coord.console_authorization(auth_generation) {
                Ok(Some(authorization)) => {
                    console_text::write(&authorization, &target.target_id, &text)
                }
                Ok(None) => return,
                Err(err) => failed(err),
            };
            tx.send(UiMessage::ConsoleText {
                stream_gen,
                text,
                delivery,
            });
        });
    }

    fn show_console_text(self: &Rc<Self>, text: String, delivery: &Delivery) {
        if let Some(controller) = self.active_stream.borrow().as_ref() {
            controller.note(&format!(
                "console text: {:?}; {}",
                delivery.outcome, delivery.trace
            ));
        }
        self.show_toast(match delivery.outcome {
            Outcome::Written => tr(
                "Texto enviado a tu Xbox",
                "Text sent to your Xbox",
                "Texto enviado para o seu Xbox",
            ),
            Outcome::Unconfirmed => tr(
                "Texto enviado, pero tu Xbox no ha confirmado que lo escribiera",
                "Text sent, but your Xbox has not confirmed that it wrote it",
                "Texto enviado, mas o seu Xbox não confirmou que o escreveu",
            ),
            Outcome::Refused => tr(
                "Tu Xbox no aceptó el texto. ¿Está abierto el teclado en la consola?",
                "Your Xbox did not take the text. Is the keyboard open on the console?",
                "O seu Xbox não aceitou o texto. O teclado está aberto no console?",
            ),
            Outcome::Offline => tr(
                "No se pudo enviar el texto. Revisa tu conexión y prueba otra vez.",
                "The text could not be sent. Check your connection and try again.",
                "Não foi possível enviar o texto. Verifique sua conexão e tente de novo.",
            ),
        });
        // What was said should not have to be said again.
        if matches!(delivery.outcome, Outcome::Refused | Outcome::Offline) {
            self.write_to_console(text);
        }
    }

    fn answer_text(self: &Rc<Self>, text: Option<String>) {
        let Some(id) = self.close_text_box() else {
            return;
        };
        if id == CONSOLE_TEXT_ID {
            if let Some(text) = text {
                self.send_to_console(text);
            }
            return;
        }
        if let Some(controller) = self.active_stream.borrow().as_ref() {
            controller.answer_text(&id, text.as_deref());
        }
    }

    /// Hides the box without telling the game, and returns what it asked.
    fn close_text_box(&self) -> Option<String> {
        if !self.text_box.is_open() {
            return None;
        }
        self.settings_root.set_can_focus(true);
        self.main_box.set_can_focus(!self.settings_open.get());
        if self.settings_open.get() {
            self.settings_view.focus_initial();
        } else {
            self.player_view.focus_video();
        }
        let id = self.text_box.close();
        self.sync_pad();
        id
    }

    fn toggle_settings(self: &Rc<Self>) {
        if self.text_box.is_open() {
            return;
        }
        if self.settings_open.get() {
            self.request_close_settings();
        } else {
            self.open_settings();
        }
    }

    /// Closing from the keyboard or the corner button warns once about unsaved changes.
    fn request_close_settings(&self) {
        if self.settings_view.confirm_discard() {
            self.close_settings();
        }
    }

    fn open_settings(self: &Rc<Self>) {
        if self.settings_open.get() {
            return;
        }
        self.settings_open.set(true);
        *self.pre_settings_focus.borrow_mut() = gtk4::prelude::GtkWindowExt::focus(&self.window);
        let config = self.config.borrow().clone();
        self.settings_view.load_config(&config);
        self.settings_root.set_visible(true);
        // Keeps keyboard focus from wandering behind the settings overlay.
        self.main_box.set_can_focus(false);
        self.player_view.set_settings_open(true);
        self.settings_view.focus_initial();
        self.sync_pad();

        let gamepad = Arc::clone(&self.gamepad);
        let tx_gamepads = self.ui_tx.clone();
        thread::spawn(move || {
            gamepad.rescan();
            let names = gamepad.connected_names();
            tx_gamepads.send(UiMessage::GamepadsRescanned { names });
        });
        let tx_microphones = self.ui_tx.clone();
        thread::spawn(move || {
            tx_microphones.send(UiMessage::Microphones(voice::list_microphones()));
        });
        let tx_memory = self.ui_tx.clone();
        thread::spawn(move || {
            let snapshot = sys_opt::measure_self_memory();
            tx_memory.send(UiMessage::MemoryMeasured { snapshot });
        });
    }

    fn close_settings(&self) {
        if !self.settings_open.get() {
            return;
        }
        self.settings_open.set(false);
        self.settings_view.stop_dictation();
        self.settings_root.set_visible(false);
        self.main_box.set_can_focus(true);
        self.player_view.set_settings_open(false);
        self.sync_pad();
        let previous_focus = self.pre_settings_focus.borrow_mut().take();
        // While streaming, returning focus to a toolbar button would keep the
        // toolbar open, so the video takes it instead.
        if self.current_page.get() == "player" && self.player_view.focus_video() {
            return;
        }
        if let Some(widget) = previous_focus {
            if widget.root().is_some() {
                let _ = widget.grab_focus();
            }
        }
    }

    fn handle_settings_action(self: &Rc<Self>, action: SettingsAction) {
        match action {
            SettingsAction::Save(new_config) => {
                if let Err(err) = new_config.save() {
                    let prefix = tr(
                        "No se pudo guardar la configuración",
                        "Could not save configuration",
                        "Não foi possível salvar a configuração",
                    );
                    self.settings_view.set_error(&format!("{prefix}: {err}"));
                    return;
                }
                let old_config = self.config.borrow().clone();
                let auth_changed = auth_config_changed(&old_config, &new_config);
                let signed_in = self.session.borrow().is_some();
                *self.config.borrow_mut() = new_config.clone();
                i18n::activate(new_config.ui_language);
                self.refresh_labels();
                let priority_applied =
                    sys_opt::apply_process_priority(new_config.process_priority).is_ok();
                self.player_view.set_hud_visible(new_config.show_stats_hud);
                if old_config.site_locale != new_config.site_locale {
                    self.home_view.forget_details();
                }
                self.sync_awake();
                if let Some(controller) = self.active_stream.borrow().as_ref() {
                    controller.set_vibration_enabled(new_config.enable_vibration);
                    controller.set_stats_enabled(new_config.show_stats_hud);
                    controller.set_voice_options(&new_config);
                }
                self.close_settings();
                self.show_toast(if priority_applied {
                    tr("Ajustes guardados", "Settings saved", "Ajustes salvos")
                } else {
                    tr(
                        "Ajustes guardados, pero el sistema no permitió cambiar la prioridad.",
                        "Settings saved, but the system did not allow changing the priority.",
                        "Ajustes salvos, mas o sistema não permitiu mudar a prioridade.",
                    )
                });
                if auth_changed && signed_in && auth::has_saved_tokens() {
                    // Renewing now would reload the catalog under the game and
                    // could cancel a launch that is still signing in.
                    if self.current_page.get() == "player" {
                        self.pending_session_refresh.set(true);
                    } else {
                        self.refresh_session_background();
                    }
                }
            }
            SettingsAction::Cancel => self.close_settings(),
            SettingsAction::Close => self.request_close_settings(),
            SettingsAction::Ping => {
                let generation = self.ping_gen.get().wrapping_add(1);
                self.ping_gen.set(generation);
                self.settings_view.set_ping_running(true);
                let tx = self.ui_tx.clone();
                thread::spawn(move || {
                    let results = regions::ping_all_regions(1500);
                    tx.send(UiMessage::PingResults {
                        generation,
                        results,
                    });
                });
            }
            SettingsAction::CancelPing => {
                let generation = self.ping_gen.get().wrapping_add(1);
                self.ping_gen.set(generation);
                self.settings_view.set_ping_running(false);
            }
            SettingsAction::RescanGamepads => {
                let gamepad = Arc::clone(&self.gamepad);
                let tx = self.ui_tx.clone();
                thread::spawn(move || {
                    gamepad.rescan();
                    let names = gamepad.connected_names();
                    tx.send(UiMessage::GamepadsRescanned { names });
                });
            }
            SettingsAction::RefreshMemory => {
                let tx = self.ui_tx.clone();
                thread::spawn(move || {
                    let snapshot = sys_opt::measure_self_memory();
                    tx.send(UiMessage::MemoryMeasured { snapshot });
                });
            }
            SettingsAction::OpenLog => self.open_stream_log(),
            SettingsAction::CopyLog => self.copy_stream_log(),
            SettingsAction::DownloadDictation => self.download_dictation(),
        }
    }

    fn download_dictation(&self) {
        let tx = self.ui_tx.clone();
        speech::download_model(move || tx.send(UiMessage::DictationModel));
    }

    fn open_stream_log(self: &Rc<Self>) {
        let path = media::stream_log_path();
        if !path.exists() {
            self.show_toast(tr(
                "No hay registro de diagnóstico disponible.",
                "No diagnostic log available.",
                "Nenhum registro de diagnóstico disponível.",
            ));
            return;
        }
        if let Err(err) = sys_opt::open_external(path.as_os_str()) {
            let prefix = tr(
                "No se pudo abrir el registro",
                "Could not open the log",
                "Não foi possível abrir o registro",
            );
            self.show_toast(&format!("{prefix}: {err}"));
        }
    }

    fn copy_stream_log(self: &Rc<Self>) {
        match media::sanitized_stream_log() {
            Ok(text) => {
                copy_to_clipboard(&text);
                self.show_toast(tr(
                    "Registro copiado al portapapeles",
                    "Log copied to clipboard",
                    "Registro copiado para a área de transferência",
                ));
            }
            Err(_) => {
                self.show_toast(tr(
                    "No hay registro de diagnóstico disponible.",
                    "No diagnostic log available.",
                    "Nenhum registro de diagnóstico disponível.",
                ));
            }
        }
    }

    /// Says once per run how to reach the app from a game with a controller.
    fn teach_pad_menu(self: &Rc<Self>) {
        if self.gamepad.connected_names().is_empty() || self.pad_menu_taught.replace(true) {
            return;
        }
        self.show_toast(tr(
            "Mantén pulsados Vista y Menú para abrir las opciones con el mando",
            "Hold View and Menu to open the options with the controller",
            "Segure Exibir e Menu para abrir as opções com o controle",
        ));
    }

    fn toggle_hud(self: &Rc<Self>) {
        let enabled = {
            let mut config = self.config.borrow_mut();
            config.show_stats_hud = !config.show_stats_hud;
            let _ = config.save();
            config.show_stats_hud
        };
        self.player_view.set_hud_visible(enabled);
        if let Some(controller) = self.active_stream.borrow().as_ref() {
            controller.set_stats_enabled(enabled);
        }
        self.show_toast(if enabled {
            tr(
                "Estadísticas a la vista",
                "Showing statistics",
                "Mostrando estatísticas",
            )
        } else {
            tr(
                "Estadísticas ocultas",
                "Statistics hidden",
                "Estatísticas ocultas",
            )
        });
    }

    fn microphone_shortcut(&self) -> Shortcut {
        Shortcut::microphone(&self.config.borrow().microphone_shortcut)
    }

    fn toggle_microphone(self: &Rc<Self>) {
        if !self.player_view.is_streaming() {
            return;
        }
        let on = {
            let stream = self.active_stream.borrow();
            let Some(controller) = stream.as_ref() else {
                return;
            };
            let on = !controller.microphone_wanted();
            controller.set_microphone(on);
            on
        };
        if !on {
            // Nothing is sent from this moment, even if closing takes a little.
            self.show_voice(VoiceState::Off);
        }
    }

    fn show_voice(self: &Rc<Self>, voice: VoiceState) {
        if !self.player_view.is_streaming() {
            return;
        }
        let old = self.player_view.voice();
        self.player_view.set_voice(voice);
        let text = match (old, voice) {
            (VoiceState::On { .. }, VoiceState::On { .. })
            | (VoiceState::Off | VoiceState::Failed(_), VoiceState::Off)
            | (_, VoiceState::Opening) => return,
            (_, VoiceState::On { .. }) => {
                tr("Micrófono abierto", "Microphone on", "Microfone ligado")
            }
            (_, VoiceState::Off) => {
                tr("Micrófono cerrado", "Microphone off", "Microfone desligado")
            }
            (_, VoiceState::Failed(VoiceFailure::NoMicrophone)) => tr(
                "No pudimos abrir ningún micrófono. Revisa que esté conectado.",
                "We could not open a microphone. Check that it is connected.",
                "Não conseguimos abrir um microfone. Verifique se está conectado.",
            ),
            (_, VoiceState::Failed(VoiceFailure::Unplugged)) => tr(
                "El micrófono se desconectó",
                "The microphone was disconnected",
                "O microfone foi desconectado",
            ),
            (_, VoiceState::Failed(VoiceFailure::Refused)) => tr(
                "Xbox no aceptó tu voz en esta partida",
                "Xbox did not accept your voice in this game",
                "O Xbox não aceitou sua voz nesta partida",
            ),
        };
        self.show_toast(text);
    }

    fn toggle_fullscreen(&self) {
        if self.window.is_fullscreen() {
            self.window.unfullscreen();
        } else {
            self.window.fullscreen();
        }
    }

    fn toggle_smoothness(self: &Rc<Self>) {
        let enabled = !smooth::is_enabled();
        smooth::set_enabled(enabled);
        self.show_toast(if enabled {
            tr(
                "Fluidez extra activada",
                "Extra smoothness on",
                "Fluidez extra ativada",
            )
        } else {
            tr(
                "Fluidez extra desactivada",
                "Extra smoothness off",
                "Fluidez extra desativada",
            )
        });
    }

    fn show_toast(self: &Rc<Self>, text: &str) {
        if let Some(id) = self.toast_timer.borrow_mut().take() {
            id.remove();
        }
        self.toast_label.set_text(text);
        self.toast_label.set_visible(true);
        let weak = Rc::downgrade(self);
        let id =
            glib::timeout_add_local_once(Duration::from_millis(TOAST_DURATION_MS), move || {
                let Some(state) = weak.upgrade() else {
                    return;
                };
                let _ = state.toast_timer.borrow_mut().take();
                state.toast_label.set_visible(false);
            });
        *self.toast_timer.borrow_mut() = Some(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BypassCountry;
    use crate::types::FramePixels;

    #[test]
    fn needs_offering_refresh_checks_margin_expiry_and_missing() {
        let now = 1_700_000_000_u64;
        let mut session = AuthSession::default();
        // Without a transfer token both kinds refresh before launching.
        assert!(needs_offering_refresh(&session, StreamKind::Home, now));
        assert!(needs_offering_refresh(&session, StreamKind::Cloud, now));
        session.msal_lpt = Some("transfer".to_string());
        assert!(!needs_offering_refresh(&session, StreamKind::Home, now));
        assert!(!needs_offering_refresh(&session, StreamKind::Cloud, now));

        session.xcloud_expires_at = Some(now + 7200);
        session.xhome_expires_at = Some(now + 5401);
        assert!(!needs_offering_refresh(&session, StreamKind::Cloud, now));
        assert!(!needs_offering_refresh(&session, StreamKind::Home, now));

        session.xcloud_expires_at = Some(now + 5401);
        assert!(!needs_offering_refresh(&session, StreamKind::Cloud, now));
        session.xcloud_expires_at = Some(now + 5400);
        assert!(needs_offering_refresh(&session, StreamKind::Cloud, now));
        session.xcloud_expires_at = Some(now - 1);
        assert!(needs_offering_refresh(&session, StreamKind::Cloud, now));

        session.xhome_expires_at = Some(now + 60);
        assert!(needs_offering_refresh(&session, StreamKind::Home, now));
        session.xhome_expires_at = None;
        assert!(!needs_offering_refresh(&session, StreamKind::Home, now));
    }

    #[test]
    fn offering_expired_only_counts_offerings_with_a_token() {
        let now = 1_700_000_000_u64;
        let mut session = AuthSession {
            xcloud_expires_at: Some(now - 1),
            ..AuthSession::default()
        };
        assert!(!offering_expired(&session, now));
        session.xcloud_token = Some("token".to_string());
        assert!(offering_expired(&session, now));
        session.xcloud_expires_at = Some(now + 121);
        assert!(!offering_expired(&session, now));
        session.xcloud_expires_at = None;
        assert!(!offering_expired(&session, now));
        session.xhome_token = Some("token".to_string());
        session.xhome_expires_at = Some(now + 120);
        assert!(offering_expired(&session, now));
    }

    #[test]
    fn escape_needs_two_presses_only_while_streaming() {
        assert!(esc_leaves_stream(false, None));
        assert!(!esc_leaves_stream(true, None));
        assert!(esc_leaves_stream(true, Some(2399)));
        assert!(!esc_leaves_stream(true, Some(2400)));
    }

    #[test]
    fn renewed_frame_slot_ignores_late_frames() {
        let slot: RefCell<FrameSlot> = RefCell::default();
        let old = Arc::clone(&slot.borrow());
        renew_frame_slot(&slot);
        old.lock().expect("old slot").push_back(VideoFrame {
            width: 1,
            height: 1,
            pixels: FramePixels::Bgrx {
                stride: 4,
                bytes: glib::Bytes::from_static(&[0; 4]),
            },
            arrived: None,
            made: None,
            number: 0,
            in_turn: false,
        });
        assert!(slot.borrow().lock().expect("new slot").is_empty());
    }

    #[test]
    fn missing_banner_is_hidden_on_the_player() {
        assert!(!should_show_missing_banner("player", true));
        assert!(!should_show_missing_banner("player", false));
        for page in ["login", "home", "cloud", "remote"] {
            assert!(should_show_missing_banner(page, true));
            assert!(!should_show_missing_banner(page, false));
        }
    }

    #[test]
    fn compact_width_starts_below_900() {
        assert!(is_compact_width(899));
        assert!(!is_compact_width(900));
        assert!(!is_compact_width(0));
    }

    #[test]
    fn duplicate_launch_is_ignored() {
        let halo = (StreamKind::Cloud, "halo");
        assert!(is_duplicate_launch(Some(halo), halo, true));
        assert!(!is_duplicate_launch(Some(halo), halo, false));
        assert!(!is_duplicate_launch(None, halo, true));
        assert!(!is_duplicate_launch(
            Some(halo),
            (StreamKind::Home, "halo"),
            true
        ));
        assert!(!is_duplicate_launch(
            Some(halo),
            (StreamKind::Cloud, "forza"),
            true
        ));
    }

    #[test]
    fn auth_config_changed_compares_auth_fields_only() {
        let base = AppConfig::default();

        let mut non_auth = base.clone();
        non_auth.show_stats_hud = !base.show_stats_hud;
        non_auth.enable_vibration = !base.enable_vibration;
        assert!(!auth_config_changed(&base, &non_auth));

        let mut bypass = base.clone();
        bypass.bypass_country = if base.bypass_country == BypassCountry::Off {
            BypassCountry::Us
        } else {
            BypassCountry::Off
        };
        assert!(auth_config_changed(&base, &bypass));

        let mut region = base.clone();
        region.preferred_region = format!("{}other", base.preferred_region);
        assert!(auth_config_changed(&base, &region));

        let mut locale = base.clone();
        locale.site_locale = if base.site_locale == "en-US" {
            "es-ES".to_string()
        } else {
            "en-US".to_string()
        };
        assert!(auth_config_changed(&base, &locale));
    }

    #[test]
    fn shortcut_repeat_guard_blocks_only_held_keys() {
        let mut guard = ShortcutRepeatGuard::default();
        assert!(guard.on_press(75));
        assert!(!guard.on_press(75));
        assert!(guard.on_press(95));
        guard.on_release(75);
        assert!(guard.on_press(75));
        assert!(!guard.on_press(95));
        guard.clear();
        assert!(guard.on_press(75));
        assert!(guard.on_press(95));
    }

    #[test]
    fn failed_stream_ignores_late_events_but_not_disconnect() {
        let late = [
            StreamEvent::Connected,
            StreamEvent::Progress(ConnectStage::Video),
            StreamEvent::Connecting("late".to_string()),
            StreamEvent::Stats(Default::default()),
        ];
        for event in &late {
            assert!(should_ignore_stream_event_after_failure(true, event));
            assert!(!should_ignore_stream_event_after_failure(false, event));
        }
        assert!(!should_ignore_stream_event_after_failure(
            true,
            &StreamEvent::Disconnected
        ));
    }

    fn session_with_cloud(expires_at: u64) -> AuthSession {
        AuthSession {
            resolved_region: Some("eastus".to_string()),
            xcloud_token: Some("old".to_string()),
            xcloud_host: Some("https://cloud.example.com".to_string()),
            xcloud_expires_at: Some(expires_at),
            ..AuthSession::default()
        }
    }

    #[test]
    fn merge_keeps_a_valid_offering_on_network_error() {
        let now = 1_700_000_000_u64;
        let previous = session_with_cloud(now + 3600);
        let refreshed = AuthSession {
            xcloud_network_error: true,
            ..AuthSession::default()
        };
        let merged = merge_refreshed_session(Some(&previous), refreshed, now);
        assert_eq!(merged.xcloud_token.as_deref(), Some("old"));
        assert_eq!(merged.xcloud_host, previous.xcloud_host);
        assert_eq!(merged.xcloud_expires_at, Some(now + 3600));
        assert_eq!(merged.resolved_region.as_deref(), Some("eastus"));
        assert!(!merged.xcloud_network_error);
    }

    #[test]
    fn merge_drops_an_expired_offering() {
        let now = 1_700_000_000_u64;
        let previous = session_with_cloud(now + RELOAD_REFRESH_MARGIN_SECS);
        let refreshed = AuthSession {
            xcloud_network_error: true,
            ..AuthSession::default()
        };
        let merged = merge_refreshed_session(Some(&previous), refreshed, now);
        assert!(merged.xcloud_token.is_none());
        assert!(merged.xcloud_network_error);
    }

    #[test]
    fn merge_prefers_a_fresh_token_and_respects_rejections() {
        let now = 1_700_000_000_u64;
        let previous = session_with_cloud(now + 3600);
        let fresh = AuthSession {
            xcloud_token: Some("new".to_string()),
            ..AuthSession::default()
        };
        let merged = merge_refreshed_session(Some(&previous), fresh, now);
        assert_eq!(merged.xcloud_token.as_deref(), Some("new"));
        let rejected = merge_refreshed_session(Some(&previous), AuthSession::default(), now);
        assert!(rejected.xcloud_token.is_none());
    }

    #[test]
    fn offering_expired_retries_network_errors() {
        let now = 1_700_000_000_u64;
        let cloud = AuthSession {
            xcloud_network_error: true,
            ..AuthSession::default()
        };
        let home = AuthSession {
            xhome_network_error: true,
            ..AuthSession::default()
        };
        assert!(offering_expired(&cloud, now));
        assert!(offering_expired(&home, now));
        assert!(!offering_expired(&AuthSession::default(), now));
    }
}
