//! Better sound for Bluetooth headphones in call mode.
//!
//! While something uses their microphone they play mono, up to about 8 kHz. The
//! rest is gone, so this makes the most of what is left: it brings out voices
//! and footsteps, makes up for the highs the system loses on the way and raises
//! quiet sounds. It leaves the sound untouched, at no cost, in any other mode.

use std::f32::consts::{PI, SQRT_2};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use gstreamer::{self as gst, prelude::*};

/// Quiet sounds rise by this much and loud ones less, down to nothing, in decibels.
const MAX_GAIN_DB: f32 = 12.0;
const THRESHOLD_DB: f32 = -27.0;
const RATIO: f32 = 2.5;
/// From here on, peaks are rounded instead of cut.
const KNEE: f32 = 0.7;
const FADE_SECONDS: f32 = 0.05;

#[derive(Clone, Copy, Default)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Biquad {
    fn new(b: [f32; 3], a: [f32; 3]) -> Self {
        Self {
            b: b.map(|value| value / a[0]),
            a: [a[1] / a[0], a[2] / a[0]],
            z: [0.0; 2],
        }
    }

    fn high_pass(rate: f32, frequency: f32) -> Self {
        let (sin, cos) = (2.0 * PI * frequency / rate).sin_cos();
        let alpha = sin / SQRT_2;
        let edge = (1.0 + cos) / 2.0;
        Self::new(
            [edge, -2.0 * edge, edge],
            [1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        )
    }

    fn peak(rate: f32, frequency: f32, q: f32, gain_db: f32) -> Self {
        let (sin, cos) = (2.0 * PI * frequency / rate).sin_cos();
        let alpha = sin / (2.0 * q);
        let gain = 10f32.powf(gain_db / 40.0);
        Self::new(
            [1.0 + alpha * gain, -2.0 * cos, 1.0 - alpha * gain],
            [1.0 + alpha / gain, -2.0 * cos, 1.0 - alpha / gain],
        )
    }

    fn run(&mut self, input: f32) -> f32 {
        let output = self.b[0] * input + self.z[0];
        self.z[0] = self.b[1] * input - self.a[0] * output + self.z[1];
        self.z[1] = self.b[2] * input - self.a[1] * output;
        output
    }
}

/// Follows the loudness and answers with how much to raise the sound.
#[derive(Default)]
struct Leveler {
    attack: f32,
    release: f32,
    power: f32,
    gain: f32,
    age: u32,
}

impl Leveler {
    fn new(rate: f32) -> Self {
        let pace = |seconds: f32| 1.0 - (-1.0 / (seconds * rate)).exp();
        Self {
            attack: pace(0.004),
            release: pace(0.2),
            gain: 1.0,
            ..Self::default()
        }
    }

    fn run(&mut self, input: f32) -> f32 {
        let power = input * input;
        let pace = if power > self.power {
            self.attack
        } else {
            self.release
        };
        self.power += pace * (power - self.power);
        // The logarithm is the costly part, and loudness does not change so fast.
        if self.age == 0 {
            let level = 10.0 * (self.power + 1e-12).log10();
            let excess = (level - THRESHOLD_DB).max(0.0);
            let gain_db = (MAX_GAIN_DB - excess * (1.0 - 1.0 / RATIO)).max(0.0);
            self.gain = 10f32.powf(gain_db / 20.0);
        }
        self.age = (self.age + 1) % 16;
        input * self.gain
    }
}

fn round_peak(value: f32) -> f32 {
    let size = value.abs();
    if size <= KNEE {
        return value;
    }
    let room = 1.0 - KNEE;
    value.signum() * (KNEE + room * ((size - KNEE) / room).tanh())
}

struct Enhancer {
    rate: u32,
    filters: [Biquad; 4],
    leveler: Leveler,
    /// 0 leaves the sound as it was, 1 replaces it.
    mix: f32,
    fade: f32,
}

