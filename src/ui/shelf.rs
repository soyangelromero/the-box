//! The row of square tiles on Home. One widget draws every tile, so moving the
//! selection is a single short animation instead of a relayout per tile.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, glib, graphene, gsk, pango};

use super::art::{self, rgba, ConsoleModel};
use super::icons;

const TILE: f32 = 86.0;
const TILE_SELECTED: f32 = 128.0;
const GAP: f32 = 14.0;
/// Room for the ring around the selected tile.
const RING: f32 = 6.0;
const RADIUS: f32 = 8.0;
const SPEED_US: f32 = 55_000.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TileArt {
    Game {
        url: Option<String>,
        initials: String,
    },
    Console(ConsoleModel, bool),
    Library,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tile {
    pub key: String,
    pub name: String,
    pub art: TileArt,
}

/// Left edge and size of every tile for the given growth factors.
fn tile_spans(growth: &[f32]) -> Vec<(f32, f32)> {
    let mut x = RING;
    growth
        .iter()
        .map(|growth| {
            let size = TILE + (TILE_SELECTED - TILE) * growth;
            let span = (x, size);
            x += size + GAP;
            span
        })
        .collect()
}

/// Scroll offset that keeps the selected tile and a peek of its neighbours in
/// view, moving as little as possible.
fn scroll_target(count: usize, selected: usize, width: f32, current: f32) -> f32 {
    if count == 0 || width <= 0.0 {
        return 0.0;
    }
    let left = RING + selected as f32 * (TILE + GAP);
    let total = 2.0 * RING + (count - 1) as f32 * (TILE + GAP) + TILE_SELECTED;
    let peek = TILE * 0.6;
    let min = left + TILE_SELECTED + GAP + peek - width;
    let max = left - RING - peek;
    current
        .max(min)
        .min(max)
        .clamp(0.0, (total - width).max(0.0))
}

type IndexCallback = RefCell<Option<Box<dyn Fn(usize)>>>;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Shelf {
        pub tiles: RefCell<Vec<Tile>>,
        pub textures: RefCell<HashMap<String, gdk::Texture>>,
        pub growth: RefCell<Vec<f32>>,
        pub selected: Cell<usize>,
        pub hovered: Cell<Option<usize>>,
        pub offset: Cell<f32>,
        pub last_frame: Cell<Option<i64>>,
        pub tick: RefCell<Option<gtk4::TickCallbackId>>,
        pub on_select: IndexCallback,
        pub on_activate: IndexCallback,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Shelf {
        const NAME: &'static str = "TheBoxShelf";
        type Type = super::Shelf;
        type ParentType = gtk4::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("shelf");
            klass.set_accessible_role(gtk4::AccessibleRole::Button);
        }
    }

    impl ObjectImpl for Shelf {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().set_focusable(true);
            self.obj().install_controllers();
        }
    }

    impl WidgetImpl for Shelf {
        fn measure(&self, orientation: gtk4::Orientation, _: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk4::Orientation::Horizontal {
                (0, 0, -1, -1)
            } else {
                let height = (TILE_SELECTED + 2.0 * RING) as i32;
                (height, height, -1, -1)
            }
        }

        fn size_allocate(&self, width: i32, _: i32, _: i32) {
            // A narrower window must not leave the selection out of view.
            let count = self.tiles.borrow().len();
            let target = scroll_target(count, self.selected.get(), width as f32, self.offset.get());
            if self.tick.borrow().is_none() {
                self.offset.set(target);
            }
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let widget = self.obj();
            let (width, height) = (widget.width() as f32, widget.height() as f32);
            snapshot.push_clip(&graphene::Rect::new(-40.0, 0.0, width + 80.0, height));
            let tiles = self.tiles.borrow();
            let textures = self.textures.borrow();
            let selected = self.selected.get();
            for (index, (x, size)) in tile_spans(&self.growth.borrow()).into_iter().enumerate() {
                let x = x - self.offset.get();
                if x + size < -40.0 || x > width + 40.0 {
                    continue;
                }
                let bounds = graphene::Rect::new(x, RING, size, size);
                let shape = gsk::RoundedRect::from_rect(bounds, RADIUS);
                snapshot.push_rounded_clip(&shape);
                widget.draw_tile(snapshot, &tiles[index], &textures, &bounds);
                if self.hovered.get() == Some(index) && index != selected {
                    snapshot.append_color(&rgba(0xffffff, 0.12), &bounds);
                }
                snapshot.pop();
                if index == selected {
                    let ring = graphene::Rect::new(
                        x - RING + 1.0,
                        1.0,
                        size + 2.0 * RING - 2.0,
                        size + 2.0 * RING - 2.0,
                    );
                    let color = if widget.is_marked() {
                        rgba(art::GREEN_LIGHT, 1.0)
                    } else {
                        rgba(0xffffff, 0.92)
                    };
                    snapshot.append_border(
                        &gsk::RoundedRect::from_rect(ring, RADIUS + 4.0),
                        &[2.5; 4],
                        &[color; 4],
                    );
                }
            }
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct Shelf(ObjectSubclass<imp::Shelf>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl Default for Shelf {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl Shelf {
    pub fn connect_select(&self, callback: impl Fn(usize) + 'static) {
        self.imp().on_select.replace(Some(Box::new(callback)));
    }

    pub fn connect_activate(&self, callback: impl Fn(usize) + 'static) {
        self.imp().on_activate.replace(Some(Box::new(callback)));
    }

    /// Replaces the tiles, keeping textures that are still in use.
    pub fn set_tiles(&self, tiles: Vec<Tile>, selected: usize) {
        let imp = self.imp();
        let selected = selected.min(tiles.len().saturating_sub(1));
        imp.textures.borrow_mut().retain(|url, _| {
            tiles
                .iter()
                .any(|tile| matches!(&tile.art, TileArt::Game { url: Some(own), .. } if own == url))
        });
        imp.growth.replace(
            (0..tiles.len())
                .map(|index| if index == selected { 1.0 } else { 0.0 })
                .collect(),
        );
        imp.hovered.set(None);
        imp.tiles.replace(tiles);
        imp.selected.set(selected);
        imp.offset.set(self.wanted_offset());
        self.announce();
        self.queue_draw();
    }

    pub fn set_texture(&self, url: &str, texture: &gdk::Texture) {
        let used =
            self.imp().tiles.borrow().iter().any(
                |tile| matches!(&tile.art, TileArt::Game { url: Some(own), .. } if own == url),
            );
        if used {
            self.imp()
                .textures
                .borrow_mut()
                .insert(url.to_string(), texture.clone());
            self.queue_draw();
        }
    }

    pub fn clear_textures(&self) {
        self.imp().textures.borrow_mut().clear();
        self.queue_draw();
    }

    /// Image addresses still waiting for a texture.
    pub fn missing_urls(&self) -> Vec<String> {
        let textures = self.imp().textures.borrow();
        self.imp()
            .tiles
            .borrow()
            .iter()
            .filter_map(|tile| match &tile.art {
                TileArt::Game { url: Some(url), .. } if !textures.contains_key(url) => {
                    Some(url.clone())
                }
                _ => None,
            })
            .collect()
    }

    pub fn selected(&self) -> usize {
        self.imp().selected.get()
    }

    /// Selects a tile, animating the row, and reports the change.
    pub fn select(&self, index: usize) {
        let imp = self.imp();
        if index >= imp.tiles.borrow().len() || imp.selected.replace(index) == index {
            return;
        }
        if art::animations_enabled(self) {
            self.animate();
        } else {
            for (tile, growth) in imp.growth.borrow_mut().iter_mut().enumerate() {
                *growth = if tile == index { 1.0 } else { 0.0 };
            }
            imp.offset.set(self.wanted_offset());
        }
        self.announce();
        self.queue_draw();
        if let Some(callback) = imp.on_select.borrow().as_ref() {
            callback(index);
        }
    }

    /// GTK stops marking focus after a few seconds; with a controller it is the
    /// only pointer there is.
    fn is_marked(&self) -> bool {
        let pad = || self.root().is_some_and(|root| root.has_css_class("pad"));
        self.has_visible_focus() || (WidgetExt::has_focus(self) && pad())
    }

    pub fn step_selection(&self, step: i32) {
        let count = self.imp().tiles.borrow().len() as i32;
        if count > 0 {
            let next = (self.selected() as i32 + step).clamp(0, count - 1);
            self.select(next as usize);
        }
    }

    pub fn activate_selected(&self) {
        self.activate_index(self.selected());
    }

    fn activate_index(&self, index: usize) {
        if let Some(callback) = self.imp().on_activate.borrow().as_ref() {
            callback(index);
        }
    }

    fn wanted_offset(&self) -> f32 {
        scroll_target(
            self.imp().tiles.borrow().len(),
            self.selected(),
            self.width() as f32,
            self.imp().offset.get(),
        )
    }

    /// Screen readers follow the selected tile as if it were a button.
    fn announce(&self) {
        let tiles = self.imp().tiles.borrow();
        let name = tiles.get(self.selected()).map_or("", |tile| &tile.name);
        self.update_property(&[gtk4::accessible::Property::Label(name)]);
    }

    fn animate(&self) {
        let imp = self.imp();
        if imp.tick.borrow().is_some() {
            return;
        }
        let id = self.add_tick_callback(|shelf, clock| {
            let imp = shelf.imp();
            let now = clock.frame_time();
            let elapsed = now - imp.last_frame.replace(Some(now)).unwrap_or(now);
            let selected = imp.selected.get();
            let mut settled = true;
            for (index, growth) in imp.growth.borrow_mut().iter_mut().enumerate() {
                let target = if index == selected { 1.0 } else { 0.0 };
                *growth = art::approach(*growth, target, elapsed, SPEED_US);
                settled &= *growth == target;
            }
            let target = shelf.wanted_offset();
            let offset = art::approach(imp.offset.get(), target, elapsed, SPEED_US);
            imp.offset.set(offset);
            shelf.queue_draw();
            if settled && offset == target {
                imp.last_frame.set(None);
                imp.tick.replace(None);
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
        imp.tick.replace(Some(id));
    }

    fn index_at(&self, x: f64, y: f64) -> Option<usize> {
        let x = x as f32 + self.imp().offset.get();
        let y = y as f32 - RING;
        tile_spans(&self.imp().growth.borrow())
            .into_iter()
            .position(|(left, size)| (left..left + size).contains(&x) && (0.0..size).contains(&y))
    }

    fn set_hovered(&self, hovered: Option<usize>) {
        if self.imp().hovered.replace(hovered) != hovered {
            self.set_cursor_from_name(hovered.map(|_| "pointer"));
            self.queue_draw();
        }
    }

    fn install_controllers(&self) {
        let click = gtk4::GestureClick::new();
        let weak = self.downgrade();
        click.connect_pressed(move |_, presses, x, y| {
            let Some(shelf) = weak.upgrade() else { return };
            let Some(index) = shelf.index_at(x, y) else {
                return;
            };
            shelf.grab_focus();
            if presses == 2 && index == shelf.selected() {
                shelf.activate_index(index);
            } else {
                shelf.select(index);
            }
        });
        self.add_controller(click);

        let motion = gtk4::EventControllerMotion::new();
        let weak = self.downgrade();
        motion.connect_motion(move |_, x, y| {
            if let Some(shelf) = weak.upgrade() {
                shelf.set_hovered(shelf.index_at(x, y));
            }
        });
        let weak = self.downgrade();
        motion.connect_leave(move |_| {
            if let Some(shelf) = weak.upgrade() {
                shelf.set_hovered(None);
            }
        });
        self.add_controller(motion);

        let scroll = gtk4::EventControllerScroll::new(
            gtk4::EventControllerScrollFlags::BOTH_AXES
                | gtk4::EventControllerScrollFlags::DISCRETE,
        );
        let weak = self.downgrade();
        scroll.connect_scroll(move |_, dx, dy| {
            if let Some(shelf) = weak.upgrade() {
                let step = if dx.abs() > dy.abs() { dx } else { dy };
                shelf.step_selection(step.signum() as i32);
            }
            glib::Propagation::Stop
        });
        self.add_controller(scroll);

        let keys = gtk4::EventControllerKey::new();
        let weak = self.downgrade();
        keys.connect_key_pressed(move |_, key, _, _| {
            let Some(shelf) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            match key {
                gdk::Key::Left | gdk::Key::KP_Left => shelf.step_selection(-1),
                gdk::Key::Right | gdk::Key::KP_Right => shelf.step_selection(1),
                gdk::Key::Home => shelf.select(0),
                gdk::Key::End => shelf.step_selection(i32::from(i16::MAX)),
                gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space => {
                    shelf.activate_selected();
                }
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        self.add_controller(keys);

        let focus = gtk4::EventControllerFocus::new();
        let weak = self.downgrade();
        let redraw = move || {
            if let Some(shelf) = weak.upgrade() {
                shelf.queue_draw();
            }
        };
        let on_leave = redraw.clone();
        focus.connect_enter(move |_| redraw());
        focus.connect_leave(move |_| on_leave());
        self.add_controller(focus);
    }

    fn draw_tile(
        &self,
        snapshot: &gtk4::Snapshot,
        tile: &Tile,
        textures: &HashMap<String, gdk::Texture>,
        bounds: &graphene::Rect,
    ) {
        match &tile.art {
            TileArt::Game { url, initials } => {
                let texture = url.as_ref().and_then(|url| textures.get(url));
                if let Some(texture) = texture {
                    art::append_cover(snapshot, texture, bounds, gsk::ScalingFilter::Trilinear);
                } else {
                    snapshot.append_color(&rgba(0x242424, 1.0), bounds);
                    self.draw_initials(snapshot, initials, bounds);
                }
            }
            TileArt::Console(model, on) => {
                snapshot.append_color(&rgba(0x107c10, 1.0), bounds);
                let inset = bounds.width() * 0.14;
                art::draw_console(snapshot, *model, *on, &bounds.inset_r(inset, inset));
            }
            TileArt::Library => {
                snapshot.append_color(&rgba(0x2a2a2a, 0.92), bounds);
                if let Ok(path) = gsk::Path::parse(icons::GRID) {
                    let scale = bounds.width() * 0.34 / 20.0;
                    let margin = (bounds.width() - 20.0 * scale) / 2.0;
                    snapshot.save();
                    snapshot.translate(&graphene::Point::new(
                        bounds.x() + margin,
                        bounds.y() + margin,
                    ));
                    snapshot.scale(scale, scale);
                    snapshot.append_fill(&path, gsk::FillRule::Winding, &rgba(0xffffff, 0.9));
                    snapshot.restore();
                }
            }
        }
    }

    fn draw_initials(&self, snapshot: &gtk4::Snapshot, text: &str, bounds: &graphene::Rect) {
        let layout = self.create_pango_layout(Some(text));
        let mut font = pango::FontDescription::from_string("Selawik Semibold");
        font.set_absolute_size(f64::from(bounds.width() * 0.3) * f64::from(pango::SCALE));
        layout.set_font_description(Some(&font));
        let (width, height) = layout.pixel_size();
        snapshot.save();
        snapshot.translate(&graphene::Point::new(
            bounds.x() + (bounds.width() - width as f32) / 2.0,
            bounds.y() + (bounds.height() - height as f32) / 2.0,
        ));
        snapshot.append_layout(&layout, &rgba(0xffffff, 0.38));
        snapshot.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_never_overlap_while_growing() {
        for growth in [[1.0, 0.0, 0.0], [0.4, 0.6, 0.0], [0.0, 0.0, 1.0]] {
            let spans = tile_spans(&growth);
            for pair in spans.windows(2) {
                assert!((pair[1].0 - (pair[0].0 + pair[0].1) - GAP).abs() < 0.001);
            }
        }
    }

    #[test]
    fn scrolling_keeps_the_selection_visible() {
        let width = 600.0;
        for selected in 0..12 {
            for current in [0.0, 200.0, 900.0] {
                let offset = scroll_target(12, selected, width, current);
                let left = RING + selected as f32 * (TILE + GAP) - offset;
                assert!(left >= 0.0, "{selected} {current} {left}");
                assert!(left + TILE_SELECTED <= width + RING, "{selected} {current}");
            }
        }
        // A row that fits never scrolls.
        assert_eq!(scroll_target(3, 2, width, 50.0), 0.0);
        assert_eq!(scroll_target(0, 0, width, 50.0), 0.0);
    }
}
