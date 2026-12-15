//! XInput gamepad bridge.
//!
//! A single background thread polls up to four XInput controllers and publishes
//! change-driven snapshots either into a caller supplied shared-memory buffer
//! (zero-IPC fast path) or, as a fallback, to a caller supplied event sink
//! (normally `ICoreWebView2::PostWebMessageAsString`). The module is
//! deliberately self-contained: callers never touch `windows` types, only
//! [`GamepadSnapshot`], [`GamepadShmView`] and [`GamepadMessage`].
//!
//! Design notes:
//!
//! * The Guide button is only exposed by the undocumented ordinal 100 export of
//!   `xinput1_4.dll` (`XInputGetStateEx`); it is resolved lazily and the bridge
//!   transparently degrades to the public `XInputGetState` when unavailable.
//! * Snapshots are compared through a quantised key, so a resting controller
//!   emits no events whatsoever and the JavaScript bridge stays idle.
//! * When shared memory is active every routine input update is written straight
//!   into the atomic slot buffer and never crosses the WebView2 message channel;
//!   only connection transitions are posted to the page.
//! * Rumble requests are scheduled on the polling thread, which keeps motor
//!   state in one place and guarantees the motors are cleared on focus loss or
//!   shutdown instead of spinning forever in the background.
//! * When the window is not foreground, input is not forwarded to the page and
//!   every connected pad is reported as neutral exactly once, so no button
//!   appears "stuck" after an Alt-Tab.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::{w, PCSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Input::XboxController::{
    XInputGetState, XInputSetState, XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK,
    XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
    XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_THUMB,
    XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_START,
    XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y, XINPUT_STATE, XINPUT_VIBRATION, XUSER_MAX_COUNT,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsChild};

/// Number of XInput slots polled by the bridge.
const SLOT_COUNT: usize = XUSER_MAX_COUNT as usize;

/// Poll iterations between foreground window checks (~32 ms at the 8 ms
/// streaming cadence).
const FOREGROUND_CHECK_INTERVAL: u32 = 4;

/// Poll iterations between probes of disconnected secondary slots (~128 ms at
/// the 8 ms streaming cadence) while at least one pad is connected.
const DISCONNECTED_SLOT_POLL_INTERVAL: u32 = 16;

/// Size of the WebView2 shared gamepad buffer, in bytes.
pub const GAMEPAD_SHM_BYTES: usize = 256;

/// Stride, in `AtomicU32`s, between per-controller slots in shared memory.
pub const GAMEPAD_SHM_SLOT_U32S: usize = 16;

/// Total `AtomicU32` words in the shared buffer (64 for the 256-byte buffer).
const GAMEPAD_SHM_WORDS: usize = GAMEPAD_SHM_BYTES / std::mem::size_of::<u32>();

// The buffer must hold one 16-word slot per XInput controller.
const _: () = assert!(GAMEPAD_SHM_WORDS == GAMEPAD_SHM_SLOT_U32S * SLOT_COUNT);

/// Undocumented Guide button bit; the public XInput headers omit it.
const XINPUT_GAMEPAD_GUIDE: u16 = 0x0400;

/// Radial rest dead-zone applied to every thumbstick axis.
const STICK_NOISE_FLOOR: u16 = 1600;

/// Raw trigger value below which the trigger counts as released.
const TRIGGER_NOISE_FLOOR: u8 = 3;

/// Raw trigger value above which the digital trigger button bits fire.
const TRIGGER_DIGITAL_THRESHOLD: u8 = 30;

/// Immutable per-frame view of one controller slot.
///
/// Axis conventions match the W3C Gamepad API so the page can feed the values
/// straight into `navigator.getGamepads()` style consumers:
/// `lt`/`rt` are `0.0..=1.0`, sticks are `-1.0..=1.0` with up being negative.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GamepadSnapshot {
    pub index: u8,
    pub connected: bool,
    pub buttons_mask: u32,
    pub lt: f32,
    pub rt: f32,
    pub lx: f32,
    pub ly: f32,
    pub rx: f32,
    pub ry: f32,
}

impl GamepadSnapshot {
    /// Snapshot with every input released.
    pub fn neutral(index: u8, connected: bool) -> Self {
        Self {
            index,
            connected,
            buttons_mask: 0,
            lt: 0.0,
            rt: 0.0,
            lx: 0.0,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
        }
    }
}

/// Event handed to the page through the WebView2 message channel.
///
/// When shared memory is unavailable this carries whole snapshots; when it is
/// active it is reserved for connection transitions, so normal gameplay traffic
/// never crosses the IPC boundary.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GamepadMessage {
    /// A slot became connected or disconnected.
    ConnectionChanged { index: u8, connected: bool },
    /// Full snapshot used only when no shared-memory view is available.
    FallbackSnapshot(GamepadSnapshot),
}

impl GamepadMessage {
    /// Encodes the event for `ICoreWebView2::PostWebMessageAsString`.
    pub fn to_wire_message(self) -> String {
        match self {
            Self::ConnectionChanged { index, connected } => {
                format!("xrs_gp_conn:{index}:{}", u8::from(connected))
            }
            Self::FallbackSnapshot(snap) => format!(
                "xrs_gp:{},{},{},{},{},{},{},{},{}",
                snap.index,
                u8::from(snap.connected),
                snap.buttons_mask,
                fmt_axis(snap.lt),
                fmt_axis(snap.rt),
                fmt_axis(snap.lx),
                fmt_axis(snap.ly),
                fmt_axis(snap.rx),
                fmt_axis(snap.ry),
            ),
        }
    }
}

