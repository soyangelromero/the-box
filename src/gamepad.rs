//! Linux evdev gamepad discovery, polling, and FF_RUMBLE force feedback.
//!
//! Public API is consumed by `media.rs` / `ui.rs` in Wave 2.

#![allow(dead_code)]

use std::ffi::CString;
use std::fs;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use evdev::{
    AbsoluteAxisCode, AttributeSet, Device, FFEffect, FFEffectCode, FFEffectData, FFEffectKind,
    FFReplay, FFTrigger, KeyCode,
};

use crate::stop::{poll, readable, StopFlag};
use crate::types::{GamepadState, VibrationFrame};

/// Maximum number of controllers tracked simultaneously (XInput slot count).
const MAX_GAMEPADS: usize = 4;

/// Per-axis thumbstick deadzone applied before rescaling.
const STICK_DEADZONE: f32 = 0.06;

/// Directory containing Linux input event devices.
const INPUT_DEV_DIR: &str = "/dev/input";

/// udev needs a moment to grant access to a device that just appeared.
const DEVICE_SETTLE: Duration = Duration::from_millis(250);

/// Scan period when the kernel offers no change notifications.
const RESCAN_FALLBACK: Duration = Duration::from_secs(5);

/// How long View and Menu are held during a game to open the app's own bar.
const APP_MENU_HOLD: Duration = Duration::from_millis(800);

/// How often a game looks whether the app has given the controller back.
const GAME_RESUME_CHECK: Duration = Duration::from_millis(100);

/// The controller drives the game.
const OWNER_GAME: u8 = 0;
/// The controller moves around the app and the game sees it at rest.
const OWNER_APP: u8 = 1;
/// Back to the game as soon as every button is up.
const OWNER_RELEASING: u8 = 2;

/// Notices View and Menu held together, once per press.
#[derive(Debug, Default)]
pub struct AppMenuCombo {
    since: Option<Instant>,
    fired: bool,
}

impl AppMenuCombo {
    pub fn step(&mut self, pads: &[GamepadState], now: Instant) -> bool {
        if !pads.iter().any(|pad| pad.view && pad.menu) {
            *self = Self::default();
            return false;
        }
        let since = *self.since.get_or_insert(now);
        if self.fired || now.saturating_duration_since(since) < APP_MENU_HOLD {
            return false;
        }
        self.fired = true;
        true
    }

    /// Whether the buttons are down and still counting.
    pub fn is_pending(&self) -> bool {
        self.since.is_some() && !self.fired
    }
}

/// Tells when controllers are plugged in or out, through `/dev/input`.
pub struct DeviceWatch(OwnedFd);

/// One connected gamepad slot.
struct Slot {
    path: PathBuf,
    name: String,
    device: Device,
    effect: Option<FFEffect>,
    axes: AxisLayout,
    positional: bool,
    /// Shares the device's event queue, so it can be polled without the lock.
    events: Option<Arc<OwnedFd>>,
}

/// Which evdev axes carry the right stick and the triggers. A `None` trigger
/// is only a button (`BTN_TL2`/`BTN_TR2`) on that controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AxisLayout {
    rx: AbsoluteAxisCode,
    ry: AbsoluteAxisCode,
    lt: Option<AbsoluteAxisCode>,
    rt: Option<AbsoluteAxisCode>,
}

/// Bluetooth Xbox pads report triggers as `ABS_BRAKE`/`ABS_GAS` and the right
/// stick as `ABS_Z`/`ABS_RZ`; USB `xpad` uses `ABS_RX`/`ABS_RY` + `ABS_Z`/`ABS_RZ`.
/// Many generic pads have no `ABS_RX`/`ABS_RY` and put the stick on `Z`/`RZ`.
fn axis_layout(has: impl Fn(AbsoluteAxisCode) -> bool) -> AxisLayout {
    use AbsoluteAxisCode as Axis;
    if has(Axis::ABS_GAS) && has(Axis::ABS_BRAKE) {
        let (rx, ry) = if has(Axis::ABS_Z) && has(Axis::ABS_RZ) {
            (Axis::ABS_Z, Axis::ABS_RZ)
        } else {
            (Axis::ABS_RX, Axis::ABS_RY)
        };
        AxisLayout {
            rx,
            ry,
            lt: Some(Axis::ABS_BRAKE),
            rt: Some(Axis::ABS_GAS),
        }
    } else if !(has(Axis::ABS_RX) && has(Axis::ABS_RY)) && has(Axis::ABS_Z) && has(Axis::ABS_RZ) {
        AxisLayout {
            rx: Axis::ABS_Z,
            ry: Axis::ABS_RZ,
            lt: None,
            rt: None,
        }
    } else {
        AxisLayout {
            rx: Axis::ABS_RX,
            ry: Axis::ABS_RY,
            lt: has(Axis::ABS_Z).then_some(Axis::ABS_Z),
            rt: has(Axis::ABS_RZ).then_some(Axis::ABS_RZ),
        }
    }
}

