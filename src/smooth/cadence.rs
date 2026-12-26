//! Tells which pictures are missing. The stream runs at 60 pictures per
//! second whatever the game does: one at 30 sends each picture twice, and one
//! that wanders between 30 and 60 repeats only some of them.

use std::collections::VecDeque;
use std::time::Duration;

use super::gpu::Change;

/// Time between two pictures of the stream, and between turns of the screen.
pub const TURN: Duration = Duration::from_micros(16_667);
/// Beyond this, there is room for a picture between two of the game.
const HOLE: Duration = Duration::from_millis(25);
/// Longer pauses are menus and loading screens, which say nothing.
const PAUSE: Duration = Duration::from_millis(120);
/// About half a second at 30 pictures per second.
const WINDOW: usize = 14;
/// Holes in the window that make it worth starting: under some 48 per second.
const ENOUGH: usize = 4;
/// Pictures missing in a row that take one more turn of delay to fill, how many
/// of those holes justify it and for how long they are remembered.
const REMEMBERED: Duration = Duration::from_secs(10);
const DEEP_ENOUGH: usize = 4;
/// Starting and stopping can be felt, so it takes this long with hardly any
/// hole to take the game as one at 60.
const CALM: Duration = Duration::from_secs(6);
const HARDLY_ANY: usize = 6;
/// So much changes that it may be another scene. Turning the camera fast does
/// the same, but then almost everything fits once its movement is followed.
const UPHEAVAL: f32 = 12.0;
const UNLIKE: f32 = 7.5;

/// Whether it is the same picture as before.
pub fn is_repeated(change: Change) -> bool {
    change.area <= 0.004 && change.average <= 0.4
}

/// Whether it can be another scene, which takes a closer look.
pub fn is_upheaval(change: Change) -> bool {
    change.average > UPHEAVAL
}

/// Whether nothing is in common, by what is left after following it all.
pub fn is_another_scene(leftover: f32) -> bool {
    leftover > UNLIKE
}

#[derive(Default)]
pub struct Cadence {
    gaps: VecDeque<Duration>,
    last_new: Option<Duration>,
    /// When each of the last holes came.
    holes: VecDeque<Duration>,
    /// Those where two pictures or more were missing.
    deep: VecDeque<Duration>,
    /// Whether there is time to fill two in a row.
    patient: bool,
    /// Since when it has been helping without a pause.
    since: Option<Duration>,
}

impl Cadence {
    /// Notes a new picture made at `now`, measured from any fixed moment, and
    /// tells how many are missing before it.
    pub fn new_picture(&mut self, now: Duration) -> u32 {
        let Some(last) = self.last_new.replace(now) else {
            return 0;
        };
        let Some(gap) = now.checked_sub(last).filter(|gap| !gap.is_zero()) else {
            // The clock of the stream started again.
            self.holes.clear();
            self.deep.clear();
            self.since = self.since.map(|_| now);
            return 0;
        };
        let missing = (gap.as_secs_f64() / TURN.as_secs_f64()).round() as u32;
        let missing = missing.saturating_sub(1);
        let hole = missing > 0;
        if gap <= PAUSE {
            self.gaps.push_back(gap);
            if self.gaps.len() > WINDOW {
                self.gaps.pop_front();
            }
            if missing > 1 {
                self.deep.push_back(now);
            }
        } else {
            self.since = self.since.map(|_| now);
        }
        if hole {
            self.holes.push_back(now);
        }
        self.holes.retain(|at| now.saturating_sub(*at) < CALM);
        self.deep.retain(|at| now.saturating_sub(*at) < REMEMBERED);
        self.patient = match self.deep.len() {
            0 | 1 => false,
            deep => self.patient || deep >= DEEP_ENOUGH,
        };
        match self.since {
            Some(since) => {
                let calm = now.saturating_sub(since) >= CALM && self.holes.len() < HARDLY_ANY;
                if calm {
                    self.since = None;
                }
            }
            None => {
                let holes = self.gaps.iter().filter(|gap| **gap > HOLE).count();
                if hole && self.gaps.len() == WINDOW && holes >= ENOUGH {
                    self.since = Some(now);
                }
            }
        }
        missing
    }

    /// How many missing pictures in a row there is time to draw.
    pub fn reach(&self) -> u32 {
        1 + u32::from(self.patient)
    }

    /// Whether the game needs help to reach 60.
    pub fn needs_help(&self) -> bool {
        self.since.is_some()
    }

    /// Pictures per second the game draws, once known.
    pub fn rate(&self) -> Option<f64> {
        let total: Duration = self.gaps.iter().sum();
        (self.gaps.len() == WINDOW).then_some(WINDOW as f64 / total.as_secs_f64())
    }
}

/// Gives each picture its moment on the screen, evenly spaced even when the
/// network brings them in fits and starts.
#[derive(Default)]
pub struct Schedule {
    /// How long after being made the last pictures arrived.
    trips: VecDeque<Duration>,
}

impl Schedule {
    /// Pictures remembered: half a second.
    const MEMORY: usize = 30;