/// Non-owning view into the 256-byte WebView2 shared gamepad buffer.
///
/// Slot `i` occupies [`GAMEPAD_SHM_SLOT_U32S`] words starting at word
/// `i * GAMEPAD_SHM_SLOT_U32S`:
///
/// | Word   | Contents                          |
/// |--------|-----------------------------------|
/// | `+0`   | `seq` (odd while writing)         |
/// | `+1`   | `connected` (`0`/`1`)             |
/// | `+2`   | `buttons_mask`                    |
/// | `+3..` | `lt`, `rt`, `lx`, `ly`, `rx`, `ry` as IEEE-754 bits |
/// | `+9`   | `change_counter`                  |
#[derive(Clone, Copy)]
pub struct GamepadShmView {
    ptr: *mut u8,
}

// Safety: writes use atomic operations on a caller-owned shared buffer whose
// lifetime outlives the polling thread (enforced via `GamepadBridge::shutdown`
// before `WebViewNetController` closes the buffer).
unsafe impl Send for GamepadShmView {}
unsafe impl Sync for GamepadShmView {}

impl GamepadShmView {
    /// Wraps a raw 256-byte shared-buffer pointer.
    ///
    /// # Safety
    /// `ptr` must point to at least [`GAMEPAD_SHM_BYTES`] 4-byte-aligned bytes
    /// that remain mapped for the lifetime of this view.
    pub unsafe fn from_raw(ptr: *mut u8) -> Self {
        Self { ptr }
    }

    /// Atomically writes one controller slot using a seqlock.
    ///
    /// The sequence word turns odd for the duration of the write and even again
    /// once the slot is consistent, so readers can detect torn snapshots.
    pub fn write_slot(&self, snap: &GamepadSnapshot) {
        let idx = usize::from(snap.index);

        if idx >= SLOT_COUNT
            || self.ptr.is_null()
            // Alignment is always a power of two, so the mask keeps this
            // readable and MSRV-neutral without `is_multiple_of`.
            || (self.ptr as usize) & (std::mem::align_of::<AtomicU32>() - 1) != 0
        {
            return;
        }

        let words: &[AtomicU32; GAMEPAD_SHM_WORDS] =
            unsafe { &*(self.ptr as *const [AtomicU32; GAMEPAD_SHM_WORDS]) };
        let base = idx * GAMEPAD_SHM_SLOT_U32S;

        let prev_seq = words[base].load(Ordering::Relaxed);
        let odd_seq = (prev_seq & !1u32).wrapping_add(1);
        words[base].store(odd_seq, Ordering::Release);
        // Publish barrier: keep the relaxed payload stores below from being
        // reordered ahead of the odd sequence word above.
        std::sync::atomic::fence(Ordering::Release);

        words[base + 1].store(u32::from(snap.connected), Ordering::Relaxed);
        words[base + 2].store(snap.buttons_mask, Ordering::Relaxed);
        words[base + 3].store(snap.lt.to_bits(), Ordering::Relaxed);
        words[base + 4].store(snap.rt.to_bits(), Ordering::Relaxed);
        words[base + 5].store(snap.lx.to_bits(), Ordering::Relaxed);
        words[base + 6].store(snap.ly.to_bits(), Ordering::Relaxed);
        words[base + 7].store(snap.rx.to_bits(), Ordering::Relaxed);
        words[base + 8].store(snap.ry.to_bits(), Ordering::Relaxed);

        let prev_change = words[base + 9].load(Ordering::Relaxed);
        words[base + 9].store(prev_change.wrapping_add(1), Ordering::Relaxed);

        words[base].store(odd_seq.wrapping_add(1), Ordering::Release);
    }
}

/// Formats an axis for the wire fast path, trimming to a minimal literal.
fn fmt_axis(value: f32) -> String {
    if value.abs() < 0.0005 {
        return "0".to_owned();
    }

    let mut text = format!("{value:.4}");

    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }

    text
}

/// Quantised snapshot used for change detection.
///
/// `(connected, buttons_mask, lt, rt, lx, ly, rx, ry)` with axes rounded to
/// thousandths, which is far below anything a player can perceive but far above
/// XInput's idle jitter.
type QuantKey = (bool, u32, i32, i32, i32, i32, i32, i32);

fn quantize_axis(value: f32) -> i32 {
    (value * 1000.0).round() as i32
}

fn quantized_key(snapshot: &GamepadSnapshot) -> QuantKey {
    (
        snapshot.connected,
        snapshot.buttons_mask,
        quantize_axis(snapshot.lt),
        quantize_axis(snapshot.rt),
        quantize_axis(snapshot.lx),
        quantize_axis(snapshot.ly),
        quantize_axis(snapshot.rx),
        quantize_axis(snapshot.ry),
    )
}

