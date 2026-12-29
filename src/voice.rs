//! Microphone capture for the voice chat.
//!
//! It runs in a pipeline of its own, so an unplugged or broken microphone never
//! reaches the game. Nothing here exists while the microphone is off.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gstreamer::{self as gst, glib, prelude::*};
use gstreamer_app::{AppLeakyType, AppSink, AppSinkCallbacks, AppSrc};

const SOURCES: [&str; 3] = ["pulsesrc", "pipewiresrc", "autoaudiosrc"];
const OPEN_TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(3);
/// Loudness from which the player is taken to be talking, in dBFS.
const SPEECH_DB: f64 = -45.0;

/// Tells apart the echo probes of two streams, as GStreamer finds them by name.
static NEXT_PROBE: AtomicU32 = AtomicU32::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceOptions {
    /// PulseAudio or PipeWire name; empty for the one the system uses.
    pub device: String,
    /// Removes the echo of the game and the noise, and evens out the volume.
    pub cleanup: bool,
    /// Improves the sound of Bluetooth headphones in call mode.
    pub enhance_calls: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicrophoneInfo {
    pub id: String,
    pub name: String,
}

pub enum MicrophoneNews {
    /// Whether the player is talking, several times per second.
    Speaking(bool),
    Lost,
}

pub fn source_factory() -> Option<&'static str> {
    SOURCES
        .into_iter()
        .find(|name| gst::ElementFactory::find(name).is_some())
}

pub fn can_clean_up() -> bool {
    ["webrtcdsp", "webrtcechoprobe"]
        .iter()
        .all(|name| gst::ElementFactory::find(name).is_some())
}

/// Whether a source is not a microphone to choose. Linux lists what the speakers
/// play, and a second, internal entry for Bluetooth headsets while they record.
fn is_hidden_source(properties: &gst::StructureRef) -> bool {
    let is = |key: &str, wanted: &str| {
        properties
            .get::<String>(key)
            .is_ok_and(|text| text == wanted)
    };
    let internal = "api.bluez5.internal";
    is("device.class", "monitor")
        || is("media.class", "Audio/Source/Internal")
        || is(internal, "true")
        || properties.get::<bool>(internal) == Ok(true)
}