/// Sony and Nintendo drivers name the face buttons by position, so `BTN_WEST`
/// is Xbox X. `xpad` names them by label, which swaps north and west.
fn positional_face_buttons(vendor: u16) -> bool {
    matches!(vendor, 0x054c | 0x057e)
}

/// Digital D-pad state derived from hat axes and alternate button codes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct DpadState {
    up: bool,
    down: bool,
    left: bool,
    right: bool,
}

/// Raw evdev absolute axis triplets `(value, minimum, maximum)`.
#[derive(Debug, Clone, Copy, Default)]
struct RawAxes {
    lx: (i32, i32, i32),
    ly: (i32, i32, i32),
    rx: (i32, i32, i32),
    ry: (i32, i32, i32),
    lt: Option<(i32, i32, i32)>,
    rt: Option<(i32, i32, i32)>,
    hat_x: i32,
    hat_y: i32,
}

/// Manager state protected by a mutex so the handle is `Send + Sync`.
struct ManagerState {
    slots: [Option<Slot>; MAX_GAMEPADS],
}

impl ManagerState {
    fn new() -> Self {
        Self {
            slots: std::array::from_fn(|_| None),
        }
    }
}

/// Discovers, polls, and drives Linux evdev controllers.
pub struct GamepadManager {
    state: Mutex<ManagerState>,
    owner: AtomicU8,
}

impl Default for GamepadManager {
    fn default() -> Self {
        Self::new()
    }
}

impl GamepadManager {
    /// Creates a manager and performs an initial device scan.
    pub fn new() -> Self {
        let manager = Self {
            state: Mutex::new(ManagerState::new()),
            owner: AtomicU8::new(OWNER_GAME),
        };
        manager.rescan();
        manager
    }

    fn lock(&self) -> MutexGuard<'_, ManagerState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Scans `/dev/input/event*` for newly attached gamepads and drops unplugged ones.
    pub fn rescan(&self) {
        // Snapshot known paths, then count free slots and probe devices without the lock held.
        let known_paths: Vec<PathBuf> = {
            let state = self.lock();
            state
                .slots
                .iter()
                .filter_map(|slot| slot.as_ref().map(|entry| entry.path.clone()))
                .collect()
        };
        let live_slots = known_paths.iter().filter(|path| path.exists()).count();
        let free_slots = MAX_GAMEPADS.saturating_sub(live_slots);

        let mut probed: Vec<(PathBuf, String, Device)> = Vec::new();
        if free_slots > 0 {
            if let Ok(entries) = fs::read_dir(INPUT_DEV_DIR) {
                let mut candidates: Vec<PathBuf> = entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| name.starts_with("event"))
                    })
                    .collect();
                candidates.sort();

