//! Hand-drawn widgets: Fluent icons, the full-window backdrop, the consoles
//! and the connection progress line.
//!
//! Everything is drawn from render nodes, so it stays sharp at any scale and
//! costs nothing while it does not change: only fades use the frame clock.

use std::cell::{Cell, RefCell};

use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, glib, graphene, gsk};

const FADE_US: f32 = 380_000.0;

pub fn rgba(hex: u32, alpha: f32) -> gdk::RGBA {
    let channel = |shift: u32| ((hex >> shift) & 0xff) as f32 / 255.0;
    gdk::RGBA::new(channel(16), channel(8), channel(0), alpha)
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> graphene::Rect {
    graphene::Rect::new(x, y, width, height)
}

/// Rectangle that covers `bounds` with a `width` x `height` image, keeping the
/// top visible when it is taller, where cover art has its subject.
pub fn cover_rect(width: f32, height: f32, bounds: &graphene::Rect) -> graphene::Rect {
    let scale = (bounds.width() / width.max(1.0)).max(bounds.height() / height.max(1.0));
    let (w, h) = (width * scale, height * scale);
    rect(
        bounds.x() + (bounds.width() - w) / 2.0,
        bounds.y() + (bounds.height() - h) * 0.3,
        w,
        h,
    )
}

pub fn append_cover(
    snapshot: &gtk4::Snapshot,
    texture: &gdk::Texture,
    bounds: &graphene::Rect,
    filter: gsk::ScalingFilter,
) {
    let target = cover_rect(texture.width() as f32, texture.height() as f32, bounds);
    snapshot.push_clip(bounds);
    snapshot.append_scaled_texture(texture, filter, &target);
    snapshot.pop();
}

pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

pub fn animations_enabled(widget: &impl IsA<gtk4::Widget>) -> bool {
    widget.is_mapped() && widget.settings().is_gtk_enable_animations()
}

/// Which console to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleModel {
    SeriesX,
    SeriesS,
    /// Xbox One, One S and One X share a shape and differ in colour.
    One {
        white: bool,
    },
}

impl ConsoleModel {
    pub fn from_type(raw: &str) -> Self {
        match raw.trim() {
            "XboxSeriesS" => Self::SeriesS,
            "XboxOneS" => Self::One { white: true },
            "XboxOne" | "XboxOneX" => Self::One { white: false },
            _ => Self::SeriesX,
        }
    }

    /// Size of the drawing in its own units.
    fn canvas(self) -> (f32, f32) {
        match self {
            Self::SeriesX | Self::SeriesS => (116.0, 178.0),
            Self::One { .. } => (164.0, 86.0),
        }
    }
}

fn fill(snapshot: &gtk4::Snapshot, path: &str, color: &gdk::RGBA) {
    if let Ok(path) = gsk::Path::parse(path) {
        snapshot.append_fill(&path, gsk::FillRule::Winding, color);
    }
}

fn line(snapshot: &gtk4::Snapshot, path: &str, width: f32, color: &gdk::RGBA) {
    if let Ok(path) = gsk::Path::parse(path) {
        let stroke = gsk::Stroke::new(width);
        stroke.set_line_cap(gsk::LineCap::Round);
        stroke.set_line_join(gsk::LineJoin::Round);
        snapshot.append_stroke(&path, &stroke, color);
    }
}

fn dots(snapshot: &gtk4::Snapshot, points: impl Iterator<Item = (f32, f32, f32)>, color: u32) {
    let builder = gsk::PathBuilder::new();
    for (x, y, radius) in points {
        builder.add_circle(&graphene::Point::new(x, y), radius);
    }
    snapshot.append_fill(
        &builder.to_path(),
        gsk::FillRule::Winding,
        &rgba(color, 1.0),
    );
}

/// The power button: a dim ring that lights up white like the real one.
fn power_light(snapshot: &gtk4::Snapshot, x: f32, y: f32, radius: f32, on: bool, idle: u32) {
    let circle = |radius: f32| {
        let builder = gsk::PathBuilder::new();
        builder.add_circle(&graphene::Point::new(x, y), radius);
        builder.to_path()
    };
    let rule = gsk::FillRule::Winding;
    if on {
        snapshot.append_fill(&circle(radius * 2.0), rule, &rgba(0xffffff, 0.10));
        snapshot.append_fill(&circle(radius * 1.45), rule, &rgba(0xffffff, 0.18));
        snapshot.append_fill(&circle(radius), rule, &rgba(0xffffff, 1.0));
    } else {
        snapshot.append_fill(&circle(radius), rule, &rgba(idle, 1.0));
    }
}

