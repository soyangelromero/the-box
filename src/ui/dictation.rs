//! Dictation into the text box with Superwhisper, when it is installed. It
//! writes into whatever has the focus; here it is only started and followed.

use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk4::prelude::*;
use gtk4::{gio, glib};

const PROGRAM: &str = "superwhisper";
/// `Esc` reaches both Superwhisper, which cancels, and the app a bit later.
const ESCAPE_GRACE: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Listening,
    /// The voice is on its way to becoming text.
    Writing,
}

/// Reads a line of `superwhisper status --bar --follow`.
fn phase_of(line: &str) -> Phase {
    let status: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
    match status["class"].as_str().unwrap_or_default() {
        "recording" | "warming" => Phase::Listening,
        "stopping" | "transcribing" | "vocabulary" | "cleaning" | "delivering" => Phase::Writing,
        _ => Phase::Idle,
    }
}

fn find_program() -> Option<PathBuf> {
    glib::find_program_in_path(PROGRAM).or_else(|| {
        // Applications started from the desktop may not have it in the path.
        let local = glib::home_dir().join(".local/bin").join(PROGRAM);
        local.is_file().then_some(local)
    })
}

pub struct Dictation {
    program: PathBuf,
    phase: Cell<Phase>,
    ended: Cell<Option<Instant>>,
    /// A command to start or stop has not been answered yet.
    asking: Cell<bool>,
    follower: RefCell<Option<gio::Subprocess>>,
    /// Gets the phase, and whether starting or stopping failed.
    on_change: Box<dyn Fn(Phase, bool)>,
}

impl Dictation {
    /// Nothing if Superwhisper is not installed.
    pub fn new(on_change: impl Fn(Phase, bool) + 'static) -> Option<Rc<Self>> {
        Some(Rc::new(Self {
            program: find_program()?,
            phase: Cell::new(Phase::Idle),
            ended: Cell::new(None),
            asking: Cell::new(false),
            follower: RefCell::new(None),
            on_change: Box::new(on_change),
        }))
    }

    pub fn phase(&self) -> Phase {
        self.phase.get()
    }

    /// Whether an `Esc` pressed now is meant for the dictation.
    pub fn takes_escape(&self) -> bool {
        let just_ended = |at: Instant| at.elapsed() < ESCAPE_GRACE;
        self.phase.get() != Phase::Idle || self.ended.get().is_some_and(just_ended)
    }

    fn run(&self, arguments: &[&str], flags: gio::SubprocessFlags) -> Option<gio::Subprocess> {
        let program = self.program.as_os_str();
        let command: Vec<&OsStr> = std::iter::once(program)
            .chain(arguments.iter().map(OsStr::new))
            .collect();
        gio::Subprocess::newv(&command, flags | gio::SubprocessFlags::STDERR_SILENCE).ok()
    }

    fn set_phase(&self, phase: Phase) {
        let before = self.phase.replace(phase);
        if before == phase {
            return;
        }
        if phase == Phase::Idle {
            self.ended.set(Some(Instant::now()));
        }
        (self.on_change)(phase, false);
    }

    /// Follows the dictation, also when its own shortcut starts it.
    pub fn follow(self: &Rc<Self>) {
        self.unfollow();
        let arguments = ["status", "--bar", "--follow"];
        let Some(process) = self.run(&arguments, gio::SubprocessFlags::STDOUT_PIPE) else {
            return;
        };
        let Some(output) = process.stdout_pipe() else {
            return;
        };
        self.follower.replace(Some(process.clone()));
        let lines = gio::DataInputStream::new(&output);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            loop {
                let line = lines.read_line_utf8_future(glib::Priority::DEFAULT).await;
                let Some(this) = weak.upgrade() else {
                    return;
                };
                if this.follower.borrow().as_ref() != Some(&process) {
                    return;
                }
                let Ok(Some(line)) = line else {
                    this.set_phase(Phase::Idle);
                    return;
                };
                this.set_phase(phase_of(&line));
            }
        });
    }

    /// Stops following; a dictation under way would end up in the game.
    pub fn unfollow(&self) {
        if self.phase.replace(Phase::Idle) != Phase::Idle {
            self.cancel();
        }
        self.ended.set(None);
        if let Some(process) = self.follower.take() {
            process.force_exit();
        }
    }

    pub fn cancel(&self) {
        self.run(&["cancel"], gio::SubprocessFlags::STDOUT_SILENCE);
    }

    /// Starts listening, or finishes and writes what was heard.
    pub fn toggle(self: &Rc<Self>) {
        if self.phase.get() == Phase::Writing || self.asking.replace(true) {
            return;
        }
        let process = self.run(&["record"], gio::SubprocessFlags::STDOUT_SILENCE);
        let this = Rc::clone(self);
        glib::spawn_future_local(async move {
            let done = match process {
                Some(process) => process.wait_check_future().await.is_ok(),
                None => false,
            };
            this.asking.set(false);
            if !done {
                (this.on_change)(this.phase.get(), true);
            }
        });
    }
}

impl Drop for Dictation {
    fn drop(&mut self) {
        self.unfollow();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_of_superwhisper_gives_the_phase() {
        let phase = |class: &str| phase_of(&format!(r#"{{"text": "󰔟", "class": "{class}"}}"#));
        assert_eq!(phase("idle"), Phase::Idle);
        assert_eq!(phase("recording"), Phase::Listening);
        assert_eq!(phase("transcribing"), Phase::Writing);
        assert_eq!(phase("something new"), Phase::Idle);
        assert_eq!(phase_of(""), Phase::Idle);
    }
}
