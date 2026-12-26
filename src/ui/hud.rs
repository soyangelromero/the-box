//! Live statistics over the game.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{gdk, glib, Align, Box as GtkBox, Grid, Label, Orientation};

use crate::i18n::tr;
use crate::types::StreamStats;

const COLUMNS: usize = 4;
const CELLS: usize = 12;
/// Seconds that the share of lost pictures looks back.
const LOSS_WINDOW: usize = 10;
/// Pictures replaced in a row before it means that nothing is being drawn,
/// because the game is out of sight, instead of pictures being late.
const HIDDEN_RUN: u64 = 10;

/// `(name, value, grade)`, where the grade is a style class or nothing.
type Cell3 = (&'static str, String, &'static str);

pub struct Hud {
    root: GtkBox,
    cells: Vec<(Label, Label)>,
    footer: Label,
    screen: RefCell<ScreenTimes>,
    losses: RefCell<VecDeque<(u64, u64)>>,
    lost_pct: Cell<Option<f64>>,
    delay_ms: Cell<Option<f64>>,
    last: RefCell<Option<(StreamStats, f64)>>,
    server: RefCell<String>,
    battery: Option<PathBuf>,
}

impl Hud {
    pub fn new() -> Self {
        let root = GtkBox::new(Orientation::Vertical, 8);
        root.add_css_class("hud");
        root.set_halign(Align::Start);
        root.set_valign(Align::Start);
        root.set_can_target(false);
        root.set_visible(false);

        let grid = Grid::new();
        grid.set_column_spacing(18);
        grid.set_row_spacing(7);
        let cells = (0..CELLS)
            .map(|index| {
                let label = |class: &str| {
                    let label = Label::new(None);
                    label.add_css_class(class);
                    label.set_xalign(0.0);
                    label
                };
                let (name, value) = (label("hud-name"), label("hud-value"));
                let cell = GtkBox::new(Orientation::Vertical, 0);
                cell.append(&name);
                cell.append(&value);
                let (row, column) = (index / COLUMNS, index % COLUMNS);
                grid.attach(&cell, column as i32, row as i32, 1, 1);
                (name, value)
            })
            .collect();
        let footer = Label::new(None);
        footer.add_css_class("hud-name");
        footer.set_xalign(0.0);
        footer.set_wrap(true);
        // Wraps to the width of the figures instead of widening them.
        footer.set_max_width_chars(1);
        footer.set_hexpand(true);
        footer.set_halign(Align::Fill);
        root.append(&grid);
        root.append(&footer);

        let hud = Self {
            root,
            cells,
            footer,
            screen: RefCell::default(),
            losses: RefCell::default(),
            lost_pct: Cell::new(None),
            delay_ms: Cell::new(None),
            last: RefCell::default(),
            server: RefCell::default(),
            battery: find_battery(Path::new("/sys/class/power_supply")),
        };
        hud.render();
        hud
    }

    pub fn widget(&self) -> &GtkBox {
        &self.root
    }

    pub fn clear(&self) {
        *self.screen.borrow_mut() = ScreenTimes::default();
        self.losses.borrow_mut().clear();
        self.lost_pct.set(None);
        self.delay_ms.set(None);
        self.last.replace(None);
        self.server.borrow_mut().clear();
        self.render();
    }

    /// The region the game runs in; empty for the user's own console.
    pub fn set_server(&self, server: &str) {
        self.server.replace(server.trim().to_string());
        self.render();
    }

    /// Notes a picture about to be drawn by `clock` in one of its turns.
    pub fn picture_shown(
        &self,
        clock: &gdk::FrameClock,
        turn: i64,
        number: u64,
        arrived: Option<i64>,
    ) {
        let mut screen = self.screen.borrow_mut();
        screen.drawn(|counter| {
            let timings = clock.timings(counter)?;
            let at = timings.is_complete().then(|| timings.presentation_time());
            Some(at)
        });
        screen.shown(turn, number, arrived);
    }

