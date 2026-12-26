//! Measures the connection and the picture from what passes through the stream.
//!
//! Xbox reports no round trip while the microphone is closed, so it is timed
//! here: every controller message travels in a numbered packet that the other
//! end confirms, and nothing extra has to be sent.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use gstreamer as gst;
use gstreamer::prelude::*;
use gtk4::glib;

const RTT_WINDOW_US: i64 = 5_000_000;
/// How long a round trip stays valid once the controller goes quiet.
const RTT_MEMORY_US: i64 = 60_000_000;
const MAX_TRACKED: usize = 512;

const SCTP_HEADER: usize = 12;
const CHUNK_DATA: u8 = 0;
const CHUNK_SACK: u8 = 3;
const CHUNK_I_DATA: u8 = 64;

#[derive(Default)]
pub struct StreamMetrics {
    downloaded: AtomicU64,
    uploaded: AtomicU64,
    round_trip: Mutex<RoundTrip>,
    frames: Mutex<FrameTimes>,
}

/// What happened to the picture since the previous reading.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameReading {
    pub decode_ms: Option<f64>,
    pub decoded: u64,
    pub skipped: u64,
}

impl StreamMetrics {
    pub fn reset(&self) {
        self.downloaded.store(0, Ordering::Relaxed);
        self.uploaded.store(0, Ordering::Relaxed);
        *lock(&self.round_trip) = RoundTrip::default();
        *lock(&self.frames) = FrameTimes::default();
    }

    pub fn downloaded(&self) -> u64 {
        self.downloaded.load(Ordering::Relaxed)
    }

    pub fn uploaded(&self) -> u64 {
        self.uploaded.load(Ordering::Relaxed)
    }

    pub fn round_trip_ms(&self) -> Option<f64> {
        lock(&self.round_trip).read(glib::monotonic_time())
    }

    pub fn take_frames(&self) -> FrameReading {
        lock(&self.frames).take()
    }

    /// Matches a decoded picture with the arrival of its last packet, in
    /// [`glib::monotonic_time`] units.
    pub fn frame_decoded(&self, pts: Option<gst::ClockTime>) -> Option<i64> {
        lock(&self.frames).decoded(pts?.nseconds(), glib::monotonic_time())
    }

    /// Follows the network ends of `webrtc`, which appear while connecting.
    pub fn watch_connection(self: &Arc<Self>, webrtc: &gst::Element) {
        let Some(bin) = webrtc.downcast_ref::<gst::Bin>() else {
            return;
        };
        let metrics = Arc::clone(self);
        bin.connect_deep_element_added(move |_, _, element| {
            let Some(factory) = element.factory() else {
                return;
            };
            let metrics = Arc::clone(&metrics);
            match factory.name().as_str() {
                "nicesrc" => on_buffers(element, "src", move |buffer| {
                    let size = buffer.size() as u64;
                    metrics.downloaded.fetch_add(size, Ordering::Relaxed);
                }),
                "nicesink" => on_buffers(element, "sink", move |buffer| {
                    let size = buffer.size() as u64;
                    metrics.uploaded.fetch_add(size, Ordering::Relaxed);
                }),
                "sctpenc" => on_buffers(element, "src", move |buffer| {
                    if let Ok(packet) = buffer.map_readable() {
                        lock(&metrics.round_trip).sent(&packet, glib::monotonic_time());
                    }
                }),
                "sctpdec" => on_buffers(element, "sink", move |buffer| {
                    if let Ok(packet) = buffer.map_readable() {
                        lock(&metrics.round_trip).received(&packet, glib::monotonic_time());
                    }
                }),
                _ => {}
            }
        });
    }

    /// Follows the video packets that reach `depay`.
    pub fn watch_video(self: &Arc<Self>, depay: &gst::Element) {
        let metrics = Arc::clone(self);
        on_buffers(depay, "sink", move |buffer| {
            let mut header = [0u8; 2];
            // The marker bit is only set on the last packet of a picture.
            if buffer.copy_to_slice(0, &mut header).is_ok() && header[1] & 0x80 != 0 {
                if let Some(pts) = buffer.pts() {
                    lock(&metrics.frames).arrived(pts.nseconds(), glib::monotonic_time());
                }
            }
        });
    }
}

