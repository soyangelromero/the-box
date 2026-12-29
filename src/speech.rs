//! Dictation on this computer, with the speech model of TinyASR.
//!
//! It listens and recognizes in a process of its own (`--dictate`): whatever
//! happens there cannot end the game, and its memory goes away with it.

use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use gtk4::glib;
use tinyasr::{Models, Transcription};

use crate::atomic_file::tmp_path;
use crate::config::app_data_dir;
use crate::voice::Recording;

pub const DICTATE_FLAG: &str = "--dictate";
/// What has to be downloaded, in MB.
pub const DOWNLOAD_MB: u64 = (RECOGNIZER.packed + VOICE_DETECTOR.packed) / 1_000_000;

/// The same files, at a version that never changes.
const SOURCES: [&str; 2] = [
    "https://huggingface.co/TelegramMessenger/TinyASR/resolve/0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239/models",
    "https://raw.githubusercontent.com/dkaraush/tinyasr/c2e03f26442ab2e4b9e14c3919a85eede2f86d84/models",
];
/// Spanish, English, Portuguese and Italian.
const RECOGNIZER: ModelFile = ModelFile {
    name: "en-es-it-pt.tzf",
    packed: 32_201_841,
    size: 36_923_569,
    sha256: "93d31b5893148bc52012611ad0075fd84d1b51eee5b32bac8fca39fa1c8afdf3",
};
const VOICE_DETECTOR: ModelFile = ModelFile {
    name: "silero_vad.onnx",
    packed: 1_936_861,
    size: 2_204_103,
    sha256: "f6f4407b41e05e277e7f5cfd9b9ae957b1dfe763c6076a934734c0b448e09b31",
};
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(20 * 60);

const RATE: usize = tinyasr::SAMPLE_RATE as usize;
/// A dictation somebody forgot about ends here.
const LONGEST: Duration = Duration::from_secs(120);
/// What the microphone still had on its way when the player finished.
const LAST_WORDS: Duration = Duration::from_millis(150);

struct ModelFile {
    name: &'static str,
    /// Bytes to download.
    packed: u64,
    /// Bytes once unpacked, and what they have to add up to.
    size: u64,
    sha256: &'static str,
}

impl ModelFile {
    fn is_in(&self, folder: &Path) -> bool {
        fs::metadata(folder.join(self.name)).is_ok_and(|file| file.len() == self.size)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelState {
    Missing,
    /// With the percentage done.
    Downloading(u8),
    /// The last download did not work.
    Failed,
    Ready,
}

static STATE: Mutex<ModelState> = Mutex::new(ModelState::Missing);

fn set_state(state: ModelState) -> ModelState {
    let mut current = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    std::mem::replace(&mut current, state)
}

fn folder() -> PathBuf {
    app_data_dir().join("dictation")
}

pub fn model_state() -> ModelState {
    let state = *STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let folder = folder();
    match state {
        ModelState::Downloading(_) => state,
        _ if RECOGNIZER.is_in(&folder) && VOICE_DETECTOR.is_in(&folder) => ModelState::Ready,
        ModelState::Failed => state,
        _ => ModelState::Missing,
    }
}

/// Deletes the model, to get its space back.
pub fn remove_model() {
    if matches!(model_state(), ModelState::Downloading(_)) {
        return;
    }
    let folder = folder();
    for file in [&RECOGNIZER, &VOICE_DETECTOR] {
        let _ = fs::remove_file(folder.join(file.name));
    }
    let _ = fs::remove_dir(folder);
    set_state(ModelState::Missing);
}

/// Downloads the model in the background. `on_change` runs in that thread every
/// time [`model_state`] changes.
pub fn download_model(on_change: impl Fn() + Send + 'static) {
    if model_state() == ModelState::Ready
        || matches!(
            set_state(ModelState::Downloading(0)),
            ModelState::Downloading(_)
        )
    {
        return;
    }
    thread::spawn(move || {
        on_change();
        let result = download_into(&folder(), &|percent| {
            let now = ModelState::Downloading(percent);
            if set_state(now) != now {
                on_change();
            }
        });
        set_state(match result {
            Ok(()) => ModelState::Ready,
            Err(err) => {
                eprintln!("the-box: could not download the dictation model: {err}");
                ModelState::Failed
            }
        });
        on_change();
    });
}

fn download_into(folder: &Path, on_percent: &dyn Fn(u8)) -> Result<(), String> {
    fs::create_dir_all(folder).map_err(|err| err.to_string())?;
    let agent = ureq::config::Config::builder()
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(CONNECT_TIMEOUT))
        .timeout_recv_body(Some(DOWNLOAD_TIMEOUT))
        .build()
        .new_agent();
    let total = RECOGNIZER.packed + VOICE_DETECTOR.packed;
    let mut before = 0;
    for file in [&VOICE_DETECTOR, &RECOGNIZER] {
        if !file.is_in(folder) {
            let on_bytes = |bytes: u64| {
                let percent = (before + bytes.min(file.packed)) * 100 / total;
                on_percent(percent as u8);
            };
            let mut result = Err(String::new());
            for source in SOURCES {
                let url = format!("{source}/{}.gz", file.name);
                result = download_file(&agent, &url, file, folder, &on_bytes);
                match &result {
                    Ok(()) => break,
                    Err(err) => eprintln!("the-box: {url}: {err}"),
                }
            }
            result?;
        }
        before += file.packed;
    }
    Ok(())
}

fn download_file(
    agent: &ureq::Agent,
    url: &str,
    file: &ModelFile,
    folder: &Path,
    on_bytes: &dyn Fn(u64),
) -> Result<(), String> {
    let response = agent.get(url).call().map_err(|err| err.to_string())?;
    let body = response.into_body().into_reader();
    unpack(body, file, &folder.join(file.name), on_bytes)
}

/// Tells how much has been read through it.
struct Counted<'a, R> {
    inner: R,
    read: u64,
    on_bytes: &'a dyn Fn(u64),
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.read += count as u64;
        (self.on_bytes)(self.read);
        Ok(count)
    }
}