/// Maps raw XInput button bits onto the W3C Standard Gamepad layout.
///
/// Bit order: A, B, X, Y, LB, RB, LT, RT, Back, Start, LS, RS, D-Up, D-Down,
/// D-Left, D-Right, Guide.
fn map_xinput_buttons(w_buttons: u16, lt: u8, rt: u8) -> u32 {
    let mut mask = 0u32;

    let mut set = |active: bool, bit: u32| {
        if active {
            mask |= 1 << bit;
        }
    };

    set(w_buttons & XINPUT_GAMEPAD_A.0 != 0, 0);
    set(w_buttons & XINPUT_GAMEPAD_B.0 != 0, 1);
    set(w_buttons & XINPUT_GAMEPAD_X.0 != 0, 2);
    set(w_buttons & XINPUT_GAMEPAD_Y.0 != 0, 3);
    set(w_buttons & XINPUT_GAMEPAD_LEFT_SHOULDER.0 != 0, 4);
    set(w_buttons & XINPUT_GAMEPAD_RIGHT_SHOULDER.0 != 0, 5);
    set(lt > TRIGGER_DIGITAL_THRESHOLD, 6);
    set(rt > TRIGGER_DIGITAL_THRESHOLD, 7);
    set(w_buttons & XINPUT_GAMEPAD_BACK.0 != 0, 8);
    set(w_buttons & XINPUT_GAMEPAD_START.0 != 0, 9);
    set(w_buttons & XINPUT_GAMEPAD_LEFT_THUMB.0 != 0, 10);
    set(w_buttons & XINPUT_GAMEPAD_RIGHT_THUMB.0 != 0, 11);
    set(w_buttons & XINPUT_GAMEPAD_DPAD_UP.0 != 0, 12);
    set(w_buttons & XINPUT_GAMEPAD_DPAD_DOWN.0 != 0, 13);
    set(w_buttons & XINPUT_GAMEPAD_DPAD_LEFT.0 != 0, 14);
    set(w_buttons & XINPUT_GAMEPAD_DPAD_RIGHT.0 != 0, 15);
    set(w_buttons & XINPUT_GAMEPAD_GUIDE != 0, 16);

    mask
}

/// Normalises a raw thumbstick axis and rejects rest-position jitter.
///
/// `invert` is used for the Y axes so that up maps to `-1.0` and down to
/// `+1.0`, matching the W3C Gamepad API.
fn normalize_stick(raw: i16, invert: bool) -> f32 {
    if raw.unsigned_abs() < STICK_NOISE_FLOOR {
        return 0.0;
    }

    let mut value = (f32::from(raw) / 32767.0).clamp(-1.0, 1.0);

    if invert {
        value = -value;
    }

    // Collapse "-0.0" so equality checks and the JS literal stay canonical.
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

/// Normalises a raw trigger axis to `0.0..=1.0` and rejects rest jitter.
fn normalize_trigger(raw: u8) -> f32 {
    if raw < TRIGGER_NOISE_FLOOR {
        return 0.0;
    }

    (f32::from(raw) / 255.0).clamp(0.0, 1.0)
}

/// Returns `true` when `main_hwnd` owns the foreground window.
///
/// A zero handle means "no window tracking"; the bridge then behaves as if the
/// application were always focused.
fn is_window_foreground(main_hwnd: isize) -> bool {
    if main_hwnd == 0 {
        return true;
    }

    let target = HWND(main_hwnd as *mut c_void);

    unsafe {
        let foreground = GetForegroundWindow();
        !foreground.is_invalid() && (foreground == target || IsChild(target, foreground).as_bool())
    }
}

/// Returns `true` when `slot` should be polled on this iteration.
///
/// Connected slots and slot 0 are polled every tick. When at least one pad
/// is connected, disconnected secondary slots are only probed every
/// [`DISCONNECTED_SLOT_POLL_INTERVAL`] iterations so a second controller is
/// still detected quickly without paying for failed XInput calls every tick.
fn should_poll_slot(slot: usize, was_connected: bool, any_connected: bool, cycle: u32) -> bool {
    was_connected || !any_connected || slot == 0 || cycle % DISCONNECTED_SLOT_POLL_INTERVAL == 0
}

/// `XInputGetStateEx` from `xinput1_4.dll` ordinal 100.
type XInputGetStateExFn = unsafe extern "system" fn(u32, *mut XINPUT_STATE) -> u32;

/// Lazily resolved ordinal-100 entry point; `Some(None)` means unsupported.
static XINPUT_GET_STATE_EX: OnceLock<Option<XInputGetStateExFn>> = OnceLock::new();

fn xinput_get_state_ex() -> Option<XInputGetStateExFn> {
    *XINPUT_GET_STATE_EX.get_or_init(|| {
        // The loader keeps the module mapped for the lifetime of the process,
        // so the module handle itself is intentionally not stored.
        let module = unsafe { LoadLibraryW(w!("xinput1_4.dll")) }.ok()?;
        let proc = unsafe { GetProcAddress(module, PCSTR::from_raw(100usize as *const u8)) }?;

        Some(unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, XInputGetStateExFn>(proc)
        })
    })
}

/// Polls one slot. `None` means the slot is empty (or the query failed).
fn poll_xinput_slot(index: u32) -> Option<XINPUT_STATE> {
    let mut state = XINPUT_STATE::default();

    let result = match xinput_get_state_ex() {
        Some(get_state_ex) => unsafe { get_state_ex(index, &mut state) },
        None => unsafe { XInputGetState(index, &mut state) },
    };

    (result == 0).then_some(state)
}

