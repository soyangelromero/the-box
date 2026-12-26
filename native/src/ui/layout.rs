//! Shared layout: exact 2:3 posters, width/height clamped centered content and
//! the message shown when a page has nothing else to offer.

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

const POSTER_MIN_WIDTH: i32 = 150;
const POSTER_NAT_WIDTH: i32 = 176;

/// Height of a 2:3 poster for the given width.
pub fn poster_height(width: i32) -> i32 {
    (width.max(0) * 3) / 2
}

/// Returns `(offset, size)` for a child centered in `available`, no wider than
/// `max` (unless its minimum demands it) and never larger than `available`.
pub fn clamp_span(available: i32, min: i32, max: i32) -> (i32, i32) {
    let size = available.min(max.max(min)).max(0);
    ((available - size) / 2, size)
}

mod imp {
    use std::cell::Cell;

    use gtk4::glib;
    use gtk4::prelude::*;
    use gtk4::subclass::prelude::*;

    #[derive(Default)]
    pub struct PosterLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for PosterLayout {
        const NAME: &'static str = "TheBoxPosterLayout";
        type Type = super::PosterLayout;
        type ParentType = gtk4::LayoutManager;
    }

    impl ObjectImpl for PosterLayout {}

    impl LayoutManagerImpl for PosterLayout {
        fn request_mode(&self, _widget: &gtk4::Widget) -> gtk4::SizeRequestMode {
            gtk4::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk4::Widget,
            orientation: gtk4::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            // GTK expects a child to be measured before it is allocated.
            if let Some(child) = widget.first_child() {
                let _ = child.measure(orientation, -1);
            }
            if orientation == gtk4::Orientation::Horizontal {
                (super::POSTER_MIN_WIDTH, super::POSTER_NAT_WIDTH, -1, -1)
            } else {
                let width = if for_size <= 0 {
                    super::POSTER_NAT_WIDTH
                } else {
                    for_size
                };
                let height = super::poster_height(width);
                (height, height, -1, -1)
            }
        }

        fn allocate(&self, widget: &gtk4::Widget, width: i32, height: i32, baseline: i32) {
            if let Some(child) = widget.first_child() {
                child.allocate(width, height, baseline, None);
            }
        }
    }

    #[derive(Default)]
    pub struct ClampLayout {
        pub max_width: Cell<i32>,
        /// Zero or negative leaves the height unclamped.
        pub max_height: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ClampLayout {
        const NAME: &'static str = "TheBoxClampLayout";
        type Type = super::ClampLayout;
        type ParentType = gtk4::LayoutManager;
    }

    impl ObjectImpl for ClampLayout {}

    impl LayoutManagerImpl for ClampLayout {
        fn request_mode(&self, _widget: &gtk4::Widget) -> gtk4::SizeRequestMode {
            gtk4::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk4::Widget,
            orientation: gtk4::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let Some(child) = widget.first_child().filter(|child| child.should_layout()) else {
                return (0, 0, -1, -1);
            };
            let max_width = self.max_width.get();
            if orientation == gtk4::Orientation::Horizontal {
                let (min, nat, _, _) = child.measure(orientation, -1);
                (min, nat.min(max_width.max(min)), -1, -1)
            } else {
                let (min_width, _, _, _) = child.measure(gtk4::Orientation::Horizontal, -1);
                let width = if for_size > 0 {
                    for_size.min(max_width)
                } else {
                    max_width
                };
                let (min, mut nat, _, _) = child.measure(orientation, width.max(min_width));
                let max_height = self.max_height.get();
                if max_height > 0 {
                    nat = nat.min(max_height).max(min);
                }
                (min, nat, -1, -1)
            }
        }

