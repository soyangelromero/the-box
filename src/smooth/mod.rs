//! Extra smoothness: brings games that run between 30 and 60 FPS to 60 by
//! drawing the pictures the console did not send.
//!
//! While it works, every real picture waits the same: a turn of the screen, in
//! which the one missing before it, if any, is seen. It becomes two turns with
//! games that often leave two out. Games at 60 go through untouched.

#[cfg(feature = "preview")]
pub mod bench;
mod cadence;
mod gbm;
mod gpu;
mod timeline;

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::types::VideoFrame;
use cadence::{Cadence, TURN};
use gpu::Engine;
use timeline::Timeline;

/// Pictures that may wait for the graphics card before the oldest is dropped.
const WAITING: usize = 3;
/// Time set aside to draw a picture before its turn comes: it grows at once
/// when that is not enough, as the processor and the graphics card share their
/// power, and shrinks little by little.
const TO_DRAW: std::ops::RangeInclusive<Duration> =
    Duration::from_millis(10)..=Duration::from_millis(20);
const MORE: Duration = Duration::from_millis(2);
const LESS: Duration = Duration::from_micros(40);
/// How many times in a row it can be late before giving the card a rest.
const PATIENCE: u32 = 45;
const REST: Duration = Duration::from_secs(4);
const REPORT_EVERY: Duration = Duration::from_secs(5);

static ENABLED: AtomicBool = AtomicBool::new(true);
/// What the game draws per second while it is being helped, or zero.
static HELPED_RATE: AtomicU32 = AtomicU32::new(0);

type Present = Arc<dyn Fn(VideoFrame) + Send + Sync>;

pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
    let _ = crate::atomic_file::write_atomic(&choice_path(), if enabled { b"on" } else { b"off" });
}

/// Brings back what the user chose the last time.
pub fn restore_choice() {
    let off = std::fs::read(choice_path()).is_ok_and(|text| text.starts_with(b"off"));
    ENABLED.store(!off, Ordering::Relaxed);
}

/// A file of its own: the settings are shared with the other The Box.
fn choice_path() -> PathBuf {
    crate::config::config_file_path().with_file_name("extra-smoothness")
}

/// Pictures per second of the game being helped right now, if any.
pub fn helped_rate() -> Option<u32> {
    Some(HELPED_RATE.load(Ordering::Relaxed)).filter(|rate| *rate > 0)
}

/// Takes the pictures of one game on their way to the screen.
pub struct Smoother {
    /// Each picture with its moment on the screen.
    queue: SyncSender<(VideoFrame, Instant)>,
    line: Arc<Timeline>,
    started: Instant,
}

impl Smoother {
    pub fn start(present: Present) -> Self {
        let (queue, pictures) = sync_channel(WAITING);
        let started = Instant::now();
        let line = Arc::new(Timeline::default());
        let pace = {
            let line = Arc::clone(&line);
            move || {
                // Numbered again, as some are added and others left out.
                let mut number = 0;
                while let Some(mut frame) = line.next() {
                    frame.number = number;
                    frame.in_turn = true;
                    number += 1;
                    present(frame);
                }
            }
        };
        let draw = {
            let line = Arc::clone(&line);
            move || {
                Worker::new(Arc::clone(&line), started).run(&pictures);
                line.set_delay(None);
                HELPED_RATE.store(0, Ordering::Relaxed);
            }
        };
        let threads = [
            thread::Builder::new()
                .name("smooth-pace".into())
                .spawn(pace),
            thread::Builder::new().name("smooth".into()).spawn(draw),
        ];
        if let Some(err) = threads.into_iter().find_map(Result::err) {
            eprintln!("no extra smoothness: {err}");
        }
        Self {
            queue,
            line,
            started,
        }
    }

    /// Gives the picture back when it has to go straight to the screen.
    pub fn take(&self, frame: VideoFrame) -> Option<VideoFrame> {
        let (due, now) = self.line.enter(frame.clone(), Instant::now(), self.started);
        // When the card cannot keep up, this one is shown but not looked at.
        if let Err(TrySendError::Full(_)) = self.queue.try_send((frame, due)) {
            OVERLOOKED.fetch_add(1, Ordering::Relaxed);
        }
        now
    }
}

impl Drop for Smoother {
    fn drop(&mut self) {
        self.line.close();
    }
}

/// Pictures the card had no time to look at.
static OVERLOOKED: AtomicU32 = AtomicU32::new(0);