fn snapshot_from_state(index: u8, state: &XINPUT_STATE) -> GamepadSnapshot {
    let gamepad = &state.Gamepad;

    GamepadSnapshot {
        index,
        connected: true,
        buttons_mask: map_xinput_buttons(
            gamepad.wButtons.0,
            gamepad.bLeftTrigger,
            gamepad.bRightTrigger,
        ),
        lt: normalize_trigger(gamepad.bLeftTrigger),
        rt: normalize_trigger(gamepad.bRightTrigger),
        lx: normalize_stick(gamepad.sThumbLX, false),
        ly: normalize_stick(gamepad.sThumbLY, true),
        rx: normalize_stick(gamepad.sThumbRX, false),
        ry: normalize_stick(gamepad.sThumbRY, true),
    }
}

fn motor_speed(strength: f32) -> u16 {
    (strength.clamp(0.0, 1.0) * 65535.0).round() as u16
}

/// Returns `true` only when shared memory is mapped and marked ready.
///
/// When the consumer cannot safely read the shared buffer it clears the ready
/// flag so the worker falls back to full IPC snapshots.
fn use_shm_fast_path(has_shm: bool, shm_ready: bool) -> bool {
    has_shm && shm_ready
}

fn apply_rumble(index: u32, left: u16, right: u16) {
    let vibration = XINPUT_VIBRATION {
        wLeftMotorSpeed: left,
        wRightMotorSpeed: right,
    };

    unsafe {
        let _ = XInputSetState(index, &vibration);
    }
}

/// Deadline at which a rumble effect ends; `None` means it runs until replaced.
fn rumble_deadline(start: Instant, duration_ms: u32) -> Option<Instant> {
    (duration_ms > 0).then(|| start + Duration::from_millis(u64::from(duration_ms)))
}

/// Bumps the wake generation and wakes the polling thread.
///
/// Every public mutation funnels through here so a sleeping worker reacts to
/// the change immediately instead of waiting out its poll interval.
fn notify_wake(wake: &(Mutex<u64>, Condvar)) {
    let (lock, cvar) = wake;
    let mut gen_guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *gen_guard = gen_guard.wrapping_add(1);
    cvar.notify_one();
}

/// Rumble command published by the caller and consumed by the polling thread.
///
/// `generation` lets the thread detect new commands without any extra channel:
/// it only reacts when the counter changes.
#[derive(Clone, Copy, Debug, Default)]
struct RumbleRequest {
    generation: u64,
    strong: f32,
    weak: f32,
    duration_ms: u32,
    start_delay_ms: u32,
    stop: bool,
}

/// Per-slot rumble schedule owned exclusively by the polling thread.
#[derive(Clone, Copy, Debug, Default)]
struct RumbleSlot {
    seen_generation: u64,
    pending: Option<(Instant, u16, u16, u32)>,
    end_at: Option<Instant>,
    active: bool,
}

/// Background poller state, consumed by [`GamepadBridge::start`].
struct Worker {
    main_hwnd: isize,
    shm: Option<GamepadShmView>,
    shm_ready: Arc<AtomicBool>,
    on_event: Box<dyn Fn(GamepadMessage) + Send>,
    streaming: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    resync: Arc<AtomicBool>,
    requests: Arc<Mutex<[RumbleRequest; SLOT_COUNT]>>,
    wake: Arc<(Mutex<u64>, Condvar)>,
    last_key: [Option<QuantKey>; SLOT_COUNT],
    was_connected: [bool; SLOT_COUNT],
    was_foreground: bool,
    rumble: [RumbleSlot; SLOT_COUNT],
}

impl Worker {
    fn run(mut self) {
        let mut cycle: u32 = 0;
        let mut foreground = is_window_foreground(self.main_hwnd);

        while !self.stop.load(Ordering::Relaxed) {
            let wake_gen = self.current_wake_gen();
            let streaming = self.streaming.load(Ordering::Relaxed);
            let force_resync = self.resync.swap(false, Ordering::Relaxed);
            let any_connected_before = self.was_connected.iter().any(|&c| c);

            // Check focus on every iteration except the fast streaming path
            // (8 ms, pad connected, window currently focused), where the
            // full check is throttled to FOREGROUND_CHECK_INTERVAL cycles.
            if !foreground
                || !streaming
                || !any_connected_before
                || cycle % FOREGROUND_CHECK_INTERVAL == 0
            {
                foreground = is_window_foreground(self.main_hwnd);
            }

            if self.was_foreground && !foreground {
                self.suspend_inputs();
            }
            self.was_foreground = foreground;

            let any_connected =
                self.poll_slots(foreground, force_resync, cycle, any_connected_before);

            if foreground {
                self.tick_rumble();
            }

            let fast_shm =
                use_shm_fast_path(self.shm.is_some(), self.shm_ready.load(Ordering::Relaxed));
            let sleep_ms = match (any_connected, foreground, streaming, fast_shm) {
                (false, _, _, _) => 500,
                (true, false, _, _) => 50,
                (true, true, true, true) => 8,
                (true, true, _, false) => 16,
                (true, true, false, true) => 16,
            };

            cycle = cycle.wrapping_add(1);
            self.wait(sleep_ms, wake_gen);
        }

        self.clear_all_motors();
    }

