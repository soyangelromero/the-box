//! Dictation for a text field. Superwhisper writes into whatever has the focus,
//! so it is only started and followed; The Box hands over the text it heard.

use std::cell::{Cell, RefCell};
use std::env;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk4::prelude::*;
use gtk4::{gio, glib};

use crate::config::{AppConfig, DictationEngine, DictationLanguage};
use crate::i18n::tr;
use crate::speech::{self, Report};

const PROGRAM: &str = "superwhisper";
/// `Esc` reaches both Superwhisper, which cancels, and the app a bit later.
const ESCAPE_GRACE: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    /// The microphone is not ready yet.
    Opening,
    Listening,
    /// The voice is on its way to becoming text.
    Writing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    Superwhisper,
    NoMicrophone,
    NothingHeard,
    Broken,
}

impl Problem {
    pub fn text(self) -> &'static str {
        match self {
            Self::Superwhisper => tr(
                "Superwhisper no pudo empezar a dictar.",
                "Superwhisper could not start dictating.",
                "O Superwhisper não conseguiu começar a ditar.",
            ),
            Self::NoMicrophone => tr(
                "No pudimos abrir el micrófono. Revisa que esté conectado.",
                "We could not open the microphone. Check that it is connected.",
                "Não conseguimos abrir o microfone. Verifique se está conectado.",
            ),
            Self::NothingHeard => tr(
                "No oímos ninguna voz. Revisa qué micrófono está elegido.",
                "We heard no voice. Check which microphone is chosen.",
                "Não ouvimos nenhuma voz. Verifique qual microfone está escolhido.",
            ),
            Self::Broken => tr(
                "El dictado falló. Prueba otra vez.",
                "The dictation failed. Try again.",
                "O ditado falhou. Tente de novo.",
            ),
        }
    }
}

pub enum News {
    Phase,
    Failed(Problem),
    /// What was said, to write it down. Superwhisper does that by itself.
    Text(String),
}

/// How the player wants to dictate.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DictationChoice {
    pub engine: DictationEngine,
    pub language: DictationLanguage,
    pub microphone: String,
}

impl DictationChoice {
    pub fn from_config(config: &AppConfig) -> Self {
        Self {
            engine: config.dictation_engine,
            language: config.dictation_language,
            microphone: config.microphone_device.clone(),
        }
    }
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

fn find_superwhisper() -> Option<PathBuf> {
    glib::find_program_in_path(PROGRAM).or_else(|| {
        // Applications started from the desktop may not have it in the path.
        let local = glib::home_dir().join(".local/bin").join(PROGRAM);
        local.is_file().then_some(local)
    })
}

/// Which one dictates, also while the player has not chosen.
pub fn engine_in_use(chosen: DictationEngine) -> DictationEngine {
    match chosen {
        DictationEngine::Auto if find_superwhisper().is_some() => DictationEngine::Superwhisper,
        DictationEngine::Auto => DictationEngine::TheBox,
        chosen => chosen,
    }
}

/// This same program, even if an update replaced its file meanwhile.
fn this_program() -> PathBuf {
    env::current_exe()
        .ok()
        .filter(|path| path.is_file())
        .unwrap_or_else(|| "/proc/self/exe".into())
}

fn run_superwhisper(arguments: &[&str], flags: gio::SubprocessFlags) -> Option<gio::Subprocess> {
    let program = find_superwhisper()?;
    let command: Vec<&OsStr> = std::iter::once(program.as_os_str())
        .chain(arguments.iter().map(OsStr::new))
        .collect();
    gio::Subprocess::newv(&command, flags | gio::SubprocessFlags::STDERR_SILENCE).ok()
}

pub struct Dictation {
    choice: RefCell<DictationChoice>,
    engine: Cell<DictationEngine>,
    phase: Cell<Phase>,
    ended: Cell<Option<Instant>>,
    /// A command to start or stop has not been answered yet.
    asking: Cell<bool>,
    /// The one that tells the phase: the status of Superwhisper, or the
    /// dictation of The Box itself.
    process: RefCell<Option<gio::Subprocess>>,
    on_news: Box<dyn Fn(News)>,
}

impl Dictation {
    pub fn new(on_news: impl Fn(News) + 'static) -> Rc<Self> {
        Rc::new(Self {
            choice: RefCell::default(),
            engine: Cell::new(DictationEngine::TheBox),
            phase: Cell::new(Phase::Idle),
            ended: Cell::new(None),
            asking: Cell::new(false),
            process: RefCell::new(None),
            on_news: Box::new(on_news),
        })
    }

    pub fn phase(&self) -> Phase {
        self.phase.get()
    }

    /// Whether The Box dictates, and so needs its model.
    pub fn is_own(&self) -> bool {
        self.engine.get() == DictationEngine::TheBox
    }

    /// Whether an `Esc` pressed now is meant for the dictation.
    pub fn takes_escape(&self) -> bool {
        let just_ended = |at: Instant| at.elapsed() < ESCAPE_GRACE;
        self.phase.get() != Phase::Idle || self.ended.get().is_some_and(just_ended)
    }

    fn set_phase(&self, phase: Phase) {
        let before = self.phase.replace(phase);
        if before == phase {
            return;
        }
        if phase == Phase::Idle {
            self.ended.set(Some(Instant::now()));
        }
        (self.on_news)(News::Phase);
    }