impl Enhancer {
    fn new(rate: u32) -> Self {
        let hz = rate as f32;
        Self {
            rate,
            filters: [
                Biquad::high_pass(hz, 90.0),
                Biquad::peak(hz, 300.0, 0.9, -2.0),
                Biquad::peak(hz, 3000.0, 0.8, 4.0),
                Biquad::peak(hz, 7000.0, 2.0, 6.0),
            ],
            leveler: Leveler::new(hz),
            mix: 0.0,
            fade: 1.0 / (FADE_SECONDS * hz),
        }
    }

    fn is_idle(&self, on: bool) -> bool {
        !on && self.mix == 0.0
    }

    fn run<S: Copy>(
        &mut self,
        on: bool,
        channels: usize,
        samples: &mut [S],
        read: impl Fn(S) -> f32,
        write: impl Fn(f32) -> S,
    ) {
        for frame in samples.chunks_exact_mut(channels) {
            let mono = frame.iter().map(|sample| read(*sample)).sum::<f32>() / channels as f32;
            let filtered = self
                .filters
                .iter_mut()
                .fold(mono, |sound, filter| filter.run(sound));
            let better = round_peak(self.leveler.run(filtered));
            let step = if on { self.fade } else { -self.fade };
            self.mix = (self.mix + step).clamp(0.0, 1.0);
            for sample in frame {
                let old = read(*sample);
                *sample = write(old + self.mix * (better - old));
            }
        }
        if self.is_idle(on) {
            *self = Self::new(self.rate);
        }
    }
}

/// Lets `on` decide, at any moment, whether the sound through `pad` is improved.
pub fn install(pad: &gst::Pad, on: Arc<AtomicBool>) {
    let enhancer: Mutex<Option<Enhancer>> = Mutex::new(None);
    pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
        let on = on.load(Ordering::Relaxed);
        let mut enhancer = enhancer.lock().unwrap_or_else(PoisonError::into_inner);
        if enhancer.as_ref().map_or(!on, |old| old.is_idle(on)) {
            return gst::PadProbeReturn::Ok;
        }
        let format = pad.current_caps().and_then(|caps| {
            let caps = caps.structure(0)?;
            Some((
                caps.get::<String>("format").ok()?,
                caps.get::<i32>("rate").ok().filter(|rate| *rate > 0)? as u32,
                caps.get::<i32>("channels")
                    .ok()
                    .filter(|count| *count > 0)? as usize,
            ))
        });
        let (Some((format, rate, channels)), Some(buffer)) = (format, info.buffer_mut()) else {
            return gst::PadProbeReturn::Ok;
        };
        if enhancer.as_ref().is_none_or(|old| old.rate != rate) {
            *enhancer = Some(Enhancer::new(rate));
        }
        let (Some(enhancer), Ok(mut data)) = (enhancer.as_mut(), buffer.make_mut().map_writable())
        else {
            return gst::PadProbeReturn::Ok;
        };
        // SAFETY: every bit pattern is a valid sample, and the unaligned ends
        // that `align_to_mut` leaves out are empty for GStreamer's buffers.
        match format.as_str() {
            "F32LE" => {
                let samples = unsafe { data.align_to_mut::<f32>().1 };
                enhancer.run(on, channels, samples, |sample| sample, |sound| sound);
            }
            "S16LE" => {
                let samples = unsafe { data.align_to_mut::<i16>().1 };
                enhancer.run(
                    on,
                    channels,
                    samples,
                    |sample| f32::from(sample) / 32_768.0,
                    |sound| (sound * 32_767.0) as i16,
                );
            }
            _ => {}
        }
        gst::PadProbeReturn::Ok
    });
}

/// Tells whether the headphones that play the game are in call mode.
pub struct CallModeWatch(gst::DeviceMonitor);

impl CallModeWatch {
    pub fn start() -> Option<Self> {
        let monitor = gst::DeviceMonitor::new();
        let _ = monitor.add_filter(Some("Audio/Sink"), None);
        // Nobody reads its messages.
        monitor.bus().set_flushing(true);
        monitor.start().ok()?;
        Some(Self(monitor))
    }