                for path in candidates {
                    if probed.len() >= free_slots {
                        break;
                    }
                    if known_paths.contains(&path) {
                        continue;
                    }

                    // Skip permission-denied, vanished, or non-gamepad devices silently.
                    let Ok(device) = Device::open(&path) else {
                        continue;
                    };
                    if !is_gamepad(&device) {
                        continue;
                    }
                    let name = device.name().unwrap_or("Xbox Controller").to_string();
                    probed.push((path, name, device));
                }
            }
        }

        let removed: Vec<Slot> = {
            let mut state = self.lock();

            let mut removed = Vec::new();
            for slot in &mut state.slots {
                if slot.as_ref().is_some_and(|entry| !entry.path.exists()) {
                    if let Some(entry) = slot.take() {
                        removed.push(entry);
                    }
                }
            }

            for (path, name, device) in probed {
                if state
                    .slots
                    .iter()
                    .any(|slot| slot.as_ref().is_some_and(|entry| entry.path == path))
                {
                    continue;
                }
                let Some(free_index) = state.slots.iter().position(Option::is_none) else {
                    break;
                };
                let axes = axis_layout(|code| {
                    device
                        .supported_absolute_axes()
                        .is_some_and(|supported| supported.contains(code))
                });
                let positional = positional_face_buttons(device.input_id().vendor());
                let events = device
                    .set_nonblocking(true)
                    .and_then(|()| device.as_fd().try_clone_to_owned())
                    .ok()
                    .map(Arc::new);
                state.slots[free_index] = Some(Slot {
                    axes,
                    positional,
                    path,
                    name,
                    device,
                    effect: None,
                    events,
                });
            }

            removed
        };

        for mut entry in removed {
            stop_slot_effect(&mut entry);
        }
    }

    /// Blocks until a controller reports something, `stop` is set or `timeout`
    /// passes, then empties the event queues. State is read by [`Self::snapshot`].
    pub fn wait_for_input(&self, stop: &StopFlag, timeout: Duration) {
        self.wait_for_change(stop, None, timeout);
    }

    /// Like [`Self::wait_for_input`], and also returns `true` when a controller
    /// may have come or gone and [`Self::rescan`] is due.
    pub fn wait_for_change(
        &self,
        stop: &StopFlag,
        watch: Option<&DeviceWatch>,
        timeout: Duration,
    ) -> bool {
        let queues: Vec<Arc<OwnedFd>> = {
            let state = self.lock();
            state
                .slots
                .iter()
                .flatten()
                .filter_map(|slot| slot.events.clone())
                .collect()
        };
        let mut fds: Vec<libc::pollfd> = queues
            .iter()
            .map(|queue| readable(queue.as_raw_fd()))
            .collect();
        let pads = fds.len();
        fds.extend(watch.map(|watch| readable(watch.0.as_raw_fd())));
        fds.extend(stop.wake_fd().map(readable));
        poll(&mut fds, timeout);
        for entry in &fds[..pads] {
            if entry.revents & libc::POLLIN != 0 {
                drain(entry.fd);
            } else if entry.revents != 0 {
                // Unplugged: avoid spinning until the slot is dropped.
                stop.wait(DEVICE_SETTLE);
            }
        }
        if watch.is_none() || fds[pads].revents & libc::POLLIN == 0 {
            return false;
        }
        // One plug-in is a burst of changes; take them all at once.
        let stopped = stop.wait(DEVICE_SETTLE);
        drain(fds[pads].fd);
        !stopped
    }

    pub fn watch(&self) -> Option<DeviceWatch> {
        watch_input_dir().map(DeviceWatch)
    }

    /// Gives the controllers to the app or back to the game. Buttons still
    /// down when the app lets go do not reach the game.
    pub fn set_app_owner(&self, app: bool) {
        if app {
            self.owner.store(OWNER_APP, Ordering::Release);
        } else {
            let _ = self.owner.compare_exchange(
                OWNER_APP,
                OWNER_RELEASING,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }

    /// What the game may see: controllers at rest while the app has them.
    pub fn game_snapshot(&self) -> Vec<GamepadState> {
        let frames = self.snapshot();
        let owner = self.owner.load(Ordering::Acquire);
        if owner == OWNER_GAME {
            return frames;
        }
        if owner == OWNER_RELEASING && !frames.iter().any(any_button) {
            let _ = self.owner.compare_exchange(
                OWNER_RELEASING,
                OWNER_GAME,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            return frames;
        }
        frames
            .iter()
            .map(|frame| GamepadState {
                index: frame.index,
                ..GamepadState::default()
            })
            .collect()
    }

    /// [`Self::wait_for_input`] for the game, which leaves the events to the
    /// app while the app has the controllers.
    pub fn wait_for_game_input(&self, stop: &StopFlag, timeout: Duration) {
        if self.owner.load(Ordering::Acquire) == OWNER_APP {
            stop.wait(timeout.min(GAME_RESUME_CHECK));
        } else {
            self.wait_for_input(stop, timeout);
        }
    }

    /// Rescans whenever `/dev/input` changes, until `stop` is set.
    pub fn watch_devices(&self, stop: &StopFlag) {
        let Some(watch) = watch_input_dir() else {
            while !stop.wait(RESCAN_FALLBACK) {
                self.rescan();
            }
            return;
        };
        while !stop.is_set() {
            let mut fds = vec![readable(watch.as_raw_fd())];
            fds.extend(stop.wake_fd().map(readable));
            poll(&mut fds, Duration::from_secs(3600));
            if fds[0].revents & libc::POLLIN == 0 {
                continue;
            }
            // One plug-in is a burst of changes; take them all at once.
            if stop.wait(DEVICE_SETTLE) {
                return;
            }
            drain(watch.as_raw_fd());
            self.rescan();
        }
    }

    /// Returns the device names of connected controllers in slot order.
    pub fn connected_names(&self) -> Vec<String> {
        let state = self.lock();
        state
            .slots
            .iter()
            .filter_map(|slot| slot.as_ref().map(|entry| entry.name.clone()))
            .collect()
    }

    /// Reads the current state of every connected controller in slot order.
    ///
    /// Devices that disappeared (`ENODEV`) are removed from their slot.
    pub fn snapshot(&self) -> Vec<GamepadState> {
        let mut state = self.lock();
        let mut result = Vec::new();

        for (index, slot_opt) in state.slots.iter_mut().enumerate() {
            let Some(slot) = slot_opt.as_mut() else {
                continue;
            };

            let layout = slot.axes;
            let keys = slot.device.get_key_state();
            let abs = slot.device.get_abs_state();

            let (keys, abs) = match (keys, abs) {
                (Ok(keys), Ok(abs)) => (keys, abs),
                (Err(err), _) | (_, Err(err)) => {
                    if err.raw_os_error() == Some(libc::ENODEV) {
                        stop_slot_effect(slot);
                        *slot_opt = None;
                    }
                    continue;
                }
            };

            let axis = |code: AbsoluteAxisCode| {
                let info = &abs[code.0 as usize];
                (info.value, info.minimum, info.maximum)
            };

            let raw = RawAxes {
                hat_x: axis(AbsoluteAxisCode::ABS_HAT0X).0,
                hat_y: axis(AbsoluteAxisCode::ABS_HAT0Y).0,
                lx: axis(AbsoluteAxisCode::ABS_X),
                ly: axis(AbsoluteAxisCode::ABS_Y),
                rx: axis(layout.rx),
                ry: axis(layout.ry),
                lt: layout.lt.map(axis),
                rt: layout.rt.map(axis),
            };

            result.push(build_gamepad_state(
                index as u8,
                &keys,
                raw,
                slot.positional,
            ));
        }

        result
    }

    /// Stops any active force-feedback effect on all connected controllers.
    pub fn stop_all_rumble(&self) {
        let mut state = self.lock();
        for slot in state.slots.iter_mut().flatten() {
            stop_slot_effect(slot);
        }
    }

    /// Applies a host vibration frame to the addressed controller.
    ///
    /// Best effort: unsupported, read-only, or vanished devices are ignored.
    pub fn apply_rumble(&self, frame: &VibrationFrame, enabled: bool) {
        let stop = !enabled || should_stop_rumble(frame);
        let mut state = self.lock();
        let Some(slot) = state
            .slots
            .get_mut(frame.gamepad_index as usize)
            .and_then(Option::as_mut)
        else {
            return;
        };

        if stop {
            stop_slot_effect(slot);
            return;
        }

        let supports_rumble = slot
            .device
            .supported_ff()
            .is_some_and(|effects| effects.contains(FFEffectCode::FF_RUMBLE));
        if !supports_rumble {
            return;
        }

        let effect_data = FFEffectData {
            direction: 0,
            trigger: FFTrigger::default(),
            replay: FFReplay {
                length: frame.duration_ms,
                delay: frame.delay_ms,
            },
            kind: FFEffectKind::Rumble {
                strong_magnitude: motor_magnitude(frame.left_motor_percent),
                weak_magnitude: motor_magnitude(weak_motor_percent(frame)),
            },
        };

        let plays = i32::from(frame.repeat.saturating_add(1));

        if let Some(effect) = slot.effect.as_mut() {
            if effect.update(effect_data).is_ok() {
                let _ = effect.play(plays);
                return;
            }
        }

        if let Ok(mut effect) = slot.device.upload_ff_effect(effect_data) {
            let _ = effect.play(plays);
            slot.effect = Some(effect);
        }
    }
}

/// Discards everything queued on a non-blocking descriptor.
fn any_button(pad: &GamepadState) -> bool {
    [
        pad.nexus,
        pad.menu,
        pad.view,
        pad.a,
        pad.b,
        pad.x,
        pad.y,
        pad.dpad_up,
        pad.dpad_down,
        pad.dpad_left,
        pad.dpad_right,
        pad.lb,
        pad.rb,
        pad.ls,
        pad.rs,
    ]
    .contains(&true)
}

fn drain(fd: RawFd) {
    let mut buffer = [0u8; 4096];
    // SAFETY: `fd` is open for the duration of the call and `buffer` is ours.
    while unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) } > 0 {}
}