    /// Neutralises every pad and kills rumble when the window loses focus.
    fn suspend_inputs(&mut self) {
        self.clear_all_motors();

        for slot in 0..SLOT_COUNT {
            if self.was_connected[slot] {
                let neutral = GamepadSnapshot::neutral(slot as u8, true);
                self.last_key[slot] = Some(quantized_key(&neutral));
                self.emit_snapshot(neutral, false);
            }
        }
    }

    /// Polls every slot and forwards change-driven snapshots.
    ///
    /// Returns `true` when at least one controller is connected.
    fn poll_slots(
        &mut self,
        foreground: bool,
        force_resync: bool,
        cycle: u32,
        any_connected_before: bool,
    ) -> bool {
        let mut any_connected = false;

        for slot in 0..SLOT_COUNT {
            if !should_poll_slot(slot, self.was_connected[slot], any_connected_before, cycle) {
                continue;
            }

            let user_index = slot as u32;

            let Some(state) = poll_xinput_slot(user_index) else {
                self.release_motor(user_index);

                if self.was_connected[slot] {
                    self.was_connected[slot] = false;
                    self.last_key[slot] = None;
                    self.emit_snapshot(GamepadSnapshot::neutral(slot as u8, false), true);
                }

                continue;
            };

            any_connected = true;

            if !foreground {
                self.release_motor(user_index);

                if force_resync || !self.was_connected[slot] {
                    self.was_connected[slot] = true;
                    self.last_key[slot] = None;
                    self.emit_snapshot(GamepadSnapshot::neutral(slot as u8, true), true);
                }

                continue;
            }

            let snapshot = snapshot_from_state(slot as u8, &state);
            let key = quantized_key(&snapshot);
            let connection_changed = force_resync || !self.was_connected[slot];

            if connection_changed || self.last_key[slot] != Some(key) {
                self.was_connected[slot] = true;
                self.last_key[slot] = Some(key);
                self.emit_snapshot(snapshot, connection_changed);
            }
        }

        any_connected
    }

    /// Advances pending/active/expired rumble effects for every slot.
    fn tick_rumble(&mut self) {
        let requests = *self.lock_requests();
        let now = Instant::now();

        for (slot, (request, rumble)) in requests
            .iter()
            .copied()
            .zip(self.rumble.iter_mut())
            .enumerate()
        {
            if request.generation != rumble.seen_generation {
                rumble.seen_generation = request.generation;
                rumble.pending = None;
                rumble.end_at = None;

                let left = motor_speed(request.strong);
                let right = motor_speed(request.weak);

                if request.stop || request.duration_ms == 0 || (left == 0 && right == 0) {
                    if rumble.active {
                        rumble.active = false;
                        apply_rumble(slot as u32, 0, 0);
                    }
                } else if request.start_delay_ms == 0 {
                    rumble.active = true;
                    apply_rumble(slot as u32, left, right);
                    rumble.end_at = rumble_deadline(now, request.duration_ms);
                } else {
                    // Stop any currently running effect while waiting for the
                    // delayed request so the motors do not keep spinning.
                    if rumble.active {
                        apply_rumble(slot as u32, 0, 0);
                        rumble.active = false;
                        rumble.end_at = None;
                    }
                    rumble.pending = Some((
                        now + Duration::from_millis(u64::from(request.start_delay_ms)),
                        left,
                        right,
                        request.duration_ms,
                    ));
                }
            }

            if let Some((start_at, left, right, duration_ms)) = rumble.pending {
                if now >= start_at {
                    rumble.pending = None;
                    rumble.active = true;
                    apply_rumble(slot as u32, left, right);
                    rumble.end_at = rumble_deadline(now, duration_ms);
                }
            }

            if let Some(deadline) = rumble.end_at {
                if now >= deadline {
                    rumble.end_at = None;

                    if rumble.active {
                        rumble.active = false;
                        apply_rumble(slot as u32, 0, 0);
                    }
                }
            }
        }
    }

    /// Stops one slot's motors and discards any pending effect for it.
    fn release_motor(&mut self, user_index: u32) {
        let slot = user_index as usize;
        let generation = self.request_generation(slot);
        let rumble = &mut self.rumble[slot];

        let spinning = rumble.active || rumble.pending.is_some() || rumble.end_at.is_some();

        rumble.seen_generation = generation;
        rumble.pending = None;
        rumble.end_at = None;
        rumble.active = false;

        if spinning {
            apply_rumble(user_index, 0, 0);
        }
    }

    fn clear_all_motors(&mut self) {
        for slot in 0..SLOT_COUNT {
            self.release_motor(slot as u32);
        }
    }