/// Unpacks `packed` to `path`, only if it is exactly the file it should be.
fn unpack(
    packed: impl Read,
    file: &ModelFile,
    path: &Path,
    on_bytes: &dyn Fn(u64),
) -> Result<(), String> {
    let temporary = tmp_path(path);
    let result = write_checked(packed, file, &temporary, on_bytes)
        .and_then(|()| fs::rename(&temporary, path).map_err(|err| err.to_string()));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn write_checked(
    packed: impl Read,
    file: &ModelFile,
    path: &Path,
    on_bytes: &dyn Fn(u64),
) -> Result<(), String> {
    let counted = Counted {
        inner: packed,
        read: 0,
        on_bytes,
    };
    let unpacked = flate2::bufread::GzDecoder::new(BufReader::with_capacity(1 << 16, counted));
    let mut unpacked = unpacked.take(file.size + 1);
    let mut checksum = glib::Checksum::new(glib::ChecksumType::Sha256).ok_or("no SHA-256")?;
    let mut out = File::create(path).map_err(|err| err.to_string())?;
    let mut buffer = vec![0; 1 << 16];
    loop {
        let count = match unpacked.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.to_string()),
        };
        checksum.update(&buffer[..count]);
        out.write_all(&buffer[..count])
            .map_err(|err| err.to_string())?;
    }
    if checksum.string().as_deref() != Some(file.sha256) {
        return Err("it is not the file it should be".to_string());
    }
    out.sync_all().map_err(|err| err.to_string())
}

/// What the process that dictates says, a line each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Report {
    /// The microphone is open.
    Listening,
    /// The player finished.
    Writing,
    /// The microphone could not be opened.
    NoMicrophone,
    /// What was said, or nothing if no voice was heard.
    Text(String),
}

impl Report {
    pub fn parse(line: &str) -> Option<Self> {
        match line {
            "listening" => Some(Self::Listening),
            "writing" => Some(Self::Writing),
            "no-microphone" => Some(Self::NoMicrophone),
            _ => line.strip_prefix("text ").map(|t| Self::Text(t.into())),
        }
    }

    fn line(&self) -> String {
        match self {
            Self::Listening => "listening".to_string(),
            Self::Writing => "writing".to_string(),
            Self::NoMicrophone => "no-microphone".to_string(),
            Self::Text(text) => format!("text {text}"),
        }
    }

    /// Nobody is left to read it if this fails, and the process is about to end.
    fn send(&self) {
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{}", self.line()).and_then(|()| out.flush());
    }
}

/// The process of `--dictate <language> [microphone]`. It listens until its
/// input closes and then writes what it heard. The exit code is not zero if it
/// could not get that far.
pub fn run_dictation(language: &str, device: &str) -> i32 {
    // It may be long to load: that is done while the player talks.
    let models = thread::spawn(load_models);
    let sound = Arc::new(Mutex::new(Vec::<f32>::new()));
    let recording = gstreamer::init()
        .map_err(|err| err.to_string())
        .and_then(|()| {
            let sound = Arc::clone(&sound);
            let on_sound = move |bytes: &[u8]| {
                let mut sound = sound.lock().unwrap_or_else(PoisonError::into_inner);
                sound.extend(bytes.as_chunks().0.iter().map(|two| sample(*two)));
            };
            Recording::open(device, RATE as u32, Arc::new(on_sound))
        });
    let recording = match recording {
        Ok(recording) => recording,
        Err(err) => {
            eprintln!("the-box: no microphone to dictate: {err}");
            Report::NoMicrophone.send();
            return 0;
        }
    };
    Report::Listening.send();
    wait_for_the_end(&recording);
    drop(recording);
    Report::Writing.send();

    let models = match models.join() {
        Ok(Ok(models)) => models,
        Ok(Err(err)) => {
            eprintln!("the-box: could not load the dictation model: {err}");
            return 1;
        }
        Err(_) => return 1,
    };
    let sound = std::mem::take(&mut *sound.lock().unwrap_or_else(PoisonError::into_inner));
    match transcribe(&models, language, &sound) {
        Ok(text) => {
            Report::Text(text).send();
            0
        }
        Err(err) => {
            eprintln!("the-box: could not dictate: {err}");
            1
        }
    }
}