/// Draws a console centred in `bounds`.
pub fn draw_console(
    snapshot: &gtk4::Snapshot,
    model: ConsoleModel,
    on: bool,
    bounds: &graphene::Rect,
) {
    let (width, height) = model.canvas();
    let scale = (bounds.width() / width).min(bounds.height() / height);
    snapshot.save();
    snapshot.translate(&graphene::Point::new(
        bounds.x() + (bounds.width() - width * scale) / 2.0,
        bounds.y() + (bounds.height() - height * scale) / 2.0,
    ));
    snapshot.scale(scale, scale);
    match model {
        ConsoleModel::SeriesX => draw_series_x(snapshot, on),
        ConsoleModel::SeriesS => draw_series_s(snapshot, on),
        ConsoleModel::One { white } => draw_one(snapshot, on, white),
    }
    snapshot.restore();
}

fn draw_series_x(s: &gtk4::Snapshot, on: bool) {
    fill(s, "M76 28 L112 14 V160 L76 174 Z", &rgba(0x171717, 1.0));
    fill(s, "M4 28 L40 14 H112 L76 28 Z", &rgba(0x0b0b0b, 1.0));
    fill(s, "M4 28 H76 V174 H6 Q4 174 4 172 Z", &rgba(0x262626, 1.0));
    // The vent on top, green inside where the fan sits.
    let vent = |green: bool| {
        (0..5).flat_map(move |row| {
            (0..11).filter_map(move |column| {
                let (u, v) = ((column as f32 + 0.5) / 11.0, (row as f32 + 0.5) / 5.0);
                let inside = (u - 0.5).powi(2) / 0.14 + (v - 0.5).powi(2) / 0.13 < 1.0;
                (inside == green).then_some((
                    8.0 + u * 68.0 + (1.0 - v) * 32.0,
                    15.6 + v * 11.0,
                    0.95,
                ))
            })
        })
    };
    dots(s, vent(false), 0x2c2c2c);
    dots(s, vent(true), if on { 0x2fb52f } else { 0x1d5c1d });
    let edge = rgba(0xffffff, 0.16);
    line(s, "M4 28 H76 L112 14", 0.7, &edge);
    line(s, "M76 28 V174", 0.6, &rgba(0xffffff, 0.09));
    line(s, "M12.5 126 V152", 1.6, &rgba(0x0c0c0c, 1.0));
    line(s, "M66 160 H70", 1.6, &rgba(0x0c0c0c, 1.0));
    power_light(s, 14.0, 40.0, 3.1, on, 0x4a4a4a);
}

fn draw_series_s(s: &gtk4::Snapshot, on: bool) {
    fill(s, "M30 28 L4 16 V162 L30 174 Z", &rgba(0xc4c4c4, 1.0));
    fill(s, "M4 16 H86 L112 28 H30 Z", &rgba(0xffffff, 1.0));
    fill(
        s,
        "M30 28 H112 V172 Q112 174 110 174 H30 Z",
        &rgba(0xebebeb, 1.0),
    );
    let (cx, cy, radius) = (71.0_f32, 72.0_f32, 33.0_f32);
    dots(s, std::iter::once((cx, cy, radius)), 0x151515);
    let grille = (-7..=7).flat_map(move |row: i32| {
        (-7..=7).filter_map(move |column: i32| {
            let (x, y) = (column as f32 * 4.1, row as f32 * 4.1);
            (x.hypot(y) < radius - 3.4).then_some((cx + x, cy + y, 1.15))
        })
    });
    dots(s, grille, 0x303030);
    line(s, "M30 28 V174", 0.6, &rgba(0x000000, 0.10));
    line(s, "M13 122 V142", 1.4, &rgba(0x8d8d8d, 1.0));
    power_light(s, 13.0, 34.0, 2.8, on, 0x8d8d8d);
}