    /// Publishes one snapshot, preferring the zero-IPC shared buffer.
    ///
    /// With shared memory active, routine input updates never cross the IPC
    /// boundary; only connection transitions are posted to the page so it can
    /// rebuild its `Gamepad` objects. Without shared memory every snapshot is
    /// posted as a fallback wire message.
    fn emit_snapshot(&self, snapshot: GamepadSnapshot, notify_connection: bool) {
        let fast_shm =
            use_shm_fast_path(self.shm.is_some(), self.shm_ready.load(Ordering::Relaxed));

        if fast_shm {
            if let Some(shm) = &self.shm {
                shm.write_slot(&snapshot);
                if notify_connection {
                    (self.on_event)(GamepadMessage::ConnectionChanged {
                        index: snapshot.index,
                        connected: snapshot.connected,
                    });
                }
            }
        } else {
            // The fallback snapshot carries the connection state itself, so
            // transitions do not need a separate message.
            (self.on_event)(GamepadMessage::FallbackSnapshot(snapshot));
        }
    }

    fn lock_requests(&self) -> MutexGuard<'_, [RumbleRequest; SLOT_COUNT]> {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn request_generation(&self, slot: usize) -> u64 {
        self.lock_requests()[slot].generation
    }

    /// Snapshot of the wake generation, captured before each poll round.
    fn current_wake_gen(&self) -> u64 {
        *self.wake.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Sleeps until the deadline or until a caller bumps the wake generation.
    ///
    /// `wake_gen` is the generation captured before the last poll round, so a
    /// notification that arrives mid-poll is never lost: the condition observes
    /// the new generation immediately and returns without sleeping.
    fn wait(&self, total_ms: u64, wake_gen: u64) {
        if total_ms == 0 || self.stop.load(Ordering::Relaxed) {
            return;
        }

        let (lock, cvar) = &*self.wake;
        let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = cvar.wait_timeout_while(guard, Duration::from_millis(total_ms), |current_gen| {
            *current_gen == wake_gen && !self.stop.load(Ordering::Relaxed)
        });
    }
}

/// Owns the XInput polling thread.
///
/// Dropping the bridge stops the thread and clears every rumble motor.
pub struct GamepadBridge {
    streaming: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    resync: Arc<AtomicBool>,
    shm_ready: Arc<AtomicBool>,
    requests: Arc<Mutex<[RumbleRequest; SLOT_COUNT]>>,
    wake: Arc<(Mutex<u64>, Condvar)>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl GamepadBridge {
    /// Spawns the polling thread.
    ///
    /// `main_hwnd` is the top-level window handle used for foreground
    /// detection; pass `0` to forward input unconditionally. When `shm` is
    /// `Some`, snapshots are written straight into that shared buffer and
    /// `on_event` only receives connection transitions; when it is `None`, every
    /// snapshot is delivered to `on_event` as a [`GamepadMessage::FallbackSnapshot`].
    pub fn start<F>(main_hwnd: isize, shm: Option<GamepadShmView>, on_event: F) -> Self
    where
        F: Fn(GamepadMessage) + Send + 'static,
    {
        let streaming = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let resync = Arc::new(AtomicBool::new(false));
        let shm_ready = Arc::new(AtomicBool::new(true));
        let requests = Arc::new(Mutex::new([RumbleRequest::default(); SLOT_COUNT]));
        let wake = Arc::new((Mutex::new(0u64), Condvar::new()));

        let worker = Worker {
            main_hwnd,
            shm,
            shm_ready: Arc::clone(&shm_ready),
            on_event: Box::new(on_event),
            streaming: Arc::clone(&streaming),
            stop: Arc::clone(&stop),
            resync: Arc::clone(&resync),
            requests: Arc::clone(&requests),
            wake: Arc::clone(&wake),
            last_key: [None; SLOT_COUNT],
            was_connected: [false; SLOT_COUNT],
            was_foreground: false,
            rumble: [RumbleSlot::default(); SLOT_COUNT],
        };

        let handle = thread::Builder::new()
            .name("the-box-xinput".into())
            .spawn(move || worker.run())
            .ok();

        Self {
            streaming,
            stop,
            resync,
            shm_ready,
            requests,
            wake,
            worker: Mutex::new(handle),
        }
    }

    /// Tells the poller whether a stream is running (switches it to the fast
    /// 8 ms cadence).
    pub fn set_streaming(&self, active: bool) {
        self.streaming.store(active, Ordering::Relaxed);
        notify_wake(&self.wake);
    }

    /// Switches between the shared-memory fast path and the IPC fallback.
    pub fn set_shm_ready(&self, ready: bool) {
        self.shm_ready.store(ready, Ordering::Relaxed);
    }

    /// Forces the next poll to re-emit every connected pad even if unchanged.
    pub fn resync_all(&self) {
        self.resync.store(true, Ordering::Relaxed);
        notify_wake(&self.wake);
    }

    /// Queues a rumble effect on one slot.
    ///
    /// `strong` drives the left (low-frequency) motor and `weak` the right
    /// (high-frequency) one. A `duration_ms` of `0` keeps the effect running
    /// until it is replaced or stopped.
    pub fn set_rumble(
        &self,
        index: u32,
        strong: f32,
        weak: f32,
        duration_ms: u32,
        start_delay_ms: u32,
    ) {
        if index as usize >= SLOT_COUNT {
            return;
        }

        let mut requests = self.lock_requests();
        let slot = &mut requests[index as usize];
        let generation = slot.generation.wrapping_add(1);

        *slot = RumbleRequest {
            generation,
            strong,
            weak,
            duration_ms,
            start_delay_ms,
            stop: false,
        };

        drop(requests);
        notify_wake(&self.wake);
    }

    /// Stops the motors on every slot and cancels queued effects.
    pub fn stop_all_rumble(&self) {
        let mut requests = self.lock_requests();

        for slot in requests.iter_mut() {
            slot.generation = slot.generation.wrapping_add(1);
            slot.strong = 0.0;
            slot.weak = 0.0;
            slot.duration_ms = 0;
            slot.start_delay_ms = 0;
            slot.stop = true;
        }

        drop(requests);
        notify_wake(&self.wake);
    }

    /// Stops the polling thread. Safe to call more than once.
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        notify_wake(&self.wake);

        let mut guard = self
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if let Some(handle) = guard.take() {
            // Joining from the poller thread itself would deadlock; the thread
            // has already observed `stop` in that case.
            if handle.thread().id() != thread::current().id() {
                let _ = handle.join();
            }
        }
    }