/// What the screen really did with the pictures, counted by the interface.
struct Seen {
    pictures: u32,
    /// Turns of the screen that went by without a new picture.
    held: u32,
    /// The most in a row, counting the first.
    longest: u32,
    dropped: u32,
}

static SEEN: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

impl Seen {
    fn take() -> Self {
        let [pictures, held, longest, dropped] =
            [0, 1, 2, 3].map(|index| SEEN[index].swap(0, Ordering::Relaxed));
        Self {
            pictures,
            held,
            longest,
            dropped,
        }
    }
}

/// Pictures given to a screen that never takes them: the window is hidden.
static IGNORED: AtomicU32 = AtomicU32::new(0);

fn is_hidden() -> bool {
    IGNORED.load(Ordering::Relaxed) > 60
}

/// A picture took the place of another that had been `turns` on the screen.
pub fn note_shown(turns: u32) {
    if turns == 0 {
        IGNORED.fetch_add(1, Ordering::Relaxed);
    } else {
        IGNORED.store(0, Ordering::Relaxed);
    }
    SEEN[0].fetch_add(1, Ordering::Relaxed);
    SEEN[1].fetch_add(turns.saturating_sub(1), Ordering::Relaxed);
    SEEN[2].fetch_max(turns, Ordering::Relaxed);
}

/// A picture was replaced before the screen could show it.
pub fn note_dropped() {
    SEEN[3].fetch_add(1, Ordering::Relaxed);
}

struct Worker {
    engine: Option<Engine>,
    line: Arc<Timeline>,
    cadence: Cadence,
    started: Instant,
    to_draw: Duration,
    late_in_a_row: u32,
    resting_until: Option<Instant>,
    report: Report,
}

#[derive(Default)]
struct Report {
    since: Option<Instant>,
    new: u32,
    repeated: u32,
    drawn: u32,
    /// New pictures of a game that needs no help, or not yet.
    untouched: u32,
    /// Changes of scene, where there is nothing in between.
    scenes: u32,
    failed: u32,
    /// Drawn, but after their moment.
    late: u32,
    /// Missing pictures there was no time for.
    unfilled: u32,

    cost: Duration,
    worst: Duration,
}

impl Worker {
    fn new(line: Arc<Timeline>, started: Instant) -> Self {
        let engine = Engine::new()
            .map_err(|err| write_log(&format!("not available: {err}")))
            .ok();
        if let Some(engine) = &engine {
            let (renderer, hurried) = (engine.renderer(), engine.is_hurried());
            write_log(&format!("ready on {renderer}; hurry={hurried}"));
        }
        Self {
            engine,
            line,
            cadence: Cadence::default(),
            started,
            to_draw: *TO_DRAW.start(),
            late_in_a_row: 0,
            resting_until: None,
            report: Report::default(),
        }
    }

    fn run(&mut self, pictures: &Receiver<(VideoFrame, Instant)>) {
        for (frame, due) in pictures {
            self.picture(&frame, due);
        }
    }

    fn picture(&mut self, frame: &VideoFrame, due: Instant) {
        let now = Instant::now();
        if self.resting_until.is_some_and(|until| now >= until) {
            self.resting_until = None;
        }
        let working = is_enabled() && self.resting_until.is_none() && !is_hidden();
        if !working || self.engine.is_none() {
            self.line.set_delay(None);
            if let Some(engine) = &mut self.engine {
                engine.forget();
            }
            self.cadence = Cadence::default();
            HELPED_RATE.store(0, Ordering::Relaxed);
            return;
        }
        if let Err(err) = self.compare(frame, now, due) {
            write_log(&format!("stopped: {err}"));
            self.engine = None;
            self.line.set_delay(None);
        } else {
            let helping = self.cadence.needs_help();
            let delay = self.to_draw + TURN * self.cadence.reach();
            self.line.set_delay(helping.then_some(delay));
            let rate = self.cadence.rate().filter(|_| helping);
            let rate = rate.map_or(0, |rate| rate.round() as u32);
            HELPED_RATE.store(if rate < 58 { rate } else { 0 }, Ordering::Relaxed);
        }
        self.report_if_due();
    }

