//! The box that takes a text for the game from the keyboard of the computer.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gtk4::prelude::*;
use gtk4::{glib, Align, Box as GtkBox, Button, Entry, Label, Orientation};

use crate::i18n::tr;
use crate::types::TextRequest;

use super::art::Icon;
use super::dictation::{Dictation, Phase};
use super::icons;

struct TextBoxInner {
    root: GtkBox,
    title: Label,
    detail: Label,
    entry: Entry,
    dictate_button: Button,
    dictate_label: Label,
    /// The button of the controller that dictates, while it is in use.
    dictate_pad: Label,
    dictation: Option<Rc<Dictation>>,
    dictation_failed: Cell<bool>,
    counter: Label,
    cancel_button: Button,
    send_button: Button,
    /// The question of the game being answered.
    request: RefCell<Option<TextRequest>>,
    visible: Cell<bool>,
}

pub struct TextBox {
    inner: Rc<TextBoxInner>,
}

/// Length as Xbox counts it.
fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// What fits of `text`, never splitting a character. Zero is no limit.
fn fitting(text: &str, max: usize) -> &str {
    if max == 0 {
        return text;
    }
    let mut used = 0;
    let end = text
        .char_indices()
        .find(|(_, symbol)| {
            used += symbol.len_utf16();
            used > max
        })
        .map_or(text.len(), |(index, _)| index);
    &text[..end]
}

impl TextBoxInner {
    fn phase(&self) -> Phase {
        let dictation = self.dictation.as_ref();
        dictation.map_or(Phase::Idle, |dictation| dictation.phase())
    }

    fn render_dictation(&self) {
        let phase = self.phase();
        self.dictate_label.set_label(match phase {
            Phase::Idle => tr("Dictar", "Dictate", "Ditar"),
            Phase::Listening => tr("Terminar", "Finish", "Terminar"),
            Phase::Writing => tr("Escribiendo…", "Writing…", "Escrevendo…"),
        });
        if phase == Phase::Listening {
            self.dictate_button.add_css_class("listening");
        } else {
            self.dictate_button.remove_css_class("listening");
        }
        self.dictate_button.set_sensitive(phase != Phase::Writing);
        self.send_button.set_sensitive(phase == Phase::Idle);
    }

    fn dictate(&self) {
        // The text goes to whatever has the focus.
        self.entry.grab_focus_without_selecting();
        if let Some(dictation) = &self.dictation {
            self.dictation_failed.set(false);
            self.render();
            dictation.toggle();
        }
    }

    fn fitting_text(&self) -> String {
        let request = self.request.borrow();
        let max = request.as_ref().map_or(0, |request| request.max_length);
        fitting(&self.entry.text(), max).to_string()
    }

    /// The entry limits characters, but Xbox counts an emoji as two.
    fn cut(&self) {
        let fits = self.fitting_text();
        if fits.len() < self.entry.text().len() {
            self.entry.delete_text(fits.chars().count() as i32, -1);
        }
    }

    fn render(&self) {
        let request = self.request.borrow();
        let Some(request) = request.as_ref() else {
            return;
        };
        let titles = [&request.title, &request.description];
        let mut titles = titles.into_iter().filter(|text| !text.is_empty());
        let title = titles.next().map_or(
            tr(
                "El juego te pide un texto",
                "The game asks you for a text",
                "O jogo pede um texto",
            ),
            String::as_str,
        );
        self.title.set_label(title);
        let detail = if self.dictation_failed.get() {
            tr(
                "Superwhisper no pudo empezar a dictar.",
                "Superwhisper could not start dictating.",
                "O Superwhisper não conseguiu começar a ditar.",
            )
        } else {
            titles.next().map_or("", String::as_str)
        };
        self.detail.set_label(detail);
        self.detail.set_visible(!detail.is_empty());
        let counter = match request.max_length {
            0 => String::new(),
            max => format!("{}/{max}", length(&self.entry.text())),
        };
        self.counter.set_label(&counter);
    }
}

