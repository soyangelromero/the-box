//! The box that takes a text for the game from the keyboard of the computer.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gtk4::prelude::*;
use gtk4::{glib, Align, Box as GtkBox, Button, Entry, Label, Orientation};

use crate::i18n::tr;
use crate::speech::{self, ModelState};
use crate::types::TextRequest;

use super::art::Icon;
use super::dictation::{Dictation, DictationChoice, News, Phase, Problem};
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
    dictation: Rc<Dictation>,
    problem: Cell<Option<Problem>>,
    /// Asks for the model the dictation of The Box needs.
    on_download: Box<dyn Fn()>,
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
        self.dictation.phase()
    }

    /// The state of the model, if it is still needed to dictate.
    fn missing_model(&self) -> Option<ModelState> {
        let state = self.dictation.is_own().then(speech::model_state)?;
        (state != ModelState::Ready).then_some(state)
    }

    fn render_dictation(&self) {
        let phase = self.phase();
        let missing = self.missing_model();
        self.dictate_label.set_label(&match (phase, missing) {
            (Phase::Idle, Some(ModelState::Downloading(percent))) => {
                let text = tr("Descargando…", "Downloading…", "Baixando…");
                format!("{text} {percent}\u{a0}%")
            }
            (Phase::Idle, Some(_)) => {
                let text = tr("Descargar dictado", "Download dictation", "Baixar ditado");
                format!("{text} ({}\u{a0}MB)", speech::DOWNLOAD_MB)
            }
            (Phase::Idle, None) => tr("Dictar", "Dictate", "Ditar").to_string(),
            (Phase::Opening, _) => tr("Abriendo…", "Opening…", "Abrindo…").to_string(),
            (Phase::Listening, _) => tr("Terminar", "Finish", "Terminar").to_string(),
            (Phase::Writing, _) => tr("Escribiendo…", "Writing…", "Escrevendo…").to_string(),
        });
        if phase == Phase::Listening {
            self.dictate_button.add_css_class("listening");
        } else {
            self.dictate_button.remove_css_class("listening");
        }
        let busy = matches!(phase, Phase::Opening | Phase::Writing)
            || matches!(missing, Some(ModelState::Downloading(_)));
        self.dictate_button.set_sensitive(!busy);
        self.send_button.set_sensitive(phase == Phase::Idle);
    }

    fn dictate(&self) {
        // The text goes to whatever has the focus.
        self.entry.grab_focus_without_selecting();
        self.problem.set(None);
        self.render();
        if self.missing_model().is_some() {
            (self.on_download)();
        } else {
            self.dictation.toggle();
        }
    }

    /// Writes what was said where the cursor is, apart from the word before.
    fn write(&self, said: &str) {
        self.entry.delete_selection();
        let mut position = self.entry.position();
        let before = self.entry.chars(0, position);
        let mut text = said.to_string();
        if !before.is_empty() && !before.ends_with(char::is_whitespace) {
            text.insert(0, ' ');
        }
        self.entry.insert_text(&text, &mut position);
        self.entry.set_position(position);
    }

    fn hear(&self, news: News) {
        match news {
            News::Phase => {}
            News::Failed(problem) => self.problem.set(Some(problem)),
            News::Text(text) => self.write(&text),
        }
        self.render();
        self.render_dictation();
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
        let detail = if let Some(problem) = self.problem.get() {
            problem.text()
        } else if self.missing_model() == Some(ModelState::Failed) {
            tr(
                "No se pudo descargar el dictado. Revisa tu conexión y prueba otra vez.",
                "The dictation could not be downloaded. Check your connection and try again.",
                "Não foi possível baixar o ditado. Verifique sua conexão e tente de novo.",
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
    /// `on_download` has to get the model of the dictation.
    pub fn new(on_answer: Rc<dyn Fn(Option<String>)>, on_download: impl Fn() + 'static) -> Self {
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
                move |news| {
                    if let Some(inner) = weak.upgrade() {
                        inner.hear(news);
                    }
                }
            }),
            problem: Cell::new(None),
            on_download: Box::new(on_download),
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
                        Phase::Opening | Phase::Writing => return,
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

    pub fn open(&self, request: TextRequest, dictation: DictationChoice) {
        let inner = &self.inner;
        let text = fitting(&request.text, request.max_length).to_string();
        let max = i32::try_from(request.max_length).unwrap_or(0);
        inner.entry.set_max_length(max);
        inner.request.replace(Some(request));
        inner.visible.set(true);
        inner.entry.set_text(&text);
        inner.problem.set(None);
        inner.dictation.follow(dictation);
        inner.render();
        inner.render_dictation();
        inner.root.set_visible(true);
        inner.entry.grab_focus_without_selecting();
        inner.entry.set_position(-1);
    }

    /// Hides the box and returns the id of the question it was answering.
    pub fn close(&self) -> Option<String> {
        self.inner.visible.set(false);
        self.inner.dictation.unfollow();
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
        let dictation = &self.inner.dictation;
        if !dictation.takes_escape() {
            return false;
        }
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

    /// The model of the dictation changed.
    pub fn refresh_dictation(&self) {
        self.inner.render();
        self.inner.render_dictation();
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