fn sample(bytes: [u8; 2]) -> f32 {
    f32::from(i16::from_le_bytes(bytes)) / 32768.0
}

fn wait_for_the_end(recording: &Recording) {
    let (finished, wait) = mpsc::channel();
    thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
        let _ = finished.send(());
    });
    let started = Instant::now();
    while wait.recv_timeout(Duration::from_millis(100)).is_err() {
        if recording.is_lost() || started.elapsed() > LONGEST {
            return;
        }
    }
    thread::sleep(LAST_WORDS);
}

fn load_models() -> Result<Models, String> {
    let folder = folder();
    let recognizer = folder.join(RECOGNIZER.name);
    let mut models = Models::load_file(recognizer, folder.join(VOICE_DETECTOR.name))?;
    // The rest of the processor is for the game.
    let threads = thread::available_parallelism().map_or(1, |count| count.get() / 2);
    models.set_threads(threads.clamp(1, 4));
    Ok(models)
}

fn transcribe(models: &Models, language: &str, sound: &[f32]) -> Result<String, String> {
    let mut transcription = Transcription::new(models, language, tinyasr::DEFAULT_BEAM)?;
    transcription.push(sound);
    transcription.finish();
    let mut text = String::new();
    for word in transcription.flatten() {
        if !word.join && !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&word.text);
    }
    Ok(tidy(&text))
}

/// Leaves the text as somebody would type it in a game: in one line, and with no
/// full stop after a single sentence, which would spoil a name or a search.
fn tidy(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    // The model writes them when the last sentence sounds unfinished.
    let line = line.trim_end_matches("...").trim_end_matches('…');
    let single = line.find(['.', '?', '!']) == line.rfind('.');
    match line.strip_suffix('.') {
        Some(rest) if single => rest.to_string(),
        _ => line.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn packed(content: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        encoder.write_all(content).unwrap();
        encoder.finish().unwrap()
    }

    const HOLA: ModelFile = ModelFile {
        name: "hola",
        packed: 24,
        size: 4,
        sha256: "b221d9dbb083a7f33428d7c2a3c3198ae925614d70210e28716ccaa7cd4ddb79",
    };

    #[test]
    fn only_the_expected_file_is_kept() {
        let folder = std::env::temp_dir().join(format!("the-box-speech-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join(HOLA.name);

        let seen = Cell::new(0);
        let good = packed(b"hola");
        unpack(&good[..], &HOLA, &path, &|bytes| seen.set(bytes)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"hola");
        assert_eq!(seen.get(), good.len() as u64);
        assert!(HOLA.is_in(&folder));
        fs::remove_file(&path).unwrap();

        let other = packed(b"halo");
        let long = packed(&[b'a'; 100_000]);
        let bad: [&[u8]; 4] = [&other, &long, &good[..good.len() - 9], b"<html>"];
        for bytes in bad {
            assert!(unpack(bytes, &HOLA, &path, &|_| ()).is_err());
        }
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
        fs::remove_dir(&folder).unwrap();
    }

    #[test]
    fn reports_survive_the_trip() {
        for report in [
            Report::Listening,
            Report::Writing,
            Report::NoMicrophone,
            Report::Text("¿Jugamos otra?".to_string()),
            Report::Text(String::new()),
        ] {
            assert_eq!(Report::parse(&report.line()), Some(report));
        }
        assert_eq!(Report::parse("something else"), None);
    }

    #[test]
    fn a_text_reads_like_a_typed_one() {
        assert_eq!(tidy("Halo Infinite."), "Halo Infinite");
        assert_eq!(tidy("Voy por la derecha..."), "Voy por la derecha");
        assert_eq!(tidy("¿Jugamos otra?"), "¿Jugamos otra?");
        assert_eq!(tidy("Hola. Ya voy."), "Hola. Ya voy.");
        assert_eq!(tidy("¿Listos? Vamos."), "¿Listos? Vamos.");
        assert_eq!(tidy("Hola.\n\nYa voy"), "Hola. Ya voy");
        assert_eq!(tidy(""), "");
    }
}