    fn lock_requests(&self) -> MutexGuard<'_, [RumbleRequest; SLOT_COUNT]> {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Drop for GamepadBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_mapping_matches_w3c_standard() {
        let map = |buttons: u16| map_xinput_buttons(buttons, 0, 0);

        assert_eq!(map(0), 0);
        assert_eq!(map(0x1000), 1, "A");
        assert_eq!(map(0x2000), 1 << 1, "B");
        assert_eq!(map(0x4000), 1 << 2, "X");
        assert_eq!(map(0x8000), 1 << 3, "Y");
        assert_eq!(map(0x0100), 1 << 4, "left shoulder");
        assert_eq!(map(0x0200), 1 << 5, "right shoulder");
        assert_eq!(map(0x0020), 1 << 8, "back");
        assert_eq!(map(0x0010), 1 << 9, "start");
        assert_eq!(map(0x0040), 1 << 10, "left thumb");
        assert_eq!(map(0x0080), 1 << 11, "right thumb");
        assert_eq!(map(0x0001), 1 << 12, "d-pad up");
        assert_eq!(map(0x0002), 1 << 13, "d-pad down");
        assert_eq!(map(0x0004), 1 << 14, "d-pad left");
        assert_eq!(map(0x0008), 1 << 15, "d-pad right");
        assert_eq!(map(XINPUT_GAMEPAD_GUIDE), 1 << 16, "guide");

        // Triggers only become digital buttons above the XInput threshold.
        let trigger_bits = (1 << 6) | (1 << 7);
        assert_eq!(map_xinput_buttons(0, 30, 30) & trigger_bits, 0);
        assert_eq!(
            map_xinput_buttons(0, 31, 31) & trigger_bits,
            (1 << 6) | (1 << 7)
        );

