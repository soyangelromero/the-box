//! Page numbers under a long list.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Button, Label, Orientation};

use super::art::Icon;
use super::icons;
use crate::i18n::tr;

/// An odd number, so the current page can sit in the middle.
const SLOTS: usize = 7;

pub struct Pager {
    root: GtkBox,
    previous: Button,
    next: Button,
    slots: [Button; SLOTS],
    /// Page behind each slot; nothing for the gaps.
    pages: RefCell<Vec<Option<u32>>>,
    current: Cell<u32>,
}

impl Pager {
    /// `on_page` receives the page to show, counted from zero.
    pub fn new(on_page: impl Fn(u32) + 'static) -> Rc<Self> {
        let on_page = Rc::new(on_page);
        let arrow = |path: &'static str| {
            let button = Button::new();
            button.add_css_class("page-arrow");
            button.set_child(Some(&Icon::new(path, 20)));
            button
        };
        // Only seen while the controller is in use.
        let trigger = |name: &str| {
            let label = Label::new(Some(name));
            label.add_css_class("page-trigger");
            label
        };
        let root = GtkBox::new(Orientation::Horizontal, 4);
        root.add_css_class("pager");
        root.set_halign(Align::Center);
        let previous = arrow(icons::PREVIOUS);
        let next = arrow(icons::NEXT);
        let slots: [Button; SLOTS] = std::array::from_fn(|_| {
            let button = Button::with_label("");
            button.add_css_class("page-number");
            button
        });
        root.append(&trigger("LT"));
        root.append(&previous);
        for slot in &slots {
            root.append(slot);
        }
        root.append(&next);
        root.append(&trigger("RT"));

        let pager = Rc::new(Self {
            root,
            previous,
            next,
            slots,
            pages: RefCell::default(),
            current: Cell::new(0),
        });
        for (button, step) in [(&pager.previous, -1), (&pager.next, 1)] {
            let weak = Rc::downgrade(&pager);
            let on_page = Rc::clone(&on_page);
            button.connect_clicked(move |_| {
                if let Some(pager) = weak.upgrade() {
                    on_page(pager.current.get().saturating_add_signed(step));
                }
            });
        }
        for (index, slot) in pager.slots.iter().enumerate() {
            let weak = Rc::downgrade(&pager);
            let on_page = Rc::clone(&on_page);
            slot.connect_clicked(move |_| {
                let page = weak
                    .upgrade()
                    .and_then(|pager| pager.pages.borrow().get(index).copied().flatten());
                if let Some(page) = page {
                    on_page(page);
                }
            });
        }
        pager.refresh_labels();
        pager
    }

    pub fn widget(&self) -> &GtkBox {
        &self.root
    }

    /// A single page needs no numbers.
    pub fn set(&self, current: u32, total: u32) {
        let had_focus = self.root.focus_child().is_some();
        self.current.set(current);
        let pages = numbers(current, total);
        for (index, slot) in self.slots.iter().enumerate() {
            let page = pages.get(index).copied();
            slot.set_visible(page.is_some());
            let number = page.flatten();
            slot.set_label(&number.map_or_else(|| "…".into(), |page| (page + 1).to_string()));
            slot.set_sensitive(number.is_some());
            if number == Some(current) {
                slot.add_css_class("current");
                if had_focus {
                    slot.grab_focus();
                }
            } else {
                slot.remove_css_class("current");
            }
        }
        self.pages.replace(pages);
        self.previous.set_sensitive(current > 0);
        self.next.set_sensitive(current + 1 < total);
        self.root.set_visible(total > 1);
    }

    pub fn refresh_labels(&self) {
        for (button, text) in [
            (
                &self.previous,
                tr("Página anterior", "Previous page", "Página anterior"),
            ),
            (
                &self.next,
                tr("Página siguiente", "Next page", "Próxima página"),
            ),
        ] {
            button.set_tooltip_text(Some(text));
            button.update_property(&[gtk4::accessible::Property::Label(text)]);
        }
    }
}

/// The first page, the last one and those around the current one, always as
/// many, so the numbers do not move under the pointer.
fn numbers(current: u32, total: u32) -> Vec<Option<u32>> {
    let slots = SLOTS as u32;
    if total <= slots {
        return (0..total).map(Some).collect();
    }
    let last = total - 1;
    let run = slots - 2;
    if current < run - 1 {
        (0..run).map(Some).chain([None, Some(last)]).collect()
    } else if current > last - (run - 1) {
        [Some(0), None]
            .into_iter()
            .chain((total - run..total).map(Some))
            .collect()
    } else {
        let around = (current - 1..=current + 1).map(Some);
        [Some(0), None]
            .into_iter()
            .chain(around)
            .chain([None, Some(last)])
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(current: u32, total: u32) -> String {
        numbers(current, total)
            .into_iter()
            .map(|page| page.map_or("…".to_string(), |page| (page + 1).to_string()))
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn numbers_surround_the_current_page() {
        assert_eq!(text(0, 0), "");
        assert_eq!(text(1, 3), "1 2 3");
        assert_eq!(text(6, 7), "1 2 3 4 5 6 7");
        assert_eq!(text(0, 13), "1 2 3 4 5 … 13");
        assert_eq!(text(3, 13), "1 2 3 4 5 … 13");
        assert_eq!(text(4, 13), "1 … 4 5 6 … 13");
        assert_eq!(text(8, 13), "1 … 8 9 10 … 13");
        assert_eq!(text(9, 13), "1 … 9 10 11 12 13");
        assert_eq!(text(12, 13), "1 … 9 10 11 12 13");
    }

    #[test]
    fn the_current_page_is_always_there() {
        for total in 1..40 {
            for current in 0..total {
                let numbers = numbers(current, total);
                assert!(numbers.contains(&Some(current)));
                assert_eq!(numbers.len(), (total as usize).min(SLOTS));
            }
        }
    }
}