impl TextBox {
    /// `on_answer` gets the text to send, or nothing if the player gave up.
    pub fn new(on_answer: Rc<dyn Fn(Option<String>)>) -> Self {
        let root = GtkBox::new(Orientation::Vertical, 0);
        root.add_css_class("text-scrim");
        root.set_visible(false);

        let sheet = GtkBox::new(Orientation::Vertical, 12);
        sheet.add_css_class("sheet");
        sheet.add_css_class("text-box");
        sheet.set_halign(Align::Center);
        sheet.set_valign(Align::Center);
        sheet.set_vexpand(true);

        let label = |class: &str| {
            let label = Label::new(None);
            label.add_css_class(class);
            label.set_xalign(0.0);
            label.set_wrap(true);
            label.set_max_width_chars(48);
            label
        };
        let title = label("text-box-title");
        let detail = label("settings-value");
        let entry = Entry::new();
        let counter = label("settings-value");
        counter.set_hexpand(true);

        let cancel_button = Button::new();
        cancel_button.add_css_class("secondary");
        let send_button = Button::new();
        send_button.add_css_class("primary");
        let footer = GtkBox::new(Orientation::Horizontal, 10);
        let dictate_label = Label::new(None);
        let dictate_pad = Label::new(Some("Y"));
        dictate_pad.add_css_class("pad-y");
        dictate_pad.set_visible(false);
        let dictate_content = GtkBox::new(Orientation::Horizontal, 8);
        dictate_content.append(&Icon::new(icons::MIC, 18));
        dictate_content.append(&dictate_label);
        dictate_content.append(&dictate_pad);
        let dictate_button = Button::new();
        dictate_button.add_css_class("secondary");
        dictate_button.set_child(Some(&dictate_content));
        dictate_button.set_focus_on_click(false);
        footer.append(&dictate_button);
        footer.append(&counter);
        footer.append(&cancel_button);
        footer.append(&send_button);

        sheet.append(&title);
        sheet.append(&detail);
        sheet.append(&entry);
        sheet.append(&footer);
        root.append(&sheet);

        let inner = Rc::new_cyclic(|weak: &Weak<TextBoxInner>| TextBoxInner {
            dictation: Dictation::new({
                let weak = weak.clone();
                move |_, failed| {
                    if let Some(inner) = weak.upgrade() {
                        inner.dictation_failed.set(failed);
                        inner.render();
                        inner.render_dictation();
                    }
                }
            }),
            dictation_failed: Cell::new(false),
            dictate_button,
            dictate_label,
            dictate_pad,
            root,
            title,
            detail,
            entry,
            counter,
            cancel_button,
            send_button,
            request: RefCell::new(None),
            visible: Cell::new(false),
        });
        {
            let weak = Rc::downgrade(&inner);
            inner.entry.connect_changed(move |entry| {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                inner.render();
                if inner.fitting_text().len() < entry.text().len() {
                    // GTK does not let a text change while it is changing.
                    let weak = weak.clone();
                    // An idle of the usual priority would wait for the video.
                    glib::idle_add_local_full(glib::Priority::DEFAULT, move || {
                        if let Some(inner) = weak.upgrade() {
                            inner.cut();
                        }
                        glib::ControlFlow::Break
                    });
                }
            });
        }
        let send = {
            let weak = Rc::downgrade(&inner);
            let on_answer = Rc::clone(&on_answer);
            move || {
                if let Some(inner) = weak.upgrade() {
                    match inner.phase() {
                        Phase::Idle => {}
                        // Sending now would leave out what was just said.
                        Phase::Listening => return inner.dictate(),
                        Phase::Writing => return,
                    }
                    // Dictation and pasting may bring several lines.
                    let text = inner.fitting_text().replace(['\r', '\n'], " ");
                    on_answer(Some(text));
                }
            }
        };
        {
            let send = send.clone();
            inner.entry.connect_activate(move |_| send());
        }
        inner.send_button.connect_clicked(move |_| send());
        inner.dictate_button.set_visible(inner.dictation.is_some());
        {
            let weak = Rc::downgrade(&inner);
            inner.dictate_button.connect_clicked(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.dictate();
                }
            });
        }
        inner
            .cancel_button
            .connect_clicked(move |_| on_answer(None));
        Self { inner }
    }

    pub fn root(&self) -> &GtkBox {
        &self.inner.root
    }

    pub fn is_open(&self) -> bool {
        self.inner.visible.get()
    }

    pub fn open(&self, request: TextRequest) {
        let inner = &self.inner;
        let text = fitting(&request.text, request.max_length).to_string();
        let max = i32::try_from(request.max_length).unwrap_or(0);
        inner.entry.set_max_length(max);
        inner.request.replace(Some(request));
        inner.visible.set(true);
        inner.entry.set_text(&text);
        inner.dictation_failed.set(false);
        if let Some(dictation) = &inner.dictation {
            dictation.follow();
        }
        inner.render();
        inner.render_dictation();
        inner.root.set_visible(true);
        inner.entry.grab_focus_without_selecting();
        inner.entry.set_position(-1);
    }

    /// Hides the box and returns the id of the question it was answering.
    pub fn close(&self) -> Option<String> {
        self.inner.visible.set(false);
        if let Some(dictation) = &self.inner.dictation {
            dictation.unfollow();
        }
        self.inner.root.set_visible(false);
        let request = self.inner.request.take();
        self.inner.entry.set_text("");
        request.map(|request| request.id)
    }

    pub fn is_about(&self, id: &str) -> bool {
        let request = self.inner.request.borrow();
        request.as_ref().is_some_and(|request| request.id == id)
    }

    /// Starts or finishes a dictation.
    pub fn dictate(&self) {
        self.inner.dictate();
    }

    /// Gives up the dictation under way, if any, instead of the whole box.
    pub fn cancel_dictation(&self) -> bool {
        let dictation = self.inner.dictation.as_ref();
        let Some(dictation) = dictation.filter(|dictation| dictation.takes_escape()) else {
            return false;
        };
        if dictation.phase() != Phase::Idle {
            dictation.cancel();
        }
        true
    }

    /// The controller accepts a text that is already written.
    pub fn accept_text(&self) -> bool {
        let written = !self.inner.entry.text().is_empty();
        if written || self.inner.phase() != Phase::Idle {
            self.inner.entry.emit_activate();
            return true;
        }
        false
    }

    pub fn set_pad_mode(&self, on: bool) {
        self.inner.dictate_pad.set_visible(on);
    }

    pub fn focus_text(&self) {
        self.inner.entry.grab_focus_without_selecting();
    }

    pub fn refresh_labels(&self) {
        self.inner
            .cancel_button
            .set_label(tr("Cancelar", "Cancel", "Cancelar"));
        self.inner
            .send_button
            .set_label(tr("Enviar", "Send", "Enviar"));
        self.inner.render_dictation();
        self.inner.render();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_cut_where_xbox_would_without_breaking_characters() {
        assert_eq!(fitting("hola", 0), "hola");
        assert_eq!(fitting("hola", 4), "hola");
        assert_eq!(fitting("hola", 2), "ho");
        assert_eq!(fitting("año", 2), "añ");
        // An emoji takes two of the places Xbox counts.
        assert_eq!(length("a🎮"), 3);
        assert_eq!(fitting("a🎮b", 2), "a");
        assert_eq!(fitting("a🎮b", 3), "a🎮");
    }
}
