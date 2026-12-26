//! Moving around the app with a controller.
//!
//! A thread turns controller states into [`PadAction`]s, and only while the app
//! has the controller: during a game it belongs to the game until View and Menu
//! are held. With nothing pressed the thread sleeps.

use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use gtk4::prelude::*;
use gtk4::{gdk, glib, DirectionType, Label, Popover, ScrolledWindow, SpinButton, SpinType, Text};

use super::shelf::Shelf;
use super::{AppState, UiMessage, UI_STATE};
use crate::gamepad::GamepadManager;
use crate::i18n::tr;
use crate::stop::StopFlag;
use crate::types::GamepadState;

const REPEAT_DELAY: Duration = Duration::from_millis(380);
const REPEAT_EVERY: Duration = Duration::from_millis(110);
const SCROLL_EVERY: Duration = Duration::from_millis(16);
/// Pixels per scroll step with the stick all the way.
const SCROLL_STEP: f32 = 22.0;
const SCROLL_DEADZONE: f32 = 0.2;
/// The stick counts as pushed past the first value and as released below the
/// second, so resting near the edge does not chatter.
const STICK_PUSH: f32 = 0.55;
const STICK_RELEASE: f32 = 0.35;
/// Sticks report far faster than anything on screen can move.
const PACE: Duration = Duration::from_millis(8);
const NO_WATCH_RESCAN: Duration = Duration::from_secs(5);
const REST: Duration = Duration::from_secs(3600);
/// How long the screen stays awake after the controller was last used. The
/// desktop does not count a controller as activity.
const AWAKE_AFTER_USE: Duration = Duration::from_secs(120);
/// Pointer travel that brings the mouse back.
const POINTER_TRAVEL: f64 = 4.0;

const TABS: [&str; 3] = ["home", "cloud", "remote"];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PadAction {
    Move(DirectionType),
    Accept,
    Back,
    Search,
    Refresh,
    Settings,
    Fullscreen,
    /// Previous (-1) or next (1) section.
    Section(i32),
    /// Previous (-1) or next (1) page of games.
    Page(i32),
    /// Pixels, down is positive.
    Scroll(f32),
}

type IsDown = fn(&GamepadState) -> bool;

const TRIGGER_PRESSED: f32 = 0.5;

/// Buttons that act once per press.
const BUTTONS: [(IsDown, PadAction); 10] = [
    (|pad| pad.a, PadAction::Accept),
    (|pad| pad.b, PadAction::Back),
    (|pad| pad.x, PadAction::Refresh),
    (|pad| pad.y, PadAction::Search),
    (|pad| pad.menu, PadAction::Settings),
    (|pad| pad.view, PadAction::Fullscreen),
    (|pad| pad.lb, PadAction::Section(-1)),
    (|pad| pad.rb, PadAction::Section(1)),
    (|pad| pad.lt > TRIGGER_PRESSED, PadAction::Page(-1)),
    (|pad| pad.rt > TRIGGER_PRESSED, PadAction::Page(1)),
];

/// Turns successive controller states into actions, with auto-repeat.
#[derive(Default)]
struct PadDecoder {
    /// What was down in the last state; `None` before the first one.
    held: Option<[bool; BUTTONS.len()]>,
    direction: Option<DirectionType>,
    repeat_at: Option<Instant>,
    scroll_at: Option<Instant>,
}