    pub fn update(&self, stats: &StreamStats, app_rss_mb: f64) {
        let (delay, late) = self.screen.borrow_mut().take();
        self.delay_ms.set(delay);
        let (received, skipped) = stats.frames;
        {
            let mut losses = self.losses.borrow_mut();
            losses.push_back((received, skipped + late));
            if losses.len() > LOSS_WINDOW {
                losses.pop_front();
            }
            let total: u64 = losses.iter().map(|(all, _)| all).sum();
            let lost: u64 = losses.iter().map(|(_, lost)| lost).sum();
            self.lost_pct
                .set((total > 0).then(|| (lost as f64 / total as f64 * 100.0).min(100.0)));
        }
        self.last.replace(Some((stats.clone(), app_rss_mb)));
        self.render();
    }

    pub fn render(&self) {
        let last = self.last.borrow();
        let empty = StreamStats::default();
        let (stats, rss) = last.as_ref().map_or((&empty, 0.0), |(s, rss)| (s, *rss));
        let time = glib::DateTime::now_local()
            .and_then(|now| now.format("%H:%M"))
            .map(String::from)
            .unwrap_or_default();
        let cells = figures(stats, self.delay_ms.get(), self.lost_pct.get(), time);
        for ((name, value), (title, text, grade)) in self.cells.iter().zip(cells) {
            name.set_label(title);
            value.set_label(&text);
            for class in ["fair", "problem"] {
                if class == grade {
                    value.add_css_class(class);
                } else {
                    value.remove_css_class(class);
                }
            }
        }
        let battery = self.battery.as_deref().and_then(battery_percent);
        self.footer
            .set_label(&footer_text(stats, rss, &self.server.borrow(), battery));
    }
}

/// Follows each picture until the display confirms having drawn it.
#[derive(Default)]
struct ScreenTimes {
    /// `(frame of the display, arrival)`.
    waiting: VecDeque<(i64, Option<i64>)>,
    delays_ms: Vec<f64>,
    number: Option<u64>,
    replaced: u64,
    late: u64,
}

impl ScreenTimes {
    /// `moment` tells when a frame reached the screen: nothing if it was
    /// forgotten, and `Some(None)` if it is still on its way.
    fn drawn(&mut self, moment: impl Fn(i64) -> Option<Option<i64>>) {
        while let Some((counter, arrived)) = self.waiting.front().copied() {
            let newest = self.waiting.len() == 1;
            match moment(counter) {
                Some(None) => break,
                // The frame has not started yet, so it is not known.
                None if newest => break,
                None => {}
                Some(Some(at)) => {
                    if let Some(arrived) = arrived.filter(|arrived| at > *arrived) {
                        self.delays_ms.push((at - arrived) as f64 / 1000.0);
                    }
                }
            }
            self.waiting.pop_front();
        }
    }

    fn shown(&mut self, counter: i64, number: u64, arrived: Option<i64>) {
        if let Some(previous) = self.number.replace(number) {
            // Pictures that were replaced before getting here.
            self.replaced += number.saturating_sub(previous + 1);
        }
        match self.waiting.back_mut() {
            Some(last) if last.0 == counter => {
                *last = (counter, arrived);
                self.replaced += 1;
            }
            _ => {
                if self.replaced < HIDDEN_RUN {
                    self.late += self.replaced;
                }
                self.replaced = 0;
                self.waiting.push_back((counter, arrived));
            }
        }
        if self.waiting.len() > 32 {
            self.waiting.pop_front();
        }
    }

    fn take(&mut self) -> (Option<f64>, u64) {
        let mut delays = std::mem::take(&mut self.delays_ms);
        delays.sort_by(f64::total_cmp);
        let middle = delays.get(delays.len() / 2).copied();
        (middle, std::mem::take(&mut self.late))
    }
}

fn grade(value: Option<f64>, fair: f64, problem: f64) -> &'static str {
    match value {
        Some(value) if value > problem => "problem",
        Some(value) if value > fair => "fair",
        _ => "",
    }
}