fn watch_input_dir() -> Option<OwnedFd> {
    let dir = CString::new(INPUT_DEV_DIR).ok()?;
    // SAFETY: the descriptor is checked and owned before any other use.
    unsafe {
        let fd = libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK);
        if fd < 0 {
            return None;
        }
        let watch = OwnedFd::from_raw_fd(fd);
        // `IN_ATTRIB` is udev granting access after the node appears.
        let mask = libc::IN_CREATE | libc::IN_DELETE | libc::IN_ATTRIB;
        (libc::inotify_add_watch(fd, dir.as_ptr(), mask) >= 0).then_some(watch)
    }
}

/// Best-effort stop of a slot's active force-feedback effect.
fn stop_slot_effect(slot: &mut Slot) {
    if let Some(effect) = slot.effect.as_mut() {
        let _ = effect.stop();
    }
}

/// Returns whether a vibration frame requests stopping rather than playing.
fn should_stop_rumble(frame: &VibrationFrame) -> bool {
    frame.duration_ms == 0
        || (frame.left_motor_percent <= 0.0
            && frame.right_motor_percent <= 0.0
            && frame.left_trigger_motor_percent <= 0.0
            && frame.right_trigger_motor_percent <= 0.0)
}

/// Derives D-pad state from hat axes OR alternate D-pad button codes.
fn dpad_state(keys: &AttributeSet<KeyCode>, hat_x: i32, hat_y: i32) -> DpadState {
    DpadState {
        up: hat_y < 0 || keys.contains(KeyCode::BTN_DPAD_UP),
        down: hat_y > 0 || keys.contains(KeyCode::BTN_DPAD_DOWN),
        left: hat_x < 0 || keys.contains(KeyCode::BTN_DPAD_LEFT),
        right: hat_x > 0 || keys.contains(KeyCode::BTN_DPAD_RIGHT),
    }
}