impl PadDecoder {
    fn step(&mut self, pads: &[GamepadState], now: Instant) -> Vec<PadAction> {
        let mut actions = Vec::new();
        let down = BUTTONS.map(|(is_down, _)| pads.iter().any(is_down));
        let direction = pads.iter().find_map(|pad| push(pad, self.direction));
        // Whatever is down at first was pressed for something else.
        let Some(before) = self.held.replace(down) else {
            self.direction = direction;
            return actions;
        };
        for (index, (_, action)) in BUTTONS.iter().enumerate() {
            if down[index] && !before[index] {
                actions.push(*action);
            }
        }
        if direction != self.direction {
            self.direction = direction;
            self.repeat_at = direction.map(|_| now + REPEAT_DELAY);
            actions.extend(direction.map(PadAction::Move));
        } else if let (Some(direction), Some(at)) = (direction, self.repeat_at) {
            if now >= at {
                self.repeat_at = Some(now + REPEAT_EVERY);
                actions.push(PadAction::Move(direction));
            }
        }
        let tilt = pads.iter().map(|pad| -pad.ry).fold(0.0f32, |most, tilt| {
            if tilt.abs() > most.abs() {
                tilt
            } else {
                most
            }
        });
        if tilt.abs() < SCROLL_DEADZONE {
            self.scroll_at = None;
        } else if self.scroll_at.is_none_or(|at| now >= at) {
            self.scroll_at = Some(now + SCROLL_EVERY);
            actions.push(PadAction::Scroll(tilt * tilt.abs() * SCROLL_STEP));
        }
        actions
    }

    /// How long nothing will happen by itself.
    fn rest(&self, now: Instant) -> Duration {
        [self.repeat_at, self.scroll_at]
            .into_iter()
            .flatten()
            .min()
            .map_or(REST, |at| at.saturating_duration_since(now))
    }
}

/// Direction of the D-pad, or of the left stick when the D-pad is at rest.
fn push(pad: &GamepadState, held: Option<DirectionType>) -> Option<DirectionType> {
    let dpad = [
        (pad.dpad_up, DirectionType::Up),
        (pad.dpad_down, DirectionType::Down),
        (pad.dpad_left, DirectionType::Left),
        (pad.dpad_right, DirectionType::Right),
    ];
    if let Some((_, direction)) = dpad.iter().find(|(down, _)| *down) {
        return Some(*direction);
    }
    let (direction, amount) = if pad.lx.abs() > pad.ly.abs() {
        if pad.lx > 0.0 {
            (DirectionType::Right, pad.lx)
        } else {
            (DirectionType::Left, -pad.lx)
        }
    } else if pad.ly > 0.0 {
        (DirectionType::Up, pad.ly)
    } else {
        (DirectionType::Down, -pad.ly)
    };
    let limit = if held == Some(direction) {
        STICK_RELEASE
    } else {
        STICK_PUSH
    };
    (amount >= limit).then_some(direction)
}

/// Reads the controllers until dropped.
pub struct PadListener {
    stop: Arc<StopFlag>,
}

impl PadListener {
    pub fn start(
        gamepad: Arc<GamepadManager>,
        on_action: impl Fn(PadAction) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(StopFlag::new());
        let flag = Arc::clone(&stop);
        thread::spawn(move || listen(&gamepad, &flag, on_action));
        Self { stop }
    }
}

impl Drop for PadListener {
    fn drop(&mut self) {
        self.stop.stop();
    }
}

fn listen(gamepad: &GamepadManager, stop: &StopFlag, on_action: impl Fn(PadAction)) {
    // Watched before scanning, so nothing plugged in between is missed.
    let watch = gamepad.watch();
    gamepad.rescan();
    let mut decoder = PadDecoder::default();
    while !stop.is_set() {
        let now = Instant::now();
        for action in decoder.step(&gamepad.snapshot(), now) {
            on_action(action);
        }
        let rest = decoder.rest(Instant::now());
        let blind = watch.is_none() && rest == REST;
        let timeout = if blind { NO_WATCH_RESCAN } else { rest };
        if gamepad.wait_for_change(stop, watch.as_ref(), timeout) || blind {
            gamepad.rescan();
        }
        stop.wait(PACE);
    }
}

impl AppState {
    /// Whether the player is in a game with nothing of the app over it.
    fn in_game(&self) -> bool {
        self.current_page.get() == "player" && self.live.get() && !self.stream_failed_seen.get()
    }

    fn app_has_pad(&self) -> bool {
        !self.in_game()
            || self.settings_open.get()
            || self.pad_menu.get()
            || self.text_box.is_open()
    }

    /// An open menu can take the active state from the window it belongs to.
    fn is_in_front(&self) -> bool {
        self.window.is_active() || self.focused_popover().is_some()
    }