/// Microphones the system knows about. Slow: not for the interface thread.
pub fn list_microphones() -> Vec<MicrophoneInfo> {
    if gst::init().is_err() {
        return Vec::new();
    }
    let monitor = gst::DeviceMonitor::new();
    let _ = monitor.add_filter(Some("Audio/Source"), None);
    if monitor.start().is_err() {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let found = monitor
        .devices()
        .into_iter()
        .filter_map(|device| {
            let properties = device.properties()?;
            if is_hidden_source(&properties) {
                return None;
            }
            Some(MicrophoneInfo {
                id: properties.get::<String>("node.name").ok()?,
                name: device.display_name().to_string(),
            })
        })
        .filter(|microphone| seen.insert(microphone.id.clone()))
        .collect();
    monitor.stop();
    found
}

fn description(source: &str, cleanup: bool) -> String {
    let format = "audio/x-raw,format=S16LE,layout=interleaved,rate=48000";
    let (dsp, game) = if cleanup {
        let probe = format!("voice-echo-{}", NEXT_PROBE.fetch_add(1, Ordering::Relaxed));
        (
            format!("! webrtcdsp probe={probe}"),
            format!(
                "appsrc name=game is-live=true format=time ! audioconvert ! audioresample \
                 ! {format},channels=2 ! webrtcechoprobe name={probe} \
                 ! fakesink sync=false async=false"
            ),
        )
    } else {
        Default::default()
    };
    format!(
        "{source} name=microphone ! audioconvert ! audioresample ! {format},channels=1 {dsp} \
         ! level interval=100000000 \
         ! opusenc bitrate=32000 audio-type=voice inband-fec=true packet-loss-percentage=5 \
         ! appsink name=packets sync=false max-buffers=25 drop=true {game}"
    )
}

/// Prepares the source of a pipeline to listen to `device`.
fn set_up_source(pipeline: &gst::Pipeline, source: &str, device: &str) {
    let Some(element) = pipeline.by_name("microphone") else {
        return;
    };
    let has = |name: &str| element.find_property(name).is_some();
    if source == "pulsesrc" {
        element.set_property("client-name", "The Box");
        element.set_property("buffer-time", 80_000i64);
        element.set_property("latency-time", 10_000i64);
    }
    if has("provide-clock") {
        element.set_property("provide-clock", false);
    }
    if !device.is_empty() {
        if let Some(name) = ["device", "target-object"].into_iter().find(|n| has(n)) {
            element.set_property(name, device);
        }
    }
}

/// Waits for the first sound of a pipeline, which proves it works.
fn play(pipeline: &gst::Pipeline) -> Result<(), String> {
    pipeline
        .set_state(gst::State::Playing)
        .map_err(|_| "could not start".to_string())?;
    let (result, state, _) = pipeline.state(Some(OPEN_TIMEOUT));
    if result.is_err() || state != gst::State::Playing {
        return Err("no sound".to_string());
    }
    Ok(())
}

type OnSound = dyn Fn(&[u8]) + Send + Sync;

/// A microphone that hands over plain sound, for the dictation.
pub struct Recording {
    pipeline: gst::Pipeline,
}

impl Recording {
    /// `on_sound` gets 16-bit mono samples, `rate` per second.
    pub fn open(device: &str, rate: u32, on_sound: Arc<OnSound>) -> Result<Self, String> {
        let mut last_error = "no microphone source".to_string();
        for source in SOURCES {
            if gst::ElementFactory::find(source).is_none() {
                continue;
            }
            match Self::start(source, device.trim(), rate, Arc::clone(&on_sound)) {
                Ok(recording) => return Ok(recording),
                Err(err) => last_error = format!("{source}: {err}"),
            }
        }
        Err(last_error)
    }

    fn start(
        source: &str,
        device: &str,
        rate: u32,
        on_sound: Arc<OnSound>,
    ) -> Result<Self, String> {
        let description = format!(
            "{source} name=microphone ! audioconvert ! audioresample \
             ! audio/x-raw,format=S16LE,layout=interleaved,rate={rate},channels=1 \
             ! appsink name=sound sync=false"
        );
        let pipeline = gst::parse::launch(&description)
            .map_err(|err| err.to_string())?
            .downcast::<gst::Pipeline>()
            .map_err(|_| "not a pipeline".to_string())?;
        set_up_source(&pipeline, source, device);
        let recording = Self { pipeline };
        let sink = recording
            .pipeline
            .by_name("sound")
            .and_then(|element| element.downcast::<AppSink>().ok())
            .ok_or("no sound")?;
        sink.set_callbacks(
            AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    if let Some(sound) = sample.buffer().and_then(|b| b.map_readable().ok()) {
                        on_sound(&sound);
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        play(&recording.pipeline)?;
        Ok(recording)
    }

    /// Whether the microphone was unplugged or broke.
    pub fn is_lost(&self) -> bool {
        let kinds = [gst::MessageType::Error, gst::MessageType::Eos];
        self.pipeline
            .bus()
            .is_none_or(|bus| bus.pop_filtered(&kinds).is_some())
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// An open microphone. Dropping it releases the device.
pub struct Microphone {
    pipeline: gst::Pipeline,
    game: Option<AppSrc>,
}

impl Microphone {
    /// Opens the microphone and hands over every Opus packet, stamped with the
    /// clock of `stream` so the listener hears an even voice.
    pub fn open(
        options: &VoiceOptions,
        stream: &gst::Pipeline,
        on_packet: Arc<dyn Fn(gst::Buffer) + Send + Sync>,
    ) -> Result<Self, String> {
        let cleanup = options.cleanup && can_clean_up();
        let mut last_error = "no microphone source".to_string();
        for source in SOURCES {
            if gst::ElementFactory::find(source).is_none() {
                continue;
            }
            match Self::start(
                source,
                options.device.trim(),
                cleanup,
                stream,
                Arc::clone(&on_packet),
            ) {
                Ok(microphone) => return Ok(microphone),
                Err(err) => last_error = format!("{source}: {err}"),
            }
        }
        Err(last_error)
    }

    /// Starts a source and waits for its first sound, which proves it works.
    fn start(
        source: &str,
        device: &str,
        cleanup: bool,
        stream: &gst::Pipeline,
        on_packet: Arc<dyn Fn(gst::Buffer) + Send + Sync>,
    ) -> Result<Self, String> {
        let pipeline = gst::parse::launch(&description(source, cleanup))
            .map_err(|err| err.to_string())?
            .downcast::<gst::Pipeline>()
            .map_err(|_| "not a pipeline".to_string())?;
        let game = pipeline
            .by_name("game")
            .and_then(|element| element.downcast::<AppSrc>().ok());
        if let Some(game) = &game {
            game.set_max_bytes(192_000);
            game.set_leaky_type(AppLeakyType::Downstream);
        }
        set_up_source(&pipeline, source, device);
        let microphone = Self { pipeline, game };
        microphone.deliver(on_packet)?;
        let pipeline = &microphone.pipeline;
        if let Some(clock) = stream.clock() {
            pipeline.use_clock(Some(&clock));
        }
        pipeline.set_start_time(gst::ClockTime::NONE);
        if let Some(base) = stream.base_time() {
            pipeline.set_base_time(base);
        }
        play(pipeline)?;
        Ok(microphone)
    }

    fn deliver(&self, on_packet: Arc<dyn Fn(gst::Buffer) + Send + Sync>) -> Result<(), String> {
        let sink = self
            .pipeline
            .by_name("packets")
            .and_then(|element| element.downcast::<AppSink>().ok())
            .ok_or("no packets")?;
        sink.set_callbacks(
            AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    if let Some(buffer) = sample.buffer_owned() {
                        on_packet(buffer);
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        Ok(())
    }

    /// Where to send a copy of the sound of the game, to take it out of the voice.
    pub fn game_sound(&self) -> Option<&AppSrc> {
        self.game.as_ref()
    }

    pub fn wait_for_news(&self, timeout: Duration) -> Option<MicrophoneNews> {
        let timeout = gst::ClockTime::from_nseconds(timeout.as_nanos() as u64);
        let message = self.pipeline.bus()?.timed_pop_filtered(
            Some(timeout),
            &[
                gst::MessageType::Element,
                gst::MessageType::Error,
                gst::MessageType::Eos,
            ],
        )?;
        match message.view() {
            gst::MessageView::Element(element) => {
                let peaks = element.structure()?.get::<glib::ValueArray>("peak").ok()?;
                let loudest = peaks
                    .iter()
                    .filter_map(|value| value.get::<f64>().ok())
                    .fold(f64::NEG_INFINITY, f64::max);
                Some(MicrophoneNews::Speaking(loudest >= SPEECH_DB))
            }
            _ => Some(MicrophoneNews::Lost),
        }
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bluetooth_headset_is_offered_once() {
        gst::init().unwrap();
        let source = |class: &str| gst::Structure::builder("p").field("media.class", class);
        let hidden = [
            source("Audio/Source/Internal").build(),
            source("Audio/Source")
                .field("api.bluez5.internal", true)
                .build(),
            source("Audio/Source")
                .field("api.bluez5.internal", "true")
                .build(),
            source("Audio/Source")
                .field("device.class", "monitor")
                .build(),
        ];
        assert!(hidden.iter().all(|properties| is_hidden_source(properties)));
        let offered = [
            source("Audio/Source")
                .field("bluez5.loopback", true)
                .build(),
            source("Audio/Source/Virtual").build(),
            source("Audio/Source")
                .field("device.class", "sound")
                .build(),
        ];
        assert!(!offered
            .iter()
            .any(|properties| is_hidden_source(properties)));
    }
}