/// Builds a normalized gamepad snapshot from raw evdev button and axis state.
fn build_gamepad_state(
    index: u8,
    keys: &AttributeSet<KeyCode>,
    raw: RawAxes,
    positional: bool,
) -> GamepadState {
    let (x_key, y_key) = if positional {
        (KeyCode::BTN_WEST, KeyCode::BTN_NORTH)
    } else {
        (KeyCode::BTN_NORTH, KeyCode::BTN_WEST)
    };
    let trigger = |axis: Option<(i32, i32, i32)>, button: KeyCode| match axis {
        Some((value, min, max)) if max > min => normalize_evdev_trigger(value, min, max),
        _ if keys.contains(button) => 1.0,
        _ => 0.0,
    };
    let dpad = dpad_state(keys, raw.hat_x, raw.hat_y);
    GamepadState {
        index,
        nexus: keys.contains(KeyCode::BTN_MODE),
        menu: keys.contains(KeyCode::BTN_START),
        view: keys.contains(KeyCode::BTN_SELECT),
        a: keys.contains(KeyCode::BTN_SOUTH),
        b: keys.contains(KeyCode::BTN_EAST),
        x: keys.contains(x_key),
        y: keys.contains(y_key),
        dpad_up: dpad.up,
        dpad_down: dpad.down,
        dpad_left: dpad.left,
        dpad_right: dpad.right,
        lb: keys.contains(KeyCode::BTN_TL),
        rb: keys.contains(KeyCode::BTN_TR),
        ls: keys.contains(KeyCode::BTN_THUMBL),
        rs: keys.contains(KeyCode::BTN_THUMBR),
        lx: normalize_evdev_axis(raw.lx.0, raw.lx.1, raw.lx.2, STICK_DEADZONE),
        // Linux Y axes are positive down; GamepadState uses up = positive.
        ly: invert_axis(normalize_evdev_axis(
            raw.ly.0,
            raw.ly.1,
            raw.ly.2,
            STICK_DEADZONE,
        )),
        rx: normalize_evdev_axis(raw.rx.0, raw.rx.1, raw.rx.2, STICK_DEADZONE),
        ry: invert_axis(normalize_evdev_axis(
            raw.ry.0,
            raw.ry.1,
            raw.ry.2,
            STICK_DEADZONE,
        )),
        lt: trigger(raw.lt, KeyCode::BTN_TL2),
        rt: trigger(raw.rt, KeyCode::BTN_TR2),
    }
}

/// Classifies an evdev device as a gamepad controller.
fn is_gamepad(device: &Device) -> bool {
    let has_buttons = device.supported_keys().is_some_and(|keys| {
        keys.contains(KeyCode::BTN_SOUTH)
            || keys.contains(KeyCode::BTN_EAST)
            || keys.contains(KeyCode::BTN_NORTH)
            || keys.contains(KeyCode::BTN_WEST)
    });
    let has_axes = device.supported_absolute_axes().is_some_and(|axes| {
        axes.contains(AbsoluteAxisCode::ABS_X) || axes.contains(AbsoluteAxisCode::ABS_RX)
    });
    has_buttons && has_axes
}

/// Linux rumble has no trigger motors, so their intensity joins the weak motor.
fn weak_motor_percent(frame: &VibrationFrame) -> f32 {
    (frame.right_motor_percent
        + 0.5 * (frame.left_trigger_motor_percent + frame.right_trigger_motor_percent))
        .clamp(0.0, 1.0)
}