fn lock<T>(slot: &Mutex<T>) -> MutexGuard<'_, T> {
    slot.lock().unwrap_or_else(PoisonError::into_inner)
}

fn on_buffers(
    element: &gst::Element,
    pad: &str,
    seen: impl Fn(&gst::BufferRef) + Send + Sync + 'static,
) {
    let Some(pad) = element.static_pad(pad) else {
        return;
    };
    let kinds = gst::PadProbeType::BUFFER | gst::PadProbeType::BUFFER_LIST;
    pad.add_probe(kinds, move |_, info| {
        match &info.data {
            Some(gst::PadProbeData::Buffer(buffer)) => seen(buffer),
            Some(gst::PadProbeData::BufferList(list)) => list.iter().for_each(&seen),
            _ => {}
        }
        gst::PadProbeReturn::Ok
    });
}

/// `(type, body)` of every chunk in an SCTP packet.
fn chunks(packet: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut rest = packet.get(SCTP_HEADER..).unwrap_or(&[]);
    std::iter::from_fn(move || {
        let head = rest.get(..4)?;
        let length = usize::from(u16::from_be_bytes([head[2], head[3]]));
        let body = rest.get(4..length)?;
        let kind = head[0];
        rest = rest.get(length.next_multiple_of(4)..).unwrap_or_default();
        Some((kind, body))
    })
}

fn sequence(body: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(body.get(..4)?.try_into().ok()?))
}

/// Whether `sequence` is at or before `limit`, as these numbers wrap around.
fn reached(sequence: u32, limit: u32) -> bool {
    limit.wrapping_sub(sequence) < 1 << 31
}

struct SentPacket {
    last: u32,
    at: i64,
    repeated: bool,
}

#[derive(Default)]
struct RoundTrip {
    waiting: VecDeque<SentPacket>,
    highest: Option<u32>,
    /// `(when, milliseconds)`, oldest first.
    samples: VecDeque<(i64, f64)>,
    last: Option<(i64, f64)>,
}

impl RoundTrip {
    fn sent(&mut self, packet: &[u8], now: i64) {
        let last = chunks(packet)
            .filter(|(kind, _)| matches!(*kind, CHUNK_DATA | CHUNK_I_DATA))
            .filter_map(|(_, body)| sequence(body))
            .last();
        let Some(last) = last else {
            return;
        };
        if self.highest.is_some_and(|highest| reached(last, highest)) {
            // Sent again: its confirmation could belong to either copy.
            for packet in &mut self.waiting {
                packet.repeated |= reached(last, packet.last);
            }
            return;
        }
        self.highest = Some(last);
        if self.waiting.len() >= MAX_TRACKED {
            self.waiting.pop_front();
        }
        self.waiting.push_back(SentPacket {
            last,
            at: now,
            repeated: false,
        });
    }

    fn received(&mut self, packet: &[u8], now: i64) {
        for (kind, body) in chunks(packet) {
            if kind == CHUNK_SACK {
                if let Some(limit) = sequence(body) {
                    self.confirmed(limit, now);
                }
            }
        }
    }

    fn confirmed(&mut self, limit: u32, now: i64) {
        let mut count = 0;
        let mut newest = None;
        while self
            .waiting
            .front()
            .is_some_and(|packet| reached(packet.last, limit))
        {
            newest = self.waiting.pop_front();
            count += 1;
        }
        // The other end may sit on the confirmation of a lone packet, waiting
        // for a second one, and that wait is not part of the trip.
        if let Some(packet) = newest.filter(|packet| count > 1 && !packet.repeated) {
            let sample = (now, (now - packet.at) as f64 / 1000.0);
            self.samples.push_back(sample);
            if self.samples.len() > MAX_TRACKED {
                self.samples.pop_front();
            }
        }
    }

    /// The middle value of the last few seconds.
    fn read(&mut self, now: i64) -> Option<f64> {
        while self
            .samples
            .front()
            .is_some_and(|(at, _)| now - at > RTT_WINDOW_US)
        {
            self.last = self.samples.pop_front();
        }
        if !self.samples.is_empty() {
            let values = self.samples.iter().map(|(_, ms)| *ms).collect();
            self.last = Some((now, middle(values)?));
        }
        self.last
            .filter(|(at, _)| now - at <= RTT_MEMORY_US)
            .map(|(_, ms)| ms)
    }
}