    /// Gives the controller to the app or to the game, whichever is in front.
    pub(super) fn sync_pad(&self) {
        let app = self.app_has_pad();
        self.gamepad.set_app_owner(app);
        let listening = self.pad_listener.borrow().is_some();
        let wanted = app && self.is_in_front();
        if wanted && !listening {
            let tx = self.ui_tx.clone();
            let listener = PadListener::start(Arc::clone(&self.gamepad), move |action| {
                tx.send(UiMessage::Pad(action));
            });
            self.pad_listener.replace(Some(listener));
        } else if !wanted && listening {
            self.pad_listener.take();
        }
    }

    /// Keeps the computer awake while connecting, playing or moving around
    /// with the controller.
    pub(super) fn sync_awake(&self) {
        let playing = self.current_page.get() == "player" && !self.stream_failed_seen.get();
        let wanted =
            self.config.borrow().prevent_sleep && (playing || self.pad_used.get().is_some());
        self.sleep_inhibitor.borrow_mut().set(wanted);
    }

    fn note_pad_use(&self) {
        if self.pad_used.replace(Some(Instant::now())).is_none() {
            self.sync_awake();
            check_pad_use(AWAKE_AFTER_USE);
        }
    }

    /// Follows the hand: focus stays marked with the controller, and the
    /// pointer comes back when the mouse moves.
    pub(super) fn set_pad_mode(&self, on: bool) {
        if self.pad_mode.replace(on) == on {
            return;
        }
        if on {
            self.window.add_css_class("pad");
            self.window.set_cursor_from_name(Some("none"));
        } else {
            self.window.remove_css_class("pad");
            self.window.set_cursor_from_name(None);
        }
        self.render_pad_hint();
    }

    pub(super) fn track_pointer(&self, x: f64, y: f64) {
        // A layout change also reports motion, always at the same place.
        let (last_x, last_y) = self.pad_pointer.get().unwrap_or((x, y));
        let moved = (x - last_x).hypot(y - last_y) >= POINTER_TRAVEL;
        if self.pad_mode.get() && !moved && self.pad_pointer.get().is_some() {
            return;
        }
        self.pad_pointer.set(Some((x, y)));
        if moved {
            self.set_pad_mode(false);
        }
    }

    /// Which buttons do what, on the pages with room for it.
    pub(super) fn render_pad_hint(&self) {
        self.text_box.set_pad_mode(self.pad_mode.get());
        let shown = self.pad_mode.get() && matches!(self.current_page.get(), "home" | "remote");
        self.pad_hint.set_visible(shown);
        if !shown {
            return;
        }
        let hints = [
            ("A", "#6cc24a", tr("Elegir", "Select", "Escolher")),
            ("B", "#ff6b5e", tr("Volver", "Back", "Voltar")),
            ("Y", "#ffc83d", tr("Buscar", "Search", "Buscar")),
            ("LB RB", "#f5f5f5", tr("Secciones", "Sections", "Seções")),
            ("☰", "#f5f5f5", tr("Ajustes", "Settings", "Ajustes")),
        ];
        let markup: Vec<String> = hints
            .iter()
            .map(|(button, color, text)| {
                format!("<span weight=\"bold\" foreground=\"{color}\">{button}</span>  {text}")
            })
            .collect();
        self.pad_hint.set_markup(&markup.join("      "));
    }

    pub(super) fn handle_pad(self: &Rc<Self>, action: PadAction) {
        // Sent before the game took the controller, or before focus was lost.
        if !self.app_has_pad() || !self.is_in_front() {
            return;
        }
        self.note_pad_use();
        self.set_pad_mode(true);
        match action {
            PadAction::Move(direction) => self.pad_move(direction),
            PadAction::Accept => self.pad_accept(),
            PadAction::Back => self.pad_back(),
            PadAction::Section(step) => self.pad_section(step),
            PadAction::Page(step) => {
                if self.can_turn_page() {
                    self.close_popover();
                    self.library_view.turn_page(step);
                }
            }
            PadAction::Scroll(pixels) => self.pad_scroll(pixels),
            PadAction::Fullscreen => self.toggle_fullscreen(),
            PadAction::Settings => {
                self.close_popover();
                self.toggle_settings();
            }
            PadAction::Search if self.text_box.is_open() => self.text_box.dictate(),
            PadAction::Search | PadAction::Refresh => {
                if self.settings_open.get() || !self.on_dashboard() {
                    return;
                }
                self.close_popover();
                if action == PadAction::Search {
                    self.open_search();
                } else {
                    self.request_dashboard_reload();
                }
            }
        }
    }