    pub fn is_on(&self) -> bool {
        let devices = self.0.devices();
        devices
            .iter()
            .filter_map(|device| device.properties())
            .any(|properties| is_call_output(&properties))
    }
}

impl Drop for CallModeWatch {
    fn drop(&mut self) {
        self.0.stop();
    }
}

fn is_call_output(properties: &gst::StructureRef) -> bool {
    properties.get::<bool>("is-default") == Ok(true)
        && properties
            .get::<String>("api.bluez5.profile")
            .is_ok_and(|profile| profile.starts_with("headset"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn tone(frequency: f32, size: f32) -> Vec<f32> {
        (0..RATE)
            .flat_map(|index| {
                let phase = 2.0 * PI * frequency * index as f32 / RATE as f32;
                [size * phase.sin(); 2]
            })
            .collect()
    }

    fn improve(mut sound: Vec<f32>) -> Vec<f32> {
        Enhancer::new(RATE).run(true, 2, &mut sound, |sample| sample, |sound| sound);
        sound
    }

    /// Of the second half, once everything has settled.
    fn loudness_db(sound: &[f32]) -> f32 {
        let end = &sound[sound.len() / 2..];
        let power = end.iter().map(|sample| sample * sample).sum::<f32>() / end.len() as f32;
        10.0 * power.log10()
    }

    fn gain_db(frequency: f32, size: f32) -> f32 {
        let sound = tone(frequency, size);
        let before = loudness_db(&sound);
        loudness_db(&improve(sound)) - before
    }

    #[test]
    fn quiet_sounds_rise_more_than_loud_ones() {
        let (quiet, normal, loud) = (
            gain_db(1000.0, 0.01),
            gain_db(1000.0, 0.1),
            gain_db(1000.0, 0.9),
        );
        assert!((11.0..14.0).contains(&quiet), "{quiet}");
        assert!((6.0..12.0).contains(&normal), "{normal}");
        assert!((-1.5..1.5).contains(&loud), "{loud}");
    }

    #[test]
    fn voices_and_highs_stand_out_over_the_rumble() {
        let middle = gain_db(1000.0, 0.005);
        assert!(gain_db(3000.0, 0.005) > middle + 2.0);
        assert!(gain_db(7000.0, 0.005) > middle + 4.0);
        assert!(gain_db(40.0, 0.005) < middle - 8.0);
    }

    #[test]
    fn the_loudest_sound_never_clips() {
        for frequency in [60.0, 440.0, 3000.0, 7000.0] {
            let sound = improve(tone(frequency, 1.0));
            assert!(sound.iter().all(|sample| sample.abs() <= 1.0));
        }
    }

    #[test]
    fn it_fades_in_and_out_without_clicks() {
        let mut enhancer = Enhancer::new(RATE);
        let original = tone(1000.0, 0.02);
        let mut sound = original.clone();
        let (first, second) = sound.split_at_mut(RATE as usize);
        enhancer.run(true, 2, first, |sample| sample, |sound| sound);
        enhancer.run(false, 2, second, |sample| sample, |sound| sound);
        assert!(enhancer.is_idle(false));
        let steps = sound.iter().step_by(2).zip(sound.iter().skip(2).step_by(2));
        // The steepest a tone of this size, raised as much as possible, can be.
        assert!(steps.fold(0f32, |max, (a, b)| max.max((a - b).abs())) < 0.013);
        assert_eq!(sound[0], original[0]);
        assert_eq!(sound.last(), original.last());
    }

    #[test]
    fn only_headphones_in_call_mode_need_help() {
        gst::init().unwrap();
        let output = |default: bool, profile: Option<&str>| {
            let mut properties = gst::Structure::new_empty("p");
            properties.set("is-default", default);
            if let Some(profile) = profile {
                properties.set("api.bluez5.profile", profile);
            }
            is_call_output(&properties)
        };
        assert!(output(true, Some("headset-head-unit")));
        assert!(output(true, Some("headset-head-unit-cvsd")));
        assert!(!output(true, Some("a2dp-sink")));
        assert!(!output(false, Some("headset-head-unit")));
        assert!(!output(true, None));
    }
}