    /// How long to wait, from its arrival, before showing a picture that was
    /// `made` and `arrived` then, if one without trouble has to wait `delay`.
    pub fn wait(&mut self, made: Duration, arrived: Duration, delay: Duration) -> Duration {
        // Both clocks start anywhere, so an hour keeps the result positive.
        let trip = (arrived + Duration::from_secs(3600)).saturating_sub(made);
        if self
            .trips
            .back()
            .is_some_and(|last| last.abs_diff(trip) > Duration::from_secs(1))
        {
            self.trips.clear();
        }
        self.trips.push_back(trip);
        if self.trips.len() > Self::MEMORY {
            self.trips.pop_front();
        }
        let best = self.trips.iter().min().copied().unwrap_or(trip);
        delay.saturating_sub(trip - best)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `turns` of the stream between each two new pictures.
    fn run(cadence: &mut Cadence, from: u32, turns: impl IntoIterator<Item = u32>) -> u32 {
        turns.into_iter().fold(from, |at, turns| {
            let missing = cadence.new_picture(TURN * (at + turns));
            assert_eq!(missing, if at > 0 { turns - 1 } else { 0 });
            at + turns
        })
    }

    #[test]
    fn games_at_60_are_left_alone() {
        let mut cadence = Cadence::default();
        let at = run(&mut cadence, 0, [1; 200]);
        assert!(!cadence.needs_help());
        // A picture lost now and then is no reason to add delay.
        run(&mut cadence, at, [1, 1, 1, 1, 1, 1, 1, 1, 1, 2].repeat(20));
        assert!(!cadence.needs_help());
    }

    #[test]
    fn a_game_that_wanders_is_helped_all_along() {
        let mut cadence = Cadence::default();
        let mut at = run(&mut cadence, 0, [2; 10]);
        assert!(!cadence.needs_help(), "too soon to tell");
        at = run(&mut cadence, at, [2; 5]);
        assert!(cadence.needs_help());
        assert!((cadence.rate().unwrap() - 30.0).abs() < 0.5);
        // Up to 40, a stumble at 15, two seconds at 60 and back to 50.
        for turns in [
            [1, 2].repeat(40),
            vec![4; 12],
            vec![1; 120],
            [1, 1, 1, 1, 2].repeat(30),
        ] {
            for turns in turns {
                at = run(&mut cadence, at, [turns]);
                assert!(cadence.needs_help());
            }
        }
        // It settles at 60: the delay is no longer worth it.
        run(&mut cadence, at, [1; 380]);
        assert!(!cadence.needs_help());
    }

    #[test]
    fn a_game_at_40_starts_being_helped() {
        let mut cadence = Cadence::default();
        run(&mut cadence, 0, [1, 2].repeat(12));
        assert!(cadence.needs_help());
    }

    #[test]
    fn a_pause_or_a_new_clock_does_not_change_what_is_known() {
        let mut cadence = Cadence::default();
        let at = run(&mut cadence, 0, [2; 20]);
        run(&mut cadence, at, [240, 2]);
        assert!(cadence.needs_help());
        assert_eq!(cadence.new_picture(TURN), 0);
        assert_eq!(cadence.new_picture(TURN * 3), 1);
        assert!(cadence.needs_help());
    }

    #[test]
    fn deep_holes_take_more_time() {
        let mut cadence = Cadence::default();
        let at = run(&mut cadence, 0, [2; 40]);
        assert_eq!(cadence.reach(), 1);
        let at = run(&mut cadence, at, [2, 2, 2, 3].repeat(5));
        assert_eq!(cadence.reach(), 2);
        let at = run(&mut cadence, at, [2; 60]);
        assert_eq!(cadence.reach(), 2, "it does not come and go");
        run(&mut cadence, at, [2; 260]);
        assert_eq!(cadence.reach(), 1);
    }

    #[test]
    fn late_pictures_wait_less() {
        let ms = Duration::from_millis;
        let mut schedule = Schedule::default();
        assert_eq!(schedule.wait(ms(5000), ms(100), ms(22)), ms(22));
        assert_eq!(schedule.wait(ms(5033), ms(141), ms(22)), ms(14));
        assert_eq!(schedule.wait(ms(5066), ms(266), ms(22)), ms(0));
        assert_eq!(schedule.wait(ms(5100), ms(200), ms(22)), ms(22));
        // The stream starts again: nothing before it counts.
        assert_eq!(schedule.wait(ms(0), ms(233), ms(22)), ms(22));
    }

    #[test]
    fn repeated_pictures_and_new_scenes_are_told_apart() {
        let change = |average, area| Change { average, area };
        assert!(is_repeated(change(0.1, 0.0)));
        assert!(!is_repeated(change(0.1, 0.02)));
        assert!(!is_upheaval(change(6.0, 0.9)));
        // Measured turning the camera very fast, and in real cuts.
        assert!(is_upheaval(change(23.6, 1.0)) && !is_another_scene(3.8));
        assert!(is_upheaval(change(26.7, 1.0)) && is_another_scene(10.9));
    }
}