/// `decimals` digits, with the separator of the language.
fn number(value: f64, decimals: usize) -> String {
    format!("{value:.decimals$}").replace('.', tr(",", ".", ","))
}

fn or_dash(value: Option<f64>, text: impl Fn(f64) -> String) -> String {
    value
        .filter(|value| value.is_finite())
        .map_or_else(|| "—".to_string(), text)
}

fn data_size(bytes: u64) -> String {
    let megabytes = bytes as f64 / 1_000_000.0;
    if megabytes >= 1_000.0 {
        format!("{} GB", number(megabytes / 1_000.0, 2))
    } else {
        format!("{} MB", number(megabytes, 1))
    }
}

fn play_time(playing: Duration) -> String {
    let secs = playing.as_secs();
    let (hours, minutes, secs) = (secs / 3600, secs / 60 % 60, secs % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

fn figures(
    stats: &StreamStats,
    delay_ms: Option<f64>,
    lost_pct: Option<f64>,
    time: String,
) -> [Cell3; CELLS] {
    let ms = |value: f64| format!("{value:.0} ms");
    let precise_ms = |value: f64| format!("{} ms", number(value, 1));
    let percent = |value: f64| format!("{} %", number(value, 1));
    [
        (
            "Ping",
            or_dash(stats.rtt_ms, ms),
            grade(stats.rtt_ms, 80.0, 160.0),
        ),
        (
            tr("Retraso del PC", "PC delay", "Atraso do PC"),
            or_dash(delay_ms, ms),
            grade(delay_ms, 45.0, 80.0),
        ),
        (
            tr("Decodificar", "Decoding", "Decodificar"),
            or_dash(stats.decode_ms, precise_ms),
            grade(stats.decode_ms, 9.0, 16.0),
        ),
        (
            tr("Variación", "Jitter", "Variação"),
            or_dash(stats.jitter_ms, precise_ms),
            grade(stats.jitter_ms, 15.0, 30.0),
        ),
        (
            "FPS",
            match crate::smooth::helped_rate() {
                Some(rate) => format!("{rate} → 60"),
                None => format!("{:.0}", stats.fps),
            },
            "",
        ),
        (
            "Bitrate",
            or_dash(stats.bitrate_kbps, |kbps| {
                format!("{} Mbps", number(kbps / 1000.0, 1))
            }),
            "",
        ),
        (
            tr("Paquetes perdidos", "Packets lost", "Pacotes perdidos"),
            or_dash(stats.packet_loss_pct, percent),
            grade(stats.packet_loss_pct, 0.5, 2.0),
        ),
        (
            tr("Imágenes perdidas", "Frames lost", "Quadros perdidos"),
            or_dash(lost_pct, percent),
            grade(lost_pct, 3.0, 10.0),
        ),
        (
            tr("Descarga", "Download", "Download"),
            data_size(stats.downloaded),
            "",
        ),
        (
            tr("Subida", "Upload", "Upload"),
            data_size(stats.uploaded),
            "",
        ),
        (
            tr("Jugando", "Playing", "Jogando"),
            play_time(stats.playing),
            "",
        ),
        (tr("Hora", "Time", "Hora"), time, ""),
    ]
}

fn footer_text(stats: &StreamStats, rss_mb: f64, server: &str, battery: Option<u8>) -> String {
    let resolution = match (stats.width, stats.height) {
        (0, _) | (_, 0) => String::new(),
        (width, height) if width * 9 == height * 16 => format!("{height}p"),
        (width, height) => format!("{width}x{height}"),
    };
    let network = match stats.transport_family.as_deref().map(str::trim) {
        Some(family) if family.starts_with("ipv4") => "IPv4".to_string(),
        Some(family) if family.starts_with("ipv6") => "IPv6".to_string(),
        Some(family) => family.to_string(),
        None => String::new(),
    };
    let memory = if rss_mb.is_finite() && rss_mb > 0.0 {
        format!("RAM {rss_mb:.0} MB")
    } else {
        String::new()
    };
    let battery = battery.map_or_else(String::new, |percent| {
        format!("{} {percent} %", tr("Batería", "Battery", "Bateria"))
    });
    [
        server.to_string(),
        resolution,
        stats.decoder.trim().to_string(),
        network,
        memory,
        battery,
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(" · ")
}

/// The battery of the computer, not that of a mouse or a controller.
fn find_battery(supplies: &Path) -> Option<PathBuf> {
    let read = |path: PathBuf| std::fs::read_to_string(path).unwrap_or_default();
    std::fs::read_dir(supplies)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            read(path.join("type")).trim() == "Battery"
                && read(path.join("scope")).trim() != "Device"
        })
}

fn battery_percent(battery: &Path) -> Option<u8> {
    let text = std::fs::read_to_string(battery.join("capacity")).ok()?;
    text.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(stats: &StreamStats) -> Vec<String> {
        figures(stats, Some(21.4), Some(0.25), "18:00".into())
            .into_iter()
            .map(|(_, value, _)| value.replace(',', "."))
            .collect()
    }

    #[test]
    fn known_figures_are_shown() {
        let stats = StreamStats {
            fps: 59.6,
            width: 1920,
            height: 1080,
            decoder: "vah264dec (VA-API)".to_string(),
            bitrate_kbps: Some(15_000.0),
            rtt_ms: Some(118.2),
            jitter_ms: Some(3.04),
            packet_loss_pct: Some(0.5),
            transport_family: Some("ipv4/udp".to_string()),
            decode_ms: Some(2.41),
            frames: (60, 0),
            downloaded: 1_234_000_000,
            uploaded: 5_600_000,
            playing: Duration::from_secs(3_725),
        };
        assert_eq!(
            values(&stats),
            [
                "118 ms",
                "21 ms",
                "2.4 ms",
                "3.0 ms",
                "60",
                "15.0 Mbps",
                "0.5 %",
                "0.2 %",
                "1.23 GB",
                "5.6 MB",
                "1:02:05",
                "18:00"
            ]
        );
        assert_eq!(
            footer_text(&stats, 165.2, "WestUS", None),
            "WestUS · 1080p · vah264dec (VA-API) · IPv4 · RAM 165 MB"
        );
    }

    #[test]
    fn missing_figures_are_not_shown_as_zero() {
        let figures = figures(&StreamStats::default(), None, None, String::new());
        for index in [0, 1, 2, 3, 5, 6, 7] {
            assert_eq!(figures[index].1, "—");
            assert_eq!(figures[index].2, "");
        }
        assert_eq!(footer_text(&StreamStats::default(), 0.0, "", None), "");
    }

    #[test]
    fn slow_figures_stand_out() {
        assert_eq!(grade(Some(60.0), 80.0, 160.0), "");
        assert_eq!(grade(Some(118.0), 80.0, 160.0), "fair");
        assert_eq!(grade(Some(200.0), 80.0, 160.0), "problem");
        assert_eq!(grade(None, 80.0, 160.0), "");
    }

    #[test]
    fn pictures_are_timed_until_the_screen() {
        let mut screen = ScreenTimes::default();
        screen.shown(1, 0, Some(1_000));
        screen.shown(2, 1, Some(17_000));
        // The first one was drawn; the second is on its way.
        screen.drawn(|counter| Some((counter == 1).then_some(21_000)));
        assert_eq!(screen.take(), (Some(20.0), 0));
        assert_eq!(screen.waiting.len(), 1);
    }

    #[test]
    fn late_pictures_are_counted_unless_the_game_is_out_of_sight() {
        let mut screen = ScreenTimes::default();
        screen.shown(1, 0, None);
        screen.shown(1, 1, None);
        screen.shown(2, 3, None);
        // One was replaced on time to be drawn and another never got here, but
        // the last one is only settled by the next picture.
        screen.shown(3, 4, None);
        assert_eq!(screen.take().1, 2);

        for number in 5..100 {
            screen.shown(4, number, None);
        }
        screen.shown(5, 100, None);
        screen.shown(6, 101, None);
        assert_eq!(screen.take().1, 0);
    }
}