    /// The bar of the game, reached with View and Menu.
    pub(super) fn open_pad_menu(&self) {
        if !self.in_game() || self.settings_open.get() || self.pad_menu.replace(true) {
            return;
        }
        self.set_pad_mode(true);
        self.player_view.focus_toolbar();
        self.sync_pad();
    }

    /// The controller goes back to the game once the bar loses focus, also
    /// when the mouse or a click took it.
    pub(super) fn track_pad_menu(&self) {
        if self.pad_menu.get()
            && !self.settings_open.get()
            && !(self.in_game() && self.player_view.toolbar_is_focused())
        {
            self.pad_menu.set(false);
            self.sync_pad();
        }
    }

    fn pad_focus(&self) -> Option<gtk4::Widget> {
        gtk4::prelude::GtkWindowExt::focus(&self.window).filter(|widget| widget.is_mapped())
    }

    fn focused_popover(&self) -> Option<Popover> {
        self.pad_focus()?
            .ancestor(Popover::static_type())?
            .downcast()
            .ok()
    }

    /// Returns `true` when one was open.
    fn close_popover(&self) -> bool {
        let popover = self.focused_popover().or_else(|| {
            self.account_popover
                .is_visible()
                .then(|| self.account_popover.clone())
        });
        if let Some(popover) = &popover {
            popover.popdown();
        }
        popover.is_some()
    }

    /// The part of the window that focus must not leave.
    fn pad_area(&self) -> gtk4::Widget {
        if let Some(popover) = self.focused_popover() {
            popover.upcast()
        } else if self.text_box.is_open() {
            self.text_box.root().clone().upcast()
        } else if self.settings_open.get() {
            self.settings_root.clone().upcast()
        } else {
            self.main_box.clone().upcast()
        }
    }

    /// Puts focus where someone would start on the current page.
    pub(super) fn focus_page(&self) {
        if self.text_box.is_open() {
            self.text_box.focus_text();
            return;
        }
        if self.settings_open.get() {
            self.settings_view.focus_initial();
            return;
        }
        let focused = match self.current_page.get() {
            "home" => self.home_view.focus_start(),
            "cloud" => self.library_view.focus_games(),
            "remote" => self.remote_view.focus_first(),
            _ => false,
        };
        if !focused {
            if let Some(page) = self.main_stack.visible_child() {
                let _ = page.child_focus(DirectionType::TabForward);
            }
        }
    }

    fn pad_move(&self, direction: DirectionType) {
        let area = self.pad_area();
        let Some(focus) = self.pad_focus().filter(|focus| focus.is_ancestor(&area)) else {
            self.focus_page();
            return;
        };
        let step = match direction {
            DirectionType::Left => -1,
            DirectionType::Right => 1,
            _ => 0,
        };
        if step != 0 {
            if let Some(shelf) = focus.downcast_ref::<Shelf>() {
                shelf.step_selection(step);
                return;
            }
            let spin = focus
                .ancestor(SpinButton::static_type())
                .and_downcast::<SpinButton>();
            if let Some(spin) = spin {
                let way = if step > 0 {
                    SpinType::StepForward
                } else {
                    SpinType::StepBackward
                };
                spin.spin(way, 1.0);
                return;
            }
        }
        let was_in_bar = focus.is_ancestor(&self.topbar);
        let _ = area.child_focus(direction);
        let reached = self.pad_focus();
        // Text selects itself on focus, which is only useful for typing.
        if let Some(label) = reached.and_downcast_ref::<Label>() {
            label.select_region(0, 0);
        }
        if let Some(text) = focus.downcast_ref::<Text>() {
            text.select_region(0, 0);
        }
        let in_bar = reached.is_some_and(|focus| focus.is_ancestor(&self.topbar));
        if in_bar && !was_in_bar {
            // Up leads to the section on screen, not to whatever is above.
            let page = self.current_page.get();
            let tabs = [&self.home_tab, &self.library_tab, &self.consoles_tab];
            if let Some(index) = TABS.iter().position(|name| *name == page) {
                let _ = tabs[index].grab_focus();
            }
        }
    }

