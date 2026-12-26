//! The pictures on their way to the screen, each one with its moment.
//!
//! Real pictures enter as soon as they arrive and never wait for the graphics
//! card. The ones it draws only take the place of a repeated one, if they are
//! ready before its moment comes.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::cadence::{Schedule, TURN};
use crate::types::VideoFrame;

/// Pictures that may wait at once. They belong to the decoder, which has a
/// limited number of them.
const HELD: usize = 5;

#[derive(Default)]
struct Waiting {
    slots: VecDeque<(Instant, VideoFrame)>,
    schedule: Schedule,
    /// How long each picture waits, or nothing while no help is needed.
    delay: Option<Duration>,
    /// The moment of the last one shown.
    shown: Option<Instant>,
    closed: bool,
}

#[derive(Default)]
pub struct Timeline {
    waiting: Mutex<Waiting>,
    changed: Condvar,
}

impl Timeline {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets how long the pictures wait from now on.
    pub fn set_delay(&self, delay: Option<Duration>) {
        self.lock().delay = delay;
    }

    /// Gives a real picture its moment. It comes back when it has to be shown
    /// at once.
    pub fn enter(
        &self,
        frame: VideoFrame,
        now: Instant,
        started: Instant,
    ) -> (Instant, Option<VideoFrame>) {
        let mut waiting = self.lock();
        let arrived = now.saturating_duration_since(started);
        let made = frame.made.unwrap_or(arrived);
        // Followed all the time, to know the network when help is needed.
        let delay = waiting.delay;
        let wait = waiting
            .schedule
            .wait(made, arrived, delay.unwrap_or_default());
        if delay.is_none() {
            // This one is newer than any of them.
            waiting.slots.clear();
            waiting.shown = Some(now);
            return (now, Some(frame));
        }
        let mut due = now + wait;
        if let Some((last, _)) = waiting.slots.back() {
            due = due.max(*last + Duration::from_millis(1));
        }
        waiting.slots.push_back((due, frame));
        if waiting.slots.len() > HELD {
            waiting.slots.pop_front();
            super::note_dropped();
        }
        drop(waiting);
        self.changed.notify_one();
        (due, None)
    }

    /// Whether a picture for that moment would still be in time.
    pub fn is_open(&self, due: Instant) -> bool {
        let waiting = self.lock();
        waiting.delay.is_some()
            && waiting
                .shown
                .is_none_or(|shown| due > shown + TURN.mul_f32(0.5))
    }

    /// Puts a drawn picture in its moment, before the real one of `next`, over
    /// the repeated one that was there. Tells whether it was in time.
    pub fn fill(&self, frame: VideoFrame, due: Instant, next: Instant) -> bool {
        if !self.is_open(due) {
            return false;
        }
        let mut waiting = self.lock();
        let same = waiting.slots.iter().position(|(at, _)| {
            *at < next && at.max(&due).duration_since(*at.min(&due)) < TURN / 2
        });
        if let Some(index) = same {
            waiting.slots[index].1 = frame;
        } else {
            let index = waiting.slots.partition_point(|(at, _)| *at < due);
            waiting.slots.insert(index, (due, frame));
        }
        drop(waiting);
        self.changed.notify_one();
        true
    }

    /// Waits for the moment of the next picture. Nothing once closed.
    pub fn next(&self) -> Option<VideoFrame> {
        let mut waiting = self.lock();
        loop {
            if waiting.closed {
                return None;
            }
            let now = Instant::now();
            waiting = match waiting.slots.front() {
                None => self
                    .changed
                    .wait(waiting)
                    .unwrap_or_else(PoisonError::into_inner),
                Some((due, _)) if *due > now => {
                    let left = *due - now;
                    self.changed
                        .wait_timeout(waiting, left)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                Some(_) => {
                    let (due, frame) = waiting.slots.pop_front()?;
                    waiting.shown = Some(due);
                    return Some(frame);
                }
            };
        }
    }

    pub fn close(&self) {
        self.lock().closed = true;
        self.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::FramePixels;
    use gtk4::glib;

    fn picture(number: u64) -> VideoFrame {
        VideoFrame {
            width: 1,
            height: 1,
            pixels: FramePixels::Bgrx {
                stride: 4,
                bytes: glib::Bytes::from_static(&[0; 4]),
            },
            arrived: None,
            made: Some(TURN * number as u32),
            number,
            in_turn: false,
        }
    }

    fn order(line: &Timeline) -> Vec<u64> {
        let waiting = line.lock();
        waiting
            .slots
            .iter()
            .map(|(_, frame)| frame.number)
            .collect()
    }

    #[test]
    fn drawn_pictures_take_the_place_of_repeated_ones() {
        let line = Timeline::default();
        let started = Instant::now();
        line.set_delay(Some(TURN * 60));
        let dues: Vec<Instant> = (0..4)
            .map(|number| {
                line.enter(picture(number), started + TURN * number as u32, started)
                    .0
            })
            .collect();
        // 1 and 2 were copies of 0, and 3 is new.
        assert!(line.fill(picture(101), dues[3] - TURN * 2, dues[3]));
        assert!(line.fill(picture(102), dues[3] - TURN, dues[3]));
        assert_eq!(order(&line), [0, 101, 102, 3]);
    }

    #[test]
    fn a_stream_without_copies_gets_them_in_between() {
        let line = Timeline::default();
        let started = Instant::now();
        line.set_delay(Some(TURN * 60));
        line.enter(picture(0), started, started);
        let (due, shown) = line.enter(picture(2), started + TURN * 2, started);
        assert!(shown.is_none());
        assert!(line.fill(picture(101), due - TURN, due));
        assert_eq!(order(&line), [0, 101, 2]);
    }

    #[test]
    fn a_late_drawing_never_goes_back_in_time() {
        let line = Timeline::default();
        let started = Instant::now();
        line.set_delay(Some(Duration::ZERO));
        line.enter(picture(0), started, started);
        assert_eq!(line.next().map(|frame| frame.number), Some(0));
        assert!(!line.fill(picture(101), started, started + TURN));
        assert!(order(&line).is_empty());
    }

    #[test]
    fn without_help_pictures_go_straight() {
        let line = Timeline::default();
        let started = Instant::now();
        line.set_delay(Some(TURN * 60));
        line.enter(picture(0), started, started);
        line.set_delay(None);
        assert!(line.enter(picture(1), started + TURN, started).1.is_some());
        assert!(order(&line).is_empty(), "the old one must not come after");
        line.close();
        assert!(line.next().is_none());
    }
}