fn draw_one(s: &gtk4::Snapshot, on: bool, white: bool) {
    let (front, side, top, detail) = if white {
        (0xebebeb, 0xc4c4c4, 0xffffff, 0xb4b4b4)
    } else {
        (0x262626, 0x171717, 0x303030, 0x0c0c0c)
    };
    fill(s, "M132 44 L160 16 V48 L132 76 Z", &rgba(side, 1.0));
    fill(s, "M4 44 L32 16 H160 L132 44 Z", &rgba(top, 1.0));
    fill(s, "M4 44 H132 V76 H4 Z", &rgba(front, 1.0));
    fill(s, "M8 76 H128 V79 H8 Z", &rgba(0x0a0a0a, 1.0));
    line(s, "M4 44 H132 L160 16", 0.6, &rgba(0xffffff, 0.18));
    line(s, "M12 54 H54", 1.6, &rgba(detail, 1.0));
    if white {
        let grille = (0..5).flat_map(|row| {
            (0..12).map(move |column| (70.0 + column as f32 * 4.0, 50.0 + row as f32 * 5.0, 0.8))
        });
        dots(s, grille, detail);
    }
    power_light(s, 124.0, 54.0, 2.8, on, detail);
}

/// What fills the window behind the page.
#[derive(Clone)]
pub enum Scene {
    Plain,
    Art(gdk::Texture),
    Console(ConsoleModel, bool),
}