        fn allocate(&self, widget: &gtk4::Widget, width: i32, height: i32, baseline: i32) {
            let Some(child) = widget.first_child().filter(|child| child.should_layout()) else {
                return;
            };
            let (min_width, _, _, _) = child.measure(gtk4::Orientation::Horizontal, -1);
            let (dx, alloc_width) = super::clamp_span(width, min_width, self.max_width.get());
            let max_height = self.max_height.get();
            let (dy, alloc_height) = if max_height > 0 {
                let (min_height, _, _, _) =
                    child.measure(gtk4::Orientation::Vertical, alloc_width.max(min_width));
                super::clamp_span(height, min_height, max_height)
            } else {
                (0, height)
            };
            let offset = gtk4::graphene::Point::new(dx as f32, dy as f32);
            let transform = gtk4::gsk::Transform::new().translate(&offset);
            child.allocate(alloc_width, alloc_height, baseline, Some(transform));
        }
    }
}

glib::wrapper! {
    /// Sizes its single child to the full width at an exact 2:3 height.
    pub struct PosterLayout(ObjectSubclass<imp::PosterLayout>)
        @extends gtk4::LayoutManager;
}

impl PosterLayout {
    pub fn new() -> Self {
        glib::Object::new()
    }
}

impl Default for PosterLayout {
    fn default() -> Self {
        Self::new()
    }
}

glib::wrapper! {
    /// Centers its single child and limits its width and optionally height.
    pub struct ClampLayout(ObjectSubclass<imp::ClampLayout>)
        @extends gtk4::LayoutManager;
}

impl ClampLayout {
    pub fn new(max_width: i32) -> Self {
        Self::with_max_height(max_width, 0)
    }

    pub fn with_max_height(max_width: i32, max_height: i32) -> Self {
        let layout: Self = glib::Object::new();
        layout.imp().max_width.set(max_width);
        layout.imp().max_height.set(max_height);
        layout
    }
}

/// Buttons center their label; those in a list read better from the left.
pub fn align_button_label(button: &gtk4::Button) {
    if let Some(label) = button.child() {
        label.set_halign(gtk4::Align::Start);
    }
}

/// Wraps `child` in a box managed by a [`ClampLayout`]. Do not change the box's
/// spacing, orientation or homogeneity afterwards: those belong to `BoxLayout`.
pub fn clamp_box(
    child: &impl IsA<gtk4::Widget>,
    max_width: i32,
    max_height: Option<i32>,
) -> gtk4::Box {
    let container = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    container.append(child);
    let layout = match max_height {
        Some(max_height) => ClampLayout::with_max_height(max_width, max_height),
        None => ClampLayout::new(max_width),
    };
    container.set_layout_manager(Some(layout));
    container
}

/// A page-sized message: what happened, what to do and at most one button.
pub struct Message {
    pub root: gtk4::Box,
    pub title: gtk4::Label,
    pub text: gtk4::Label,
}

impl Message {
    pub fn new(button: Option<&gtk4::Button>) -> Self {
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.add_css_class("message");
        root.set_valign(gtk4::Align::Center);
        root.set_halign(gtk4::Align::Start);
        let title = super::home::hero_label("message-title", 3, 34);
        let text = super::home::hero_label("message-text", 6, 62);
        root.append(&title);
        root.append(&text);
        if let Some(button) = button {
            button.set_halign(gtk4::Align::Start);
            root.append(button);
        }
        Self { root, title, text }
    }

    pub fn set(&self, title: &str, text: &str) {
        self.title.set_text(title);
        self.text.set_text(text);
        self.text.set_visible(!text.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poster_height_is_two_by_three() {
        assert_eq!(poster_height(176), 264);
        assert_eq!(poster_height(150), 225);
        assert_eq!(poster_height(-5), 0);
    }

    #[test]
    fn clamp_span_centers_and_never_exceeds_available() {
        assert_eq!(clamp_span(1000, 100, 560), (220, 560));
        assert_eq!(clamp_span(400, 100, 560), (0, 400));
        assert_eq!(clamp_span(1000, 600, 560), (200, 600));
        assert_eq!(clamp_span(300, 600, 560), (0, 300));
        assert_eq!(clamp_span(0, 0, 560), (0, 0));
    }
}