/// Converts a motor percentage to a force-feedback magnitude.
fn motor_magnitude(percent: f32) -> u16 {
    if percent.is_nan() {
        return 0;
    }
    (percent.clamp(0.0, 1.0) * 65535.0) as u16
}

/// Flips an axis sign while keeping resting zero positive.
fn invert_axis(value: f32) -> f32 {
    if (value.to_bits() & 0x7fff_ffff) == 0 {
        0.0
    } else {
        -value
    }
}

/// Normalizes a raw evdev stick axis to `-1.0..=1.0` with deadzone rescaling.
pub fn normalize_evdev_axis(value: i32, min: i32, max: i32, deadzone: f32) -> f32 {
    if max <= min {
        return 0.0;
    }

    let center = ((min as f32) + (max as f32)) * 0.5;
    let half_range = ((max as f32) - (min as f32)) * 0.5;
    if half_range <= 0.0 {
        return 0.0;
    }

    let normalized = ((value as f32 - center) / half_range).clamp(-1.0, 1.0);

    let deadzone = if deadzone.is_nan() || deadzone <= 0.0 {
        0.0
    } else if deadzone >= 1.0 {
        return 0.0;
    } else {
        deadzone
    };

    let magnitude = normalized.abs();
    if magnitude <= deadzone {
        return 0.0;
    }

    let rescaled = ((magnitude - deadzone) / (1.0 - deadzone)).clamp(0.0, 1.0);
    if normalized.is_sign_negative() {
        -rescaled
    } else {
        rescaled
    }
}