    fn pad_accept(&self) {
        let area = self.pad_area();
        let Some(focus) = self.pad_focus().filter(|focus| focus.is_ancestor(&area)) else {
            self.focus_page();
            return;
        };
        if let Some(shelf) = focus.downcast_ref::<Shelf>() {
            shelf.activate_selected();
        } else if focus.is::<Text>() && self.text_box.is_open() && self.text_box.accept_text() {
            // Sent, or the dictation finished.
        } else if focus.is::<Text>() {
            // There is nothing to type with: go on to what comes next.
            let _ = area.child_focus(DirectionType::Down);
        } else {
            // A drop-down applies the selected row, which arrow keys select as
            // they go and moving the focus does not. Other widgets ignore it.
            let _ = focus.activate_action("listitem.select", Some(&(false, false).to_variant()));
            let _ = focus.activate();
        }
    }

    fn pad_back(self: &Rc<Self>) {
        if self.close_popover() {
            return;
        }
        if self.text_box.is_open() {
            if !self.text_box.cancel_dictation() {
                self.answer_text(None);
            }
        } else if self.settings_open.get() {
            self.request_close_settings();
        } else if self.in_game() {
            self.player_view.focus_video();
            self.track_pad_menu();
        } else if self.current_page.get() == "player" {
            self.leave_player();
        } else if self.go_back() {
            self.focus_page();
        }
    }

    fn pad_section(&self, step: i32) {
        if self.text_box.is_open() {
            return;
        }
        if self.settings_open.get() {
            self.close_popover();
            self.settings_view.step_category(step);
            return;
        }
        let page = self.current_page.get();
        let Some(index) = TABS.iter().position(|name| *name == page) else {
            return;
        };
        self.close_popover();
        let next = (index as i32 + step).clamp(0, TABS.len() as i32 - 1) as usize;
        if next != index {
            self.show_page(TABS[next]);
            self.focus_page();
        }
    }

    fn pad_scroll(&self, pixels: f32) {
        let around_focus = self.pad_focus().and_then(|focus| {
            focus
                .ancestor(ScrolledWindow::static_type())
                .and_downcast::<ScrolledWindow>()
        });
        let scroll = match around_focus {
            Some(scroll) => scroll,
            None if self.settings_open.get() => self.settings_view.scroll_area().clone(),
            None => return,
        };
        let adjustment = scroll.vadjustment();
        adjustment.set_value(adjustment.value() + f64::from(pixels));
    }
}

/// Lets the computer rest again once the controller has been still for a while.
fn check_pad_use(after: Duration) {
    glib::timeout_add_local_once(after, || {
        let Some(state) = UI_STATE.with(|state| state.borrow().upgrade()) else {
            return;
        };
        let still = state.pad_used.get().map_or(REST, |used| used.elapsed());
        if still < AWAKE_AFTER_USE {
            check_pad_use(AWAKE_AFTER_USE - still);
        } else {
            state.pad_used.set(None);
            state.sync_awake();
        }
    });
}