impl Scene {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Plain, Self::Plain) => true,
            (Self::Art(a), Self::Art(b)) => a == b,
            (Self::Console(a, on_a), Self::Console(b, on_b)) => a == b && on_a == on_b,
            _ => false,
        }
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Icon {
        pub path: RefCell<Option<gsk::Path>>,
        pub size: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Icon {
        const NAME: &'static str = "TheBoxIcon";
        type Type = super::Icon;
        type ParentType = gtk4::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("fluent-icon");
            klass.set_accessible_role(gtk4::AccessibleRole::Presentation);
        }
    }

    impl ObjectImpl for Icon {}

    impl WidgetImpl for Icon {
        fn measure(&self, _: gtk4::Orientation, _: i32) -> (i32, i32, i32, i32) {
            (self.size.get(), self.size.get(), -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let widget = self.obj();
            if let Some(path) = self.path.borrow().as_ref() {
                let (width, height) = (widget.width() as f32, widget.height() as f32);
                let size = self.size.get() as f32;
                snapshot.translate(&graphene::Point::new(
                    (width - size) / 2.0,
                    (height - size) / 2.0,
                ));
                snapshot.scale(size / 20.0, size / 20.0);
                snapshot.append_fill(path, gsk::FillRule::Winding, &widget.color());
            }
        }
    }

    pub struct Backdrop {
        pub scene: RefCell<Scene>,
        pub previous: RefCell<Option<Scene>>,
        pub fade_start: Cell<Option<i64>>,
        pub fade: Cell<f32>,
        pub dim: Cell<f32>,
        pub dim_target: Cell<f32>,
        pub tick: RefCell<Option<gtk4::TickCallbackId>>,
    }

    impl Default for Backdrop {
        fn default() -> Self {
            Self {
                scene: RefCell::new(Scene::Plain),
                previous: RefCell::new(None),
                fade_start: Cell::new(None),
                fade: Cell::new(1.0),
                dim: Cell::new(0.0),
                dim_target: Cell::new(0.0),
                tick: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Backdrop {
        const NAME: &'static str = "TheBoxBackdrop";
        type Type = super::Backdrop;
        type ParentType = gtk4::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_accessible_role(gtk4::AccessibleRole::Presentation);
        }
    }

    impl ObjectImpl for Backdrop {}

    impl WidgetImpl for Backdrop {
        fn measure(&self, _: gtk4::Orientation, _: i32) -> (i32, i32, i32, i32) {
            (0, 0, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let widget = self.obj();
            let bounds = rect(0.0, 0.0, widget.width() as f32, widget.height() as f32);
            snapshot.push_clip(&bounds);
            snapshot.append_color(&rgba(super::CANVAS, 1.0), &bounds);
            if let Some(previous) = self.previous.borrow().as_ref() {
                draw_scene(snapshot, previous, &bounds);
            }
            let fade = ease_out(self.fade.get());
            if fade < 1.0 {
                snapshot.push_opacity(f64::from(fade));
                draw_scene(snapshot, &self.scene.borrow(), &bounds);
                snapshot.pop();
            } else {
                draw_scene(snapshot, &self.scene.borrow(), &bounds);
            }
            if self.dim.get() > 0.0 {
                snapshot.append_color(&rgba(0x000000, self.dim.get()), &bounds);
            }
            snapshot.pop();
        }
    }

    pub struct ConsoleArt {
        pub model: Cell<ConsoleModel>,
        pub on: Cell<bool>,
    }

    impl Default for ConsoleArt {
        fn default() -> Self {
            Self {
                model: Cell::new(ConsoleModel::SeriesX),
                on: Cell::new(false),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ConsoleArt {
        const NAME: &'static str = "TheBoxConsoleArt";
        type Type = super::ConsoleArt;
        type ParentType = gtk4::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_accessible_role(gtk4::AccessibleRole::Presentation);
        }
    }

    impl ObjectImpl for ConsoleArt {}

    impl WidgetImpl for ConsoleArt {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let widget = self.obj();
            let bounds = rect(0.0, 0.0, widget.width() as f32, widget.height() as f32);
            draw_console(snapshot, self.model.get(), self.on.get(), &bounds);
        }
    }

    #[derive(Default)]
    pub struct Mark;

    #[glib::object_subclass]
    impl ObjectSubclass for Mark {
        const NAME: &'static str = "TheBoxMark";
        type Type = super::Mark;
        type ParentType = gtk4::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_accessible_role(gtk4::AccessibleRole::Presentation);
        }
    }

    impl ObjectImpl for Mark {}

    impl WidgetImpl for Mark {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let widget = self.obj();
            let size = widget.width().min(widget.height()) as f32;
            // The cube of the app icon, without its tile.
            snapshot.scale(size / 52.0, size / 52.0);
            snapshot.translate(&graphene::Point::new(-6.0, -6.5));
            fill(snapshot, "M32 7 55 20 32 33 9 20Z", &rgba(0xadfa76, 1.0));
            fill(snapshot, "M9 24 30 36V58L9 46Z", &rgba(0x64c349, 1.0));
            fill(snapshot, "M55 24 34 36V58L55 46Z", &rgba(0x319038, 1.0));
        }
    }

    #[derive(Default)]
    pub struct ProgressLine {
        pub shown: Cell<f32>,
        pub target: Cell<f32>,
        pub last_frame: Cell<Option<i64>>,
        pub tick: RefCell<Option<gtk4::TickCallbackId>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ProgressLine {
        const NAME: &'static str = "TheBoxProgressLine";
        type Type = super::ProgressLine;
        type ParentType = gtk4::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_accessible_role(gtk4::AccessibleRole::Presentation);
        }
    }

    impl ObjectImpl for ProgressLine {}

    impl WidgetImpl for ProgressLine {
        fn measure(&self, orientation: gtk4::Orientation, _: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk4::Orientation::Horizontal {
                (120, 340, -1, -1)
            } else {
                (3, 3, -1, -1)
            }
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let widget = self.obj();
            let (width, height) = (widget.width() as f32, widget.height() as f32);
            snapshot.append_color(&rgba(0xffffff, 0.18), &rect(0.0, 0.0, width, height));
            snapshot.append_color(
                &rgba(super::GREEN_LIGHT, 1.0),
                &rect(0.0, 0.0, width * self.shown.get(), height),
            );
        }
    }
}

/// Neutral page colour, the same as `.app` in the stylesheet.
const CANVAS: u32 = 0x101010;
/// Lit parts: progress, "on" marks and keyboard focus.
pub const GREEN_LIGHT: u32 = 0x6fcf4a;

fn draw_scene(snapshot: &gtk4::Snapshot, scene: &Scene, bounds: &graphene::Rect) {
    let (width, height) = (bounds.width(), bounds.height());
    let stop = |offset, color: u32, alpha| gsk::ColorStop::new(offset, rgba(color, alpha));
    match scene {
        Scene::Plain => {}
        Scene::Art(texture) => {
            append_cover(snapshot, texture, bounds, gsk::ScalingFilter::Linear);
            // Shade only where text sits: the bottom left corner and the top.
            snapshot.append_linear_gradient(
                bounds,
                &graphene::Point::new(0.0, 0.0),
                &graphene::Point::new(width * 0.72, 0.0),
                &[
                    stop(0.0, CANVAS, 0.82),
                    stop(0.45, CANVAS, 0.5),
                    stop(1.0, CANVAS, 0.0),
                ],
            );
            snapshot.append_linear_gradient(
                bounds,
                &graphene::Point::new(0.0, height),
                &graphene::Point::new(0.0, height * 0.35),
                &[
                    stop(0.0, CANVAS, 0.92),
                    stop(0.4, CANVAS, 0.55),
                    stop(1.0, CANVAS, 0.0),
                ],
            );
            snapshot.append_linear_gradient(
                bounds,
                &graphene::Point::new(0.0, 0.0),
                &graphene::Point::new(0.0, 230.0),
                &[stop(0.0, CANVAS, 0.72), stop(1.0, CANVAS, 0.0)],
            );
        }
        Scene::Console(model, on) => {
            snapshot.append_linear_gradient(
                bounds,
                &graphene::Point::new(0.0, height),
                &graphene::Point::new(width, 0.0),
                &[
                    stop(0.0, CANVAS, 1.0),
                    stop(0.35, 0x0f1a0f, 1.0),
                    stop(1.0, 0x0e4a0e, 1.0),
                ],
            );
            let art_height = height * 0.74;
            // Beside the text there is no room in a narrow window: let it peek.
            let left = if width < 760.0 { 0.68 } else { 0.52 };
            draw_console(
                snapshot,
                *model,
                *on,
                &rect(width * left, height * 0.2, width * 0.42, art_height),
            );
        }
    }
}

glib::wrapper! {
    /// A Fluent icon that takes the CSS colour of its place.
    pub struct Icon(ObjectSubclass<imp::Icon>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl Icon {
    pub fn new(path: &str, size: i32) -> Self {
        let icon: Self = glib::Object::new();
        icon.imp().size.set(size);
        icon.set_valign(gtk4::Align::Center);
        icon.set_path(path);
        icon
    }

    pub fn set_path(&self, path: &str) {
        *self.imp().path.borrow_mut() = gsk::Path::parse(path).ok();
        self.queue_draw();
    }
}

glib::wrapper! {
    /// Full-window artwork behind the pages, cross-fading between scenes.
    pub struct Backdrop(ObjectSubclass<imp::Backdrop>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl Default for Backdrop {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl Backdrop {
    pub fn set_scene(&self, scene: Scene) {
        let imp = self.imp();
        if imp.scene.borrow().same(&scene) {
            return;
        }
        let old = imp.scene.replace(scene);
        if animations_enabled(self) {
            imp.previous.replace(Some(old));
            imp.fade.set(0.0);
            imp.fade_start.set(None);
            self.animate();
        } else {
            imp.previous.replace(None);
            imp.fade.set(1.0);
        }
        self.queue_draw();
    }

    /// Extra darkness over the whole scene, from 0 to 1.
    pub fn set_dim(&self, dim: f32) {
        let imp = self.imp();
        if imp.dim_target.replace(dim) == dim {
            return;
        }
        if animations_enabled(self) {
            self.animate();
        } else {
            imp.dim.set(dim);
        }
        self.queue_draw();
    }

    fn animate(&self) {
        let imp = self.imp();
        if imp.tick.borrow().is_some() {
            return;
        }
        let id = self.add_tick_callback(|widget, clock| widget.step(clock.frame_time()));
        imp.tick.replace(Some(id));
    }

    fn step(&self, now: i64) -> glib::ControlFlow {
        let imp = self.imp();
        let start = imp.fade_start.get().unwrap_or(now);
        imp.fade_start.set(Some(start));
        if imp.fade.get() < 1.0 {
            let fade = ((now - start) as f32 / FADE_US).min(1.0);
            imp.fade.set(fade);
            if fade >= 1.0 {
                // Frees the texture that is no longer visible.
                imp.previous.replace(None);
            }
        }
        let (dim, target) = (imp.dim.get(), imp.dim_target.get());
        imp.dim.set(if (target - dim).abs() < 0.02 {
            target
        } else {
            dim + (target - dim) * 0.16
        });
        self.queue_draw();
        if imp.fade.get() >= 1.0 && imp.dim.get() == target {
            imp.fade_start.set(None);
            imp.tick.replace(None);
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    }
}

glib::wrapper! {
    /// One console drawing sized by its size request.
    pub struct ConsoleArt(ObjectSubclass<imp::ConsoleArt>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl ConsoleArt {
    pub fn new(model: ConsoleModel, on: bool) -> Self {
        let art: Self = glib::Object::new();
        art.imp().model.set(model);
        art.imp().on.set(on);
        art
    }
}

glib::wrapper! {
    /// The Box's own cube.
    pub struct Mark(ObjectSubclass<imp::Mark>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl Mark {
    pub fn new(size: i32) -> Self {
        let mark: Self = glib::Object::new();
        mark.set_size_request(size, size);
        mark.set_valign(gtk4::Align::Center);
        mark.set_halign(gtk4::Align::Start);
        mark
    }
}

glib::wrapper! {
    /// Thin determinate line. It only animates while moving to a new value.
    pub struct ProgressLine(ObjectSubclass<imp::ProgressLine>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl Default for ProgressLine {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl ProgressLine {
    pub fn set_fraction(&self, fraction: f32) {
        let imp = self.imp();
        let fraction = fraction.clamp(0.0, 1.0);
        if imp.target.replace(fraction) == fraction {
            return;
        }
        // Going back means a new attempt, which starts clean.
        if fraction < imp.shown.get() || !animations_enabled(self) {
            imp.shown.set(fraction);
        } else if imp.tick.borrow().is_none() {
            let id = self.add_tick_callback(|line, clock| {
                let imp = line.imp();
                let now = clock.frame_time();
                let elapsed = now - imp.last_frame.replace(Some(now)).unwrap_or(now);
                let (shown, target) = (imp.shown.get(), imp.target.get());
                let next = approach(shown, target, elapsed, 140_000.0);
                imp.shown.set(next);
                line.queue_draw();
                if next == target {
                    imp.last_frame.set(None);
                    imp.tick.replace(None);
                    return glib::ControlFlow::Break;
                }
                glib::ControlFlow::Continue
            });
            imp.tick.replace(Some(id));
        }
        self.queue_draw();
    }
}

/// Moves `value` towards `target` at a speed independent of the frame rate,
/// and lands exactly on it.
pub fn approach(value: f32, target: f32, elapsed_us: i64, time_constant_us: f32) -> f32 {
    let step = 1.0 - (-(elapsed_us.max(0) as f32) / time_constant_us).exp();
    let next = value + (target - value) * step;
    if (target - next).abs() <= 0.004 * (1.0 + target.abs()).min(125.0) {
        target
    } else {
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consoles_are_recognised_by_type() {
        assert_eq!(
            ConsoleModel::from_type("XboxSeriesS"),
            ConsoleModel::SeriesS
        );
        assert_eq!(
            ConsoleModel::from_type("XboxSeriesX"),
            ConsoleModel::SeriesX
        );
        assert_eq!(
            ConsoleModel::from_type(" XboxOneS "),
            ConsoleModel::One { white: true }
        );
        assert_eq!(ConsoleModel::from_type("future"), ConsoleModel::SeriesX);
    }

    #[test]
    fn cover_fills_the_bounds_without_distortion() {
        let bounds = rect(0.0, 0.0, 1200.0, 675.0);
        let tall = cover_rect(300.0, 450.0, &bounds);
        assert_eq!((tall.width(), tall.height()), (1200.0, 1800.0));
        assert!(tall.y() < 0.0 && tall.y() + tall.height() > 675.0);
        let wide = cover_rect(4000.0, 1000.0, &bounds);
        assert_eq!((wide.width(), wide.height()), (2700.0, 675.0));
        assert_eq!(wide.x(), -750.0);
    }

    #[test]
    fn approach_lands_on_the_target() {
        let mut value = 0.0;
        let mut frames = 0;
        while value != 1.0 {
            let next = approach(value, 1.0, 16_667, 60_000.0);
            assert!(next > value);
            value = next;
            frames += 1;
            assert!(frames < 60);
        }
        assert_eq!(approach(0.3, 0.3, 0, 60_000.0), 0.3);
    }
}