    /// Gets ready to dictate the way the player chose.
    pub fn follow(self: &Rc<Self>, choice: DictationChoice) {
        self.unfollow();
        self.engine.set(engine_in_use(choice.engine));
        self.choice.replace(choice);
        if !self.is_own() {
            self.follow_superwhisper();
        }
    }

    /// Stops following; a dictation under way would end up in the game.
    pub fn unfollow(&self) {
        let dictating = self.phase.replace(Phase::Idle) != Phase::Idle;
        if dictating && !self.is_own() {
            run_superwhisper(&["cancel"], gio::SubprocessFlags::STDOUT_SILENCE);
        }
        self.ended.set(None);
        self.stop_process();
    }

    fn stop_process(&self) {
        if let Some(process) = self.process.take() {
            process.force_exit();
        }
    }

    pub fn cancel(&self) {
        if self.is_own() {
            self.stop_process();
            self.set_phase(Phase::Idle);
        } else {
            run_superwhisper(&["cancel"], gio::SubprocessFlags::STDOUT_SILENCE);
        }
    }

    /// Starts listening, or finishes and writes what was heard.
    pub fn toggle(self: &Rc<Self>) {
        match (self.phase.get(), self.is_own()) {
            (Phase::Opening | Phase::Writing, _) => {}
            (_, false) => self.toggle_superwhisper(),
            (Phase::Idle, true) => self.listen(),
            (Phase::Listening, true) => {
                self.set_phase(Phase::Writing);
                let process = self.process.borrow().clone();
                // It listens until this closes.
                if let Some(input) = process.and_then(|process| process.stdin_pipe()) {
                    let _ = input.close(gio::Cancellable::NONE);
                }
            }
        }
    }

    /// Calls `on_line` with every line `process` writes, and with nothing when
    /// it ends, for as long as it is the one being followed.
    fn read_lines(
        self: &Rc<Self>,
        process: gio::Subprocess,
        on_line: impl Fn(&Rc<Self>, Option<&str>) + 'static,
    ) {
        self.process.replace(Some(process.clone()));
        let Some(output) = process.stdout_pipe() else {
            return on_line(self, None);
        };
        let lines = gio::DataInputStream::new(&output);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            loop {
                let line = lines.read_line_utf8_future(glib::Priority::DEFAULT).await;
                let Some(this) = weak.upgrade() else {
                    return;
                };
                if this.process.borrow().as_ref() != Some(&process) {
                    return;
                }
                let line = line.ok().flatten();
                on_line(&this, line.as_deref());
                if line.is_none() {
                    return;
                }
            }
        });
    }

    fn follow_superwhisper(self: &Rc<Self>) {
        let arguments = ["status", "--bar", "--follow"];
        if let Some(process) = run_superwhisper(&arguments, gio::SubprocessFlags::STDOUT_PIPE) {
            self.read_lines(process, |this, line| {
                this.set_phase(line.map_or(Phase::Idle, phase_of));
            });
        }
    }

    fn toggle_superwhisper(self: &Rc<Self>) {
        if self.asking.replace(true) {
            return;
        }
        let process = run_superwhisper(&["record"], gio::SubprocessFlags::STDOUT_SILENCE);
        let this = Rc::clone(self);
        glib::spawn_future_local(async move {
            let done = match process {
                Some(process) => process.wait_check_future().await.is_ok(),
                None => false,
            };
            this.asking.set(false);
            if !done {
                (this.on_news)(News::Failed(Problem::Superwhisper));
            }
        });
    }

    fn listen(self: &Rc<Self>) {
        let program = this_program();
        let choice = self.choice.borrow().clone();
        let command: [&OsStr; 4] = [
            program.as_os_str(),
            speech::DICTATE_FLAG.as_ref(),
            choice.language.code().as_ref(),
            choice.microphone.as_ref(),
        ];
        let flags = gio::SubprocessFlags::STDIN_PIPE | gio::SubprocessFlags::STDOUT_PIPE;
        let Ok(process) = gio::Subprocess::newv(&command, flags) else {
            return (self.on_news)(News::Failed(Problem::Broken));
        };
        self.set_phase(Phase::Opening);
        self.read_lines(process, |this, line| {
            let report = match line {
                Some(line) => match Report::parse(line) {
                    Some(report) => Some(report),
                    None => return,
                },
                None => None,
            };
            let news = match report {
                Some(Report::Listening) => return this.set_phase(Phase::Listening),
                Some(Report::Writing) => return this.set_phase(Phase::Writing),
                Some(Report::NoMicrophone) => News::Failed(Problem::NoMicrophone),
                Some(Report::Text(text)) if text.is_empty() => News::Failed(Problem::NothingHeard),
                Some(Report::Text(text)) => News::Text(text),
                // It ended without giving a text.
                None => News::Failed(Problem::Broken),
            };
            // Nothing else is expected from it.
            this.process.take();
            this.set_phase(Phase::Idle);
            (this.on_news)(news);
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

    #[test]
    fn a_choice_of_the_player_is_never_replaced() {
        for chosen in [DictationEngine::Superwhisper, DictationEngine::TheBox] {
            assert_eq!(engine_in_use(chosen), chosen);
        }
        assert_ne!(engine_in_use(DictationEngine::Auto), DictationEngine::Auto);
    }
}