/// Normalizes a raw evdev trigger axis to `0.0..=1.0`.
pub fn normalize_evdev_trigger(value: i32, min: i32, max: i32) -> f32 {
    if max <= min {
        return 0.0;
    }
    let range = (max as f32) - (min as f32);
    ((value as f32 - min as f32) / range).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_and_menu_ask_for_the_app_once_per_hold() {
        let start = Instant::now();
        let mut combo = AppMenuCombo::default();
        let both = [GamepadState {
            view: true,
            menu: true,
            ..GamepadState::default()
        }];
        let one = [GamepadState {
            menu: true,
            ..GamepadState::default()
        }];
        assert!(!combo.step(&one, start));
        assert!(!combo.is_pending());
        assert!(!combo.step(&both, start));
        assert!(combo.is_pending());
        assert!(!combo.step(&both, start + APP_MENU_HOLD / 2));
        assert!(combo.step(&both, start + APP_MENU_HOLD));
        assert!(!combo.step(&both, start + APP_MENU_HOLD * 3));
        assert!(!combo.is_pending());
        // Letting go early starts over.
        assert!(!combo.step(&one, start + APP_MENU_HOLD * 4));
        assert!(!combo.step(&both, start + APP_MENU_HOLD * 5));
        assert!(!combo.step(&one, start + APP_MENU_HOLD * 6));
    }

    fn assert_send_sync<T: Send + Sync>() {}

    fn approx(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-4,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn manager_is_send_and_sync() {
        assert_send_sync::<GamepadManager>();
    }

    #[test]
    fn axis_normalization_center_and_extremes() {
        approx(normalize_evdev_axis(0, -32767, 32767, 0.06), 0.0);
        approx(normalize_evdev_axis(32767, -32767, 32767, 0.06), 1.0);
        approx(normalize_evdev_axis(-32767, -32767, 32767, 0.06), -1.0);

        // Typical xpad range with an asymmetric center still rests at zero.
        approx(normalize_evdev_axis(0, -32768, 32767, 0.06), 0.0);
        approx(normalize_evdev_axis(32767, -32768, 32767, 0.06), 1.0);
        approx(normalize_evdev_axis(-32768, -32768, 32767, 0.06), -1.0);

        // Values beyond the reported range clamp.
        approx(normalize_evdev_axis(40_000, -32767, 32767, 0.06), 1.0);
        approx(normalize_evdev_axis(-40_000, -32767, 32767, 0.06), -1.0);
    }

    #[test]
    fn axis_normalization_applies_deadzone_rescaling() {
        // Inside the deadzone collapses to exactly zero.
        approx(normalize_evdev_axis(1_500, -32767, 32767, 0.06), 0.0);
        approx(normalize_evdev_axis(-1_500, -32767, 32767, 0.06), 0.0);

        // Just outside the deadzone starts near zero and rescales smoothly.
        let just_outside = normalize_evdev_axis(2_000, -32767, 32767, 0.06);
        assert!(just_outside > 0.0 && just_outside < 0.01);

        // The midpoint of the live range maps to 0.5.
        let raw = (0.53f32 * 32767.0) as i32;
        approx(normalize_evdev_axis(raw, -32767, 32767, 0.06), 0.5);
        approx(normalize_evdev_axis(-raw, -32767, 32767, 0.06), -0.5);

        // Zero deadzone preserves the full linear range.
        approx(normalize_evdev_axis(16_383, -32767, 32767, 0.0), 0.5);
    }

    #[test]
    fn axis_normalization_handles_degenerate_ranges() {
        approx(normalize_evdev_axis(0, 0, 0, 0.06), 0.0);
        approx(normalize_evdev_axis(100, 500, 500, 0.06), 0.0);
        approx(normalize_evdev_axis(100, 500, 100, 0.06), 0.0);
        approx(normalize_evdev_axis(100, 0, 100, 1.0), 0.0);
    }

    #[test]
    fn trigger_normalization_maps_and_clamps() {
        approx(normalize_evdev_trigger(0, 0, 1000), 0.0);
        approx(normalize_evdev_trigger(250, 0, 1000), 0.25);
        approx(normalize_evdev_trigger(500, 0, 1000), 0.5);
        approx(normalize_evdev_trigger(1000, 0, 1000), 1.0);
        approx(normalize_evdev_trigger(-50, 0, 1000), 0.0);
        approx(normalize_evdev_trigger(1500, 0, 1000), 1.0);
        approx(normalize_evdev_trigger(255, 0, 0), 0.0);
    }

    #[test]
    fn deadzone_and_axis_extremes_with_zero_inversion() {
        approx(normalize_evdev_axis(0, -32768, 32767, STICK_DEADZONE), 0.0);
        approx(
            normalize_evdev_axis(1000, -32768, 32767, STICK_DEADZONE),
            0.0,
        );
        approx(
            normalize_evdev_axis(32767, -32768, 32767, STICK_DEADZONE),
            1.0,
        );
        approx(
            normalize_evdev_axis(-32768, -32768, 32767, STICK_DEADZONE),
            -1.0,
        );
        assert_eq!(invert_axis(0.0).to_bits(), 0.0f32.to_bits());
        assert_eq!(invert_axis(-0.0).to_bits(), 0.0f32.to_bits());
    }

    #[test]
    fn dpad_supports_hat_and_alternate_buttons() {
        let keys = AttributeSet::<KeyCode>::new();
        assert_eq!(dpad_state(&keys, 0, 0), DpadState::default());
        assert_eq!(
            dpad_state(&keys, -1, 0),
            DpadState {
                left: true,
                ..DpadState::default()
            }
        );
        assert_eq!(
            dpad_state(&keys, 1, 0),
            DpadState {
                right: true,
                ..DpadState::default()
            }
        );
        assert_eq!(
            dpad_state(&keys, 0, -1),
            DpadState {
                up: true,
                ..DpadState::default()
            }
        );
        assert_eq!(
            dpad_state(&keys, 0, 1),
            DpadState {
                down: true,
                ..DpadState::default()
            }
        );

        let mut alternate = AttributeSet::<KeyCode>::new();
        alternate.insert(KeyCode::BTN_DPAD_UP);
        alternate.insert(KeyCode::BTN_DPAD_RIGHT);
        assert_eq!(
            dpad_state(&alternate, 0, 0),
            DpadState {
                up: true,
                right: true,
                ..DpadState::default()
            }
        );

        // Hat axes and alternate buttons are OR'd together.
        assert_eq!(
            dpad_state(&alternate, 0, 1),
            DpadState {
                up: true,
                down: true,
                right: true,
                left: false
            }
        );
    }

    #[test]
    fn rumble_stop_detection_handles_zero_duration_and_zero_motors() {
        let active = VibrationFrame {
            gamepad_index: 0,
            left_motor_percent: 0.5,
            right_motor_percent: 0.0,
            left_trigger_motor_percent: 0.0,
            right_trigger_motor_percent: 0.0,
            duration_ms: 100,
            delay_ms: 0,
            repeat: 0,
        };
        assert!(!should_stop_rumble(&active));

        let zero_duration = VibrationFrame {
            duration_ms: 0,
            ..active
        };
        assert!(should_stop_rumble(&zero_duration));

        let zero_motors = VibrationFrame {
            duration_ms: 100,
            ..VibrationFrame::default()
        };
        assert!(should_stop_rumble(&zero_motors));

        let negative_motors = VibrationFrame {
            left_motor_percent: -0.1,
            right_motor_percent: -0.2,
            left_trigger_motor_percent: -0.3,
            right_trigger_motor_percent: -0.4,
            duration_ms: 100,
            ..VibrationFrame::default()
        };
        assert!(should_stop_rumble(&negative_motors));
    }

    fn layout_for(axes: &[AbsoluteAxisCode]) -> AxisLayout {
        axis_layout(|code| axes.contains(&code))
    }

    #[test]
    fn axis_layouts_cover_known_controller_profiles() {
        use AbsoluteAxisCode as Axis;
        let bluetooth = layout_for(&[Axis::ABS_Z, Axis::ABS_RZ, Axis::ABS_GAS, Axis::ABS_BRAKE]);
        assert_eq!((bluetooth.rx, bluetooth.ry), (Axis::ABS_Z, Axis::ABS_RZ));
        assert_eq!(bluetooth.lt, Some(Axis::ABS_BRAKE));
        assert_eq!(bluetooth.rt, Some(Axis::ABS_GAS));

        let usb = layout_for(&[Axis::ABS_RX, Axis::ABS_RY, Axis::ABS_Z, Axis::ABS_RZ]);
        assert_eq!((usb.rx, usb.ry), (Axis::ABS_RX, Axis::ABS_RY));
        assert_eq!((usb.lt, usb.rt), (Some(Axis::ABS_Z), Some(Axis::ABS_RZ)));

        let switch = layout_for(&[Axis::ABS_RX, Axis::ABS_RY]);
        assert_eq!((switch.rx, switch.ry), (Axis::ABS_RX, Axis::ABS_RY));
        assert_eq!((switch.lt, switch.rt), (None, None));

        let generic = layout_for(&[Axis::ABS_Z, Axis::ABS_RZ]);
        assert_eq!((generic.rx, generic.ry), (Axis::ABS_Z, Axis::ABS_RZ));
        assert_eq!((generic.lt, generic.rt), (None, None));
    }

    #[test]
    fn north_and_west_follow_the_vendor_convention() {
        let mut keys = AttributeSet::<KeyCode>::new();
        keys.insert(KeyCode::BTN_WEST);
        let xbox = build_gamepad_state(0, &keys, RawAxes::default(), false);
        assert!(xbox.y && !xbox.x);
        assert!(positional_face_buttons(0x054c));
        assert!(positional_face_buttons(0x057e));
        assert!(!positional_face_buttons(0x045e));
        let sony = build_gamepad_state(0, &keys, RawAxes::default(), true);
        assert!(sony.x && !sony.y);
    }

    #[test]
    fn button_only_triggers_are_fully_pressed_or_released() {
        let mut keys = AttributeSet::<KeyCode>::new();
        keys.insert(KeyCode::BTN_TL2);
        let state = build_gamepad_state(0, &keys, RawAxes::default(), true);
        approx(state.lt, 1.0);
        approx(state.rt, 0.0);
    }

    #[test]
    fn gas_brake_pads_without_z_rz_use_rx_ry_for_the_right_stick() {
        use AbsoluteAxisCode as Axis;
        let layout = layout_for(&[Axis::ABS_RX, Axis::ABS_RY, Axis::ABS_GAS, Axis::ABS_BRAKE]);
        assert_eq!((layout.rx, layout.ry), (Axis::ABS_RX, Axis::ABS_RY));
        assert_eq!(layout.lt, Some(Axis::ABS_BRAKE));
        assert_eq!(layout.rt, Some(Axis::ABS_GAS));
    }

    #[test]
    fn degenerate_analog_triggers_fall_back_to_buttons() {
        let mut keys = AttributeSet::<KeyCode>::new();
        keys.insert(KeyCode::BTN_TR2);
        let raw = RawAxes {
            lt: Some((0, 0, 0)),
            rt: Some((0, 0, 0)),
            ..RawAxes::default()
        };
        let state = build_gamepad_state(0, &keys, raw, false);
        approx(state.lt, 0.0);
        approx(state.rt, 1.0);
    }

    #[test]
    fn raw_evdev_y_axis_reaches_protocol_up_positive() {
        let keys = AttributeSet::<KeyCode>::new();
        let raw = RawAxes {
            ly: (-32768, -32768, 32767),
            ry: (32767, -32768, 32767),
            ..RawAxes::default()
        };
        let state = build_gamepad_state(0, &keys, raw, false);
        approx(state.ly, 1.0);
        approx(state.ry, -1.0);

        let packet = crate::protocol::encode_gamepad_packet(0, 0.0, &[state]);
        let ly = i16::from_le_bytes([packet[20], packet[21]]);
        let ry = i16::from_le_bytes([packet[24], packet[25]]);
        assert_eq!(
            ly, 32767,
            "raw evdev up (ABS_Y min) must serialize as +32767"
        );
        assert_eq!(
            ry, -32767,
            "raw evdev down (ABS_RY max) must serialize as -32767"
        );
    }
}