/// Reports pointer motion anywhere in the window to the shell.
pub fn watch_pointer(state: &Rc<AppState>) {
    let motion = gtk4::EventControllerMotion::new();
    motion.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let weak = Rc::downgrade(state);
    motion.connect_motion(move |_, x, y| {
        if let Some(state) = weak.upgrade() {
            state.track_pointer(x, y);
        }
    });
    state.window.add_controller(motion);
    let click = gtk4::GestureClick::new();
    click.set_button(gdk::BUTTON_PRIMARY);
    click.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let weak = Rc::downgrade(state);
    click.connect_pressed(move |_, _, _, _| {
        if let Some(state) = weak.upgrade() {
            state.set_pad_mode(false);
        }
    });
    state.window.add_controller(click);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    fn pad(change: impl Fn(&mut GamepadState)) -> [GamepadState; 1] {
        let mut state = GamepadState::default();
        change(&mut state);
        [state]
    }

    #[test]
    fn buttons_act_once_per_press() {
        let start = Instant::now();
        let mut decoder = PadDecoder::default();
        let idle = pad(|_| {});
        let a = pad(|pad| pad.a = true);
        assert!(decoder.step(&idle, start).is_empty());
        assert_eq!(decoder.step(&a, start), [PadAction::Accept]);
        assert!(decoder.step(&a, at(start, 5_000)).is_empty());
        assert!(decoder.step(&idle, at(start, 5_010)).is_empty());
        assert_eq!(decoder.step(&a, at(start, 5_020)), [PadAction::Accept]);
    }

    #[test]
    fn what_was_held_before_listening_is_ignored() {
        let start = Instant::now();
        let mut decoder = PadDecoder::default();
        let held = pad(|pad| {
            pad.b = true;
            pad.dpad_down = true;
        });
        assert!(decoder.step(&held, start).is_empty());
        assert!(decoder.step(&held, at(start, 2_000)).is_empty());
        assert_eq!(decoder.rest(at(start, 2_000)), REST);
    }

    #[test]
    fn a_held_direction_repeats_after_a_pause() {
        let start = Instant::now();
        let mut decoder = PadDecoder::default();
        let right = pad(|pad| pad.dpad_right = true);
        let moved = [PadAction::Move(DirectionType::Right)];
        decoder.step(&pad(|_| {}), start);
        assert_eq!(decoder.step(&right, start), moved);
        assert_eq!(decoder.rest(start), REPEAT_DELAY);
        assert!(decoder.step(&right, at(start, 200)).is_empty());
        assert_eq!(decoder.step(&right, at(start, 380)), moved);
        assert!(decoder.step(&right, at(start, 400)).is_empty());
        assert_eq!(decoder.step(&right, at(start, 490)), moved);
        decoder.step(&pad(|_| {}), at(start, 500));
        assert_eq!(decoder.rest(at(start, 500)), REST);
    }

    #[test]
    fn the_stick_moves_once_until_it_comes_back() {
        let start = Instant::now();
        let mut decoder = PadDecoder::default();
        decoder.step(&pad(|_| {}), start);
        let up = [PadAction::Move(DirectionType::Up)];
        assert!(decoder.step(&pad(|pad| pad.ly = 0.5), start).is_empty());
        assert_eq!(decoder.step(&pad(|pad| pad.ly = 0.6), start), up);
        assert!(decoder.step(&pad(|pad| pad.ly = 0.4), start).is_empty());
        assert!(decoder.step(&pad(|pad| pad.ly = 0.5), start).is_empty());
        assert!(decoder.step(&pad(|pad| pad.ly = 0.3), start).is_empty());
        assert_eq!(decoder.step(&pad(|pad| pad.ly = 0.6), start), up);
    }

    #[test]
    fn right_stick_scrolls_down_when_pulled_down() {
        let start = Instant::now();
        let mut decoder = PadDecoder::default();
        decoder.step(&pad(|_| {}), start);
        let actions = decoder.step(&pad(|pad| pad.ry = -1.0), start);
        assert_eq!(actions, [PadAction::Scroll(SCROLL_STEP)]);
        assert_eq!(decoder.rest(start), SCROLL_EVERY);
        assert!(decoder.step(&pad(|pad| pad.ry = 0.1), start).is_empty());
        assert_eq!(decoder.rest(start), REST);
    }

    #[test]
    fn any_controller_can_move_around() {
        let start = Instant::now();
        let mut decoder = PadDecoder::default();
        let idle = GamepadState::default();
        let mut second = idle;
        decoder.step(&[idle, second], start);
        second.rb = true;
        assert_eq!(
            decoder.step(&[idle, second], start),
            [PadAction::Section(1)]
        );
    }
}