        // Combined presses accumulate without interfering with each other.
        assert_eq!(map(0x1000 | 0x0010), 1 | (1 << 9));
    }

    #[test]
    fn stick_normalization_inverts_y_and_filters_rest_noise() {
        assert_eq!(normalize_stick(0, false), 0.0);
        assert_eq!(normalize_stick(1_599, false), 0.0);
        assert_eq!(normalize_stick(-1_599, false), 0.0);
        assert_eq!(normalize_stick(-1_599, true), 0.0);
        assert_eq!(normalize_stick(0, true), 0.0);

        // Outside the dead-zone the sign is preserved ...
        assert!(normalize_stick(1_600, false) > 0.0);
        assert!(normalize_stick(-1_600, false) < 0.0);

        // ... and inverted for the Y axes: up is negative, down is positive.
        assert!(normalize_stick(1_600, true) < 0.0);
        assert!(normalize_stick(-1_600, true) > 0.0);

        assert_eq!(normalize_stick(i16::MAX, false), 1.0);
        assert_eq!(normalize_stick(i16::MIN, false), -1.0);
        assert_eq!(normalize_stick(i16::MAX, true), -1.0);

        // Trigger noise floor and full-scale mapping.
        assert_eq!(normalize_trigger(0), 0.0);
        assert_eq!(normalize_trigger(2), 0.0);
        assert!(normalize_trigger(3) > 0.0);
        assert_eq!(normalize_trigger(255), 1.0);
    }

    #[test]
    fn wire_message_formats_connection_and_fallback() {
        assert_eq!(
            GamepadMessage::ConnectionChanged {
                index: 3,
                connected: true,
            }
            .to_wire_message(),
            "xrs_gp_conn:3:1"
        );
        assert_eq!(
            GamepadMessage::ConnectionChanged {
                index: 0,
                connected: false,
            }
            .to_wire_message(),
            "xrs_gp_conn:0:0"
        );

        let snapshot = GamepadSnapshot {
            index: 1,
            connected: false,
            buttons_mask: 5,
            lt: 1.0,
            rt: 0.0,
            lx: 0.25,
            ly: -0.5,
            rx: 0.0,
            ry: 0.000_01,
        };
        assert_eq!(
            GamepadMessage::FallbackSnapshot(snapshot).to_wire_message(),
            "xrs_gp:1,0,5,1,0,0.25,-0.5,0,0"
        );

        // Axis formatting never leaves trailing zeros or a dangling dot.
        assert_eq!(fmt_axis(0.0), "0");
        assert_eq!(fmt_axis(-0.0), "0");
        assert_eq!(fmt_axis(0.000_49), "0");
        assert_eq!(fmt_axis(1.0), "1");
        assert_eq!(fmt_axis(-1.0), "-1");
        assert_eq!(fmt_axis(0.5), "0.5");
        assert_eq!(fmt_axis(0.333_33), "0.3333");
    }

    #[test]
    fn shm_write_slot_encodes_seqlock_and_ieee754_axes() {
        let mut raw = [0u32; GAMEPAD_SHM_WORDS];
        // Safety: `raw` is 4-byte aligned, exactly `GAMEPAD_SHM_BYTES` long and
        // outlives the view.
        let view = unsafe { GamepadShmView::from_raw(raw.as_mut_ptr().cast::<u8>()) };

        let snapshot = GamepadSnapshot {
            index: 1,
            connected: true,
            buttons_mask: 1 | (1 << 16),
            lt: 0.5,
            rt: 0.25,
            lx: -0.75,
            ly: 0.5,
            rx: 0.125,
            ry: -1.0,
        };

        view.write_slot(&snapshot);

        let base = GAMEPAD_SHM_SLOT_U32S;
        assert_eq!(raw[base], 2, "sequence is even once the write completes");
        assert_eq!(raw[base + 1], 1);
        assert_eq!(raw[base + 2], snapshot.buttons_mask);
        assert_eq!(f32::from_bits(raw[base + 3]), 0.5);
        assert_eq!(f32::from_bits(raw[base + 4]), 0.25);
        assert_eq!(f32::from_bits(raw[base + 5]), -0.75);
        assert_eq!(f32::from_bits(raw[base + 6]), 0.5);
        assert_eq!(f32::from_bits(raw[base + 7]), 0.125);
        assert_eq!(f32::from_bits(raw[base + 8]), -1.0);
        assert_eq!(raw[base + 9], 1);

        // A second write advances both the sequence and the change counter.
        view.write_slot(&snapshot);
        assert_eq!(raw[base], 4);
        assert_eq!(raw[base + 9], 2);
    }

    #[test]
    fn resting_controller_key_matches_neutral_snapshot() {
        let state = XINPUT_STATE::default();
        let snapshot = snapshot_from_state(0, &state);

        assert_eq!(snapshot.buttons_mask, 0);
        assert!(snapshot.lt == 0.0 && snapshot.rt == 0.0);
        assert_eq!(
            quantized_key(&snapshot),
            quantized_key(&GamepadSnapshot::neutral(0, true))
        );
    }

    #[test]
    fn should_poll_slot_keeps_connected_slots_every_tick() {
        for cycle in 0..64 {
            for slot in 0..SLOT_COUNT {
                assert!(should_poll_slot(slot, true, true, cycle));
                assert!(should_poll_slot(slot, true, false, cycle));
            }
        }
    }

    #[test]
    fn should_poll_slot_probes_all_slots_when_no_pad_connected() {
        for cycle in 0..64 {
            for slot in 0..SLOT_COUNT {
                assert!(should_poll_slot(slot, false, false, cycle));
            }
        }
    }

    #[test]
    fn should_poll_slot_always_polls_slot_zero() {
        for cycle in 0..64 {
            assert!(should_poll_slot(0, false, true, cycle));
        }
    }

    #[test]
    fn should_poll_slot_throttles_disconnected_secondary_slots() {
        for slot in 1..SLOT_COUNT {
            for cycle in 0..64 {
                assert_eq!(
                    should_poll_slot(slot, false, true, cycle),
                    cycle % DISCONNECTED_SLOT_POLL_INTERVAL == 0,
                    "slot {slot} cycle {cycle}"
                );
            }

            assert!(should_poll_slot(slot, false, true, 0));
            assert!(should_poll_slot(slot, false, true, 16));
            assert!(should_poll_slot(slot, false, true, 32));
            assert!(!should_poll_slot(slot, false, true, 1));
            assert!(!should_poll_slot(slot, false, true, 15));
            assert!(!should_poll_slot(slot, false, true, 17));
        }
    }

    #[test]
    fn rumble_motor_speed_clamps_and_scales() {
        assert_eq!(motor_speed(0.0), 0);
        assert_eq!(motor_speed(1.0), 65535);
        assert_eq!(motor_speed(-0.5), 0);
        assert_eq!(motor_speed(2.0), 65535);
        assert_eq!(motor_speed(0.5), 32768);
    }

    #[test]
    fn shared_memory_fast_path_requires_mapping_and_ready_flag() {
        assert!(use_shm_fast_path(true, true));
        assert!(!use_shm_fast_path(true, false));
        assert!(!use_shm_fast_path(false, true));
        assert!(!use_shm_fast_path(false, false));
    }

    #[test]
    fn shutdown_wakes_sleeping_worker_immediately() {
        let bridge = GamepadBridge::start(0, None, |_| {});

        // Give the poller time to finish its first round and block in the
        // 500 ms idle wait, so the measurement below really exercises the
        // condvar instead of the initial poll.
        thread::sleep(Duration::from_millis(20));

        let started = Instant::now();
        bridge.shutdown();
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_millis(200),
            "shutdown should wake the sleeping worker instantly, took {elapsed:?}"
        );
    }
}