    /// Compares a picture with the one before it, and draws those missing
    /// between them. The one before is always the last that arrived, even if
    /// it was a copy: slow changes of light happen there too, and starting
    /// from an older one would show them going back.
    fn compare(&mut self, frame: &VideoFrame, now: Instant, due: Instant) -> Result<(), String> {
        let Some(engine) = &mut self.engine else {
            return Ok(());
        };
        engine.push(frame)?;
        // To rehearse a card busy with something else.
        #[cfg(feature = "preview")]
        if std::env::var_os("SMOOTH_STALL").is_some() && self.report.new % 30 == 15 {
            thread::sleep(Duration::from_millis(120));
        }
        let change = engine.change();
        if change.is_some_and(cadence::is_repeated) {
            self.report.repeated += 1;
            return Ok(());
        }
        self.report.new += 1;
        let helping = self.cadence.needs_help();
        let made = frame.made.unwrap_or_else(|| now - self.started);
        let missing = self.cadence.new_picture(made);
        if !helping {
            self.report.untouched += 1;
            return Ok(());
        }
        let filled = missing.min(self.cadence.reach());
        self.report.unfilled += missing - filled;
        let Some(change) = change.filter(|_| filled > 0) else {
            return Ok(());
        };
        engine.follow()?;
        if cadence::is_upheaval(change) && engine.leftover().is_none_or(cadence::is_another_scene) {
            self.report.scenes += 1;
            return Ok(());
        }
        let mut late = false;
        for place in 1..=filled {
            let turn = due.checked_sub(TURN * (filled + 1 - place)).unwrap_or(due);
            if !self.line.is_open(turn) {
                self.report.late += 1;
                late = true;
                continue;
            }
            match engine.between(place as f32 / (filled + 1) as f32) {
                Ok(drawn) => {
                    if self.line.fill(drawn, turn, due) {
                        self.report.drawn += 1;
                    } else {
                        self.report.late += 1;
                        late = true;
                    }
                }
                Err(_) => self.report.failed += 1,
            }
        }
        let spent = now.elapsed();
        self.report.cost += spent;
        self.report.worst = self.report.worst.max(spent);
        self.to_draw = if late {
            (self.to_draw + MORE).min(*TO_DRAW.end())
        } else {
            (self.to_draw - LESS).max(*TO_DRAW.start())
        };
        self.late_in_a_row = if late { self.late_in_a_row + 1 } else { 0 };
        if self.late_in_a_row >= PATIENCE {
            self.late_in_a_row = 0;
            self.resting_until = Some(now + REST);
            write_log("the graphics card cannot keep up; resting");
        }
        Ok(())
    }

    fn report_if_due(&mut self) {
        let since = *self.report.since.get_or_insert_with(Instant::now);
        let elapsed = since.elapsed();
        if elapsed < REPORT_EVERY {
            return;
        }
        let report = std::mem::take(&mut self.report);
        let seen = Seen::take();
        let secs = elapsed.as_secs_f64();
        write_log(&format!(
            "game={:.0}/s repeated={:.0}/s drawn={:.0}/s cost={:.1}ms worst={:.1}ms \
             untouched={} scenes={} failed={} unfilled={} late={} overlooked={} \
             screen: {:.0}/s held={} worst={} dropped={}",
            f64::from(report.new) / secs,
            f64::from(report.repeated) / secs,
            f64::from(report.drawn) / secs,
            report.cost.as_secs_f64() * 1000.0 / f64::from(report.drawn.max(1)),
            report.worst.as_secs_f64() * 1000.0,
            report.untouched,
            report.scenes,
            report.failed,
            report.unfilled,
            report.late,
            OVERLOOKED.swap(0, Ordering::Relaxed),
            f64::from(seen.pictures) / secs,
            seen.held,
            seen.longest,
            seen.dropped,
        ));
    }
}

/// Kept for this run and the one before, next to the log of the stream.
fn write_log(line: &str) {
    static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let first = STARTED.get().is_none();
    let at = STARTED.get_or_init(Instant::now).elapsed().as_secs();
    let Some(folder) = dirs::cache_dir().map(|cache| cache.join("the-box")) else {
        return;
    };
    let _ = std::fs::create_dir_all(&folder);
    let path = folder.join("smooth.log");
    if first {
        let _ = std::fs::rename(&path, folder.join("prev-smooth.log"));
    }
    let file = std::fs::File::options()
        .create(true)
        .append(true)
        .open(path);
    if let Ok(mut file) = file {
        let _ = writeln!(file, "[+{at}s] {line}");
    }
}