fn middle(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied()
}

#[derive(Default)]
struct FrameTimes {
    waiting: VecDeque<(u64, i64)>,
    decode_ms: Vec<f64>,
    decoded: u64,
    skipped: u64,
}

impl FrameTimes {
    fn arrived(&mut self, pts: u64, now: i64) {
        if self.waiting.len() >= MAX_TRACKED {
            self.waiting.pop_front();
        }
        self.waiting.push_back((pts, now));
    }

    fn decoded(&mut self, pts: u64, now: i64) -> Option<i64> {
        self.decoded += 1;
        let position = self.waiting.iter().position(|(seen, _)| *seen == pts)?;
        self.skipped += position as u64;
        let (_, arrived) = self.waiting.drain(..=position).next_back()?;
        // Nobody may be reading while the statistics are hidden.
        if self.decode_ms.len() < MAX_TRACKED {
            self.decode_ms.push((now - arrived) as f64 / 1000.0);
        }
        Some(arrived)
    }

    fn take(&mut self) -> FrameReading {
        let times = std::mem::take(&mut self.decode_ms);
        FrameReading {
            decode_ms: middle(times),
            decoded: std::mem::take(&mut self.decoded),
            skipped: std::mem::take(&mut self.skipped),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(kind: u8, numbers: &[u32]) -> Vec<u8> {
        let mut packet = vec![0; SCTP_HEADER];
        for number in numbers {
            // Seventeen bytes, so the next chunk only fits after the padding.
            packet.extend([kind, 0, 0, 17]);
            packet.extend(number.to_be_bytes());
            packet.extend([0; 12]);
        }
        packet
    }

    #[test]
    fn round_trip_comes_from_confirmed_messages() {
        let mut trip = RoundTrip::default();
        trip.sent(&packet(CHUNK_DATA, &[7, 8]), 1_000);
        trip.sent(&packet(CHUNK_DATA, &[9]), 9_000);
        trip.received(&packet(CHUNK_SACK, &[9]), 99_000);
        assert_eq!(trip.read(100_000), Some(90.0));
        // It survives a pause, but not forever.
        assert_eq!(trip.read(30_000_000), Some(90.0));
        assert_eq!(trip.read(90_000_000), None);
    }

    #[test]
    fn delayed_and_repeated_confirmations_are_not_timed() {
        let mut trip = RoundTrip::default();
        trip.sent(&packet(CHUNK_DATA, &[1]), 0);
        trip.received(&packet(CHUNK_SACK, &[1]), 300_000);
        assert_eq!(trip.read(300_000), None);

        trip.sent(&packet(CHUNK_DATA, &[2]), 400_000);
        trip.sent(&packet(CHUNK_DATA, &[3]), 401_000);
        trip.sent(&packet(CHUNK_DATA, &[2]), 900_000);
        trip.received(&packet(CHUNK_SACK, &[3]), 990_000);
        assert_eq!(trip.read(990_000), None);
    }

    #[test]
    fn numbers_wrap_around_and_garbage_is_ignored() {
        let mut trip = RoundTrip::default();
        trip.sent(&packet(CHUNK_I_DATA, &[u32::MAX]), 0);
        trip.sent(&packet(CHUNK_I_DATA, &[0]), 1_000);
        trip.received(&packet(CHUNK_SACK, &[0]), 21_000);
        assert_eq!(trip.read(21_000), Some(20.0));

        for junk in [&[][..], &[0; 13], &[0; 40], &[0xff; 64]] {
            trip.sent(junk, 0);
            trip.received(junk, 0);
        }
    }

    #[test]
    fn frames_are_timed_and_missing_ones_counted() {
        let mut frames = FrameTimes::default();
        for (pts, at) in [(10, 0), (20, 16_000), (30, 32_000)] {
            frames.arrived(pts, at);
        }
        assert_eq!(frames.decoded(10, 3_000), Some(0));
        assert_eq!(frames.decoded(30, 37_000), Some(32_000));
        assert_eq!(frames.decoded(99, 40_000), None);
        assert_eq!(
            frames.take(),
            FrameReading {
                decode_ms: Some(5.0),
                decoded: 3,
                skipped: 1,
            }
        );
        assert_eq!(frames.take(), FrameReading::default());
    }
}
