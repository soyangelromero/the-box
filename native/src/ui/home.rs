//! Home: the games and consoles at hand in one row, and the selected one
//! filling the window behind it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{gdk, glib, pango, Align, Box as GtkBox, Button, Label, Orientation};

use super::art::{Backdrop, ConsoleModel, Icon, Scene};
use super::icons;
use super::library::title_initials;
use super::remote::{self, ConsolePowerKind};
use super::shelf::{Shelf, Tile, TileArt};
use crate::i18n::tr;
use crate::recents::Recent;
use crate::types::{ArtworkKind, CloudTitle, ConsoleInfo, StreamKind};
use crate::xbox_api::TitleDetails;

const MAX_ITEMS: usize = 13;
const LOADING_TILES: usize = 9;
/// Moving quickly along the row must not download every game on the way.
const SETTLE_MS: u64 = 160;
/// A game without its description asks again a few times, then gives up.
const DETAILS_RETRIES: u32 = 5;
const DETAILS_RETRY_MS: u64 = 3000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeItem {
    Game(CloudTitle),
    Console(ConsoleInfo),
    Library,
}

impl HomeItem {
    fn key(&self) -> String {
        match self {
            Self::Game(title) => format!("game:{}", title.title_id),
            Self::Console(console) => format!("console:{}", console.server_id),
            Self::Library => "library".to_string(),
        }
    }
}

/// Chooses what to show: the opened game, then what was played last, then the
/// consoles and finally games the account can start.
pub fn home_items(
    pinned: Option<&CloudTitle>,
    recents: &[Recent],
    titles: &[CloudTitle],
    consoles: &[ConsoleInfo],
) -> Vec<HomeItem> {
    let recent_items = recents.iter().filter_map(|recent| match recent.kind {
        StreamKind::Cloud => titles
            .iter()
            .find(|title| title.title_id == recent.id)
            .map(|title| HomeItem::Game(title.clone())),
        StreamKind::Home => consoles
            .iter()
            .find(|console| console.server_id == recent.id)
            .map(|console| HomeItem::Console(console.clone())),
    });
    let playable = titles.iter().filter(|title| title.has_entitlement);
    let mut seen = HashSet::new();
    let mut items: Vec<HomeItem> = pinned
        .map(|title| HomeItem::Game(title.clone()))
        .into_iter()
        .chain(recent_items)
        .chain(consoles.iter().cloned().map(HomeItem::Console))
        .chain(playable.cloned().map(HomeItem::Game))
        .filter(|item| seen.insert(item.key()))
        .take(MAX_ITEMS)
        .collect();
    if !titles.is_empty() {
        items.push(HomeItem::Library);
    }
    items
}

/// Square art for a tile, or the poster when the catalog has nothing better.
fn tile_url(title: &CloudTitle) -> Option<String> {
    let clean = |url: &Option<String>| {
        url.as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_string)
    };
    if title.artwork_kind == ArtworkKind::Tile {
        clean(&title.box_art_url)
    } else {
        clean(&title.alternate_art_url).or_else(|| clean(&title.box_art_url))
    }
}

fn tile_for(item: &HomeItem) -> Tile {
    let (name, art) = match item {
        HomeItem::Game(title) => (
            title.name.clone(),
            TileArt::Game {
                url: tile_url(title),
                initials: title_initials(&title.name),
            },
        ),
        HomeItem::Console(console) => (
            remote::display_console_name(console),
            TileArt::Console(
                ConsoleModel::from_type(&console.console_type),
                remote::classify_power_state(&console.power_state) == ConsolePowerKind::On,
            ),
        ),
        HomeItem::Library => (library_title().to_string(), TileArt::Library),
    };
    Tile {
        key: item.key(),
        name,
        art,
    }
}

fn join_meta(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("  ·  ")
}

pub fn console_scene(console: &ConsoleInfo) -> Scene {
    Scene::Console(
        ConsoleModel::from_type(&console.console_type),
        remote::classify_power_state(&console.power_state) == ConsolePowerKind::On,
    )
}

pub struct HomeCallbacks {
    pub play: Box<dyn Fn(CloudTitle)>,
    pub connect: Box<dyn Fn(ConsoleInfo)>,
    pub library: Box<dyn Fn()>,
    pub reload: Box<dyn Fn()>,
    /// Address, fallback address and priority.
    pub image: Box<dyn Fn(String, Option<String>, u8)>,
    pub details: Box<dyn Fn(String)>,
}

struct HomeInner {
    root: GtkBox,
    backdrop: Backdrop,
    shelf: Shelf,
    title: Label,
    meta: Label,
    text: Label,
    action: Button,
    action_icon: Icon,
    action_label: Label,
    note: Label,
    callbacks: HomeCallbacks,

    titles: RefCell<Rc<Vec<CloudTitle>>>,
    consoles: RefCell<Vec<ConsoleInfo>>,
    recents: RefCell<Vec<Recent>>,
    pinned: RefCell<Option<CloudTitle>>,
    items: RefCell<Vec<HomeItem>>,
    details: RefCell<HashMap<String, TitleDetails>>,
    details_pending: RefCell<HashSet<String>>,
    /// Failed requests in a row, so a start without network recovers.
    details_failures: Cell<u32>,
    hero: RefCell<Option<(String, gdk::Texture)>>,
    loading: Cell<bool>,
    problem: RefCell<Option<(String, String)>>,
    /// The page owns the backdrop only while it is on screen.
    active: Cell<bool>,
    touched: Cell<bool>,
    settle: RefCell<Option<glib::SourceId>>,
}

impl HomeInner {
    fn current(&self) -> Option<HomeItem> {
        self.items.borrow().get(self.shelf.selected()).cloned()
    }

    fn rebuild(self: &Rc<Self>) {
        let items = home_items(
            self.pinned.borrow().as_ref(),
            &self.recents.borrow(),
            &self.titles.borrow(),
            &self.consoles.borrow(),
        );
        if *self.items.borrow() == items && !items.is_empty() {
            self.request_tiles();
            self.render();
            return;
        }
        let keep = self
            .touched
            .get()
            .then(|| self.current().map(|item| item.key()))
            .flatten();
        let selected = keep
            .and_then(|key| items.iter().position(|item| item.key() == key))
            .unwrap_or(0);
        let tiles: Vec<Tile> = if items.is_empty() && self.loading.get() {
            let blank = |index: usize| Tile {
                key: index.to_string(),
                name: String::new(),
                art: TileArt::Game {
                    url: None,
                    initials: String::new(),
                },
            };
            (0..LOADING_TILES).map(blank).collect()
        } else {
            items.iter().map(tile_for).collect()
        };
        self.shelf.set_visible(!tiles.is_empty());
        let first_items = !items.is_empty() && !self.shelf.can_focus();
        self.shelf.set_can_focus(!items.is_empty());
        self.items.replace(items);
        self.shelf.set_tiles(tiles, selected);
        if first_items && self.active.get() {
            // The arrows work as soon as there is something to choose.
            let _ = self.shelf.grab_focus();
        }
        self.request_tiles();
        self.render();
        self.schedule_art();
    }

    fn request_tiles(&self) {
        for url in self.shelf.missing_urls() {
            (self.callbacks.image)(url, None, 2);
        }
    }

    fn render(&self) {
        let Some(item) = self.current() else {
            self.render_without_items();
            return;
        };
        let mut note = "";
        let mut icon = Some(icons::PLAY);
        let (title, meta, text, action) = match &item {
            HomeItem::Game(title) => {
                let details = self.details.borrow();
                let details = details.get(&title.product_id);
                if !title.has_entitlement {
                    note = tr(
                        "No está incluido en tu cuenta",
                        "Not included in your account",
                        "Não está incluído na sua conta",
                    );
                }
                (
                    title.name.clone(),
                    details.map_or_else(String::new, |details| {
                        join_meta(&[&details.studio, &details.category])
                    }),
                    details.map_or_else(String::new, |details| details.description.clone()),
                    tr("Jugar", "Play", "Jogar"),
                )
            }
            HomeItem::Console(console) => {
                let state = remote::classify_power_state(&console.power_state);
                if state == ConsolePowerKind::Off {
                    icon = Some(icons::REFRESH);
                }
                (
                    remote::display_console_name(console),
                    join_meta(&[
                        &remote::prettify_console_type(&console.console_type),
                        remote::power_state_label(state),
                    ]),
                    remote::console_sentence(console).to_string(),
                    remote::console_action_label(state),
                )
            }
            HomeItem::Library => {
                icon = None;
                (
                    library_title().to_string(),
                    format_game_count(self.titles.borrow().len()),
                    String::new(),
                    tr("Abrir biblioteca", "Open library", "Abrir biblioteca"),
                )
            }
        };
        self.title.set_text(&title);
        self.show_info(&meta, &text, note);
        self.show_action(Some(action), icon);
    }

    fn render_without_items(&self) {
        if self.loading.get() {
            self.title.set_text("");
            let text = tr(
                "Trayendo tus juegos…",
                "Getting your games…",
                "Buscando seus jogos…",
            );
            self.show_info(text, "", "");
            self.show_action(None, None);
            return;
        }
        let (title, text) = self.problem.borrow().clone().unwrap_or_else(|| {
            (
                tr(
                    "Aquí todavía no hay nada",
                    "Nothing here yet",
                    "Ainda não há nada aqui",
                )
                .to_string(),
                tr(
                    "Cuando tu cuenta tenga juegos en la nube o una consola con las funciones remotas activadas, aparecerán en esta pantalla.",
                    "Once your account has cloud games or a console with remote features on, they will show up on this screen.",
                    "Quando sua conta tiver jogos na nuvem ou um console com os recursos remotos ativados, eles aparecerão nesta tela.",
                )
                .to_string(),
            )
        });
        self.title.set_text(&title);
        self.show_info("", &text, "");
        self.show_action(Some(retry_label()), Some(icons::REFRESH));
    }

    fn show_info(&self, meta: &str, text: &str, note: &str) {
        for (label, value) in [(&self.meta, meta), (&self.text, text), (&self.note, note)] {
            label.set_text(value);
            label.set_visible(!value.is_empty());
        }
    }

    fn show_action(&self, label: Option<&str>, icon: Option<&str>) {
        self.action.set_visible(label.is_some());
        self.action_label.set_text(label.unwrap_or_default());
        self.action_icon.set_visible(icon.is_some());
        if let Some(icon) = icon {
            self.action_icon.set_path(icon);
        }
    }

    fn cancel_settle(&self) {
        if let Some(id) = self.settle.borrow_mut().take() {
            id.remove();
        }
    }

    fn schedule_art(self: &Rc<Self>) {
        self.schedule_art_in(SETTLE_MS);
    }

    fn schedule_art_in(self: &Rc<Self>, delay: u64) {
        self.cancel_settle();
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(delay), move || {
            if let Some(inner) = weak.upgrade() {
                inner.settle.borrow_mut().take();
                inner.load_art();
            }
        });
        self.settle.replace(Some(id));
    }

    /// Brings in the artwork of the selected item, using what is cached first.
    fn load_art(&self) {
        if !self.active.get() {
            return;
        }
        match self.current() {
            Some(HomeItem::Game(title)) => {
                let details = self.details.borrow().get(&title.product_id).cloned();
                match details {
                    Some(details) => self.load_hero(details.hero_url),
                    None if title.product_id.is_empty() => self.backdrop.set_scene(Scene::Plain),
                    None => {
                        let id = title.product_id;
                        if self.details_pending.borrow_mut().insert(id.clone()) {
                            (self.callbacks.details)(id);
                        }
                    }
                }
            }
            Some(HomeItem::Console(console)) => self.backdrop.set_scene(console_scene(&console)),
            Some(HomeItem::Library) | None => self.backdrop.set_scene(Scene::Plain),
        }
    }

    fn load_hero(&self, url: Option<String>) {
        let Some(url) = url else {
            self.backdrop.set_scene(Scene::Plain);
            return;
        };
        let cached = self
            .hero
            .borrow()
            .as_ref()
            .filter(|(known, _)| *known == url)
            .map(|(_, texture)| texture.clone());
        match cached {
            Some(texture) => self.backdrop.set_scene(Scene::Art(texture)),
            None => (self.callbacks.image)(url, None, 3),
        }
    }

    fn wanted_hero(&self) -> Option<String> {
        match self.current()? {
            HomeItem::Game(title) => self
                .details
                .borrow()
                .get(&title.product_id)?
                .hero_url
                .clone(),
            _ => None,
        }
    }

    fn activate(&self) {
        match self.current() {
            Some(HomeItem::Game(title)) => (self.callbacks.play)(title),
            Some(HomeItem::Console(console)) => {
                if remote::classify_power_state(&console.power_state) == ConsolePowerKind::Off {
                    (self.callbacks.reload)();
                } else {
                    (self.callbacks.connect)(console);
                }
            }
            Some(HomeItem::Library) => (self.callbacks.library)(),
            None => (self.callbacks.reload)(),
        }
    }
}

fn library_title() -> &'static str {
    tr(
        "Toda la biblioteca",
        "Your whole library",
        "Toda a biblioteca",
    )
}

fn retry_label() -> &'static str {
    tr("Reintentar", "Try again", "Tentar novamente")
}

pub fn format_game_count(count: usize) -> String {
    if count == 1 {
        tr("1 juego", "1 game", "1 jogo").to_string()
    } else {
        format!("{} {}", count, tr("juegos", "games", "jogos"))
    }
}

/// Text block shared by Home and the connection screen.
pub fn hero_label(class: &str, lines: i32, max_chars: i32) -> Label {
    let label = Label::new(None);
    label.add_css_class(class);
    label.set_xalign(0.0);
    label.set_halign(Align::Start);
    label.set_wrap(true);
    label.set_wrap_mode(pango::WrapMode::WordChar);
    label.set_lines(lines);
    label.set_ellipsize(pango::EllipsizeMode::End);
    label.set_max_width_chars(max_chars);
    label
}

pub struct HomeView {
    inner: Rc<HomeInner>,
}

impl HomeView {
    pub fn new(backdrop: Backdrop, callbacks: HomeCallbacks) -> Self {
        let root = GtkBox::new(Orientation::Vertical, 0);
        root.add_css_class("home");
        root.set_hexpand(true);
        root.set_vexpand(true);

        let shelf = Shelf::default();
        shelf.set_hexpand(true);
        shelf.set_valign(Align::Start);
        root.append(&shelf);

        let info = GtkBox::new(Orientation::Vertical, 0);
        info.add_css_class("hero");
        info.set_vexpand(true);
        info.set_valign(Align::End);
        info.set_halign(Align::Start);
        let title = hero_label("hero-title", 2, 26);
        let meta = hero_label("hero-meta", 1, 70);
        let text = hero_label("hero-text", 2, 68);
        info.append(&title);
        info.append(&meta);
        info.append(&text);

        let action_icon = Icon::new(icons::PLAY, 18);
        let action_label = Label::new(None);
        let content = GtkBox::new(Orientation::Horizontal, 10);
        content.set_halign(Align::Center);
        content.append(&action_icon);
        content.append(&action_label);
        let action = Button::new();
        action.add_css_class("primary");
        action.add_css_class("hero-action");
        action.set_child(Some(&content));
        let note = Label::new(None);
        note.add_css_class("hero-note");
        let actions = GtkBox::new(Orientation::Horizontal, 16);
        actions.add_css_class("hero-actions");
        actions.append(&action);
        actions.append(&note);
        info.append(&actions);
        root.append(&info);

        let inner = Rc::new(HomeInner {
            root,
            backdrop,
            shelf,
            title,
            meta,
            text,
            action,
            action_icon,
            action_label,
            note,
            callbacks,
            titles: RefCell::default(),
            consoles: RefCell::default(),
            recents: RefCell::default(),
            pinned: RefCell::default(),
            items: RefCell::default(),
            details: RefCell::default(),
            details_pending: RefCell::default(),
            details_failures: Cell::new(0),
            hero: RefCell::default(),
            loading: Cell::new(false),
            problem: RefCell::default(),
            active: Cell::new(false),
            touched: Cell::new(false),
            settle: RefCell::default(),
        });
        let with = |inner: &Rc<HomeInner>| -> Weak<HomeInner> { Rc::downgrade(inner) };
        let weak = with(&inner);
        inner.shelf.connect_select(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.touched.set(true);
                inner.render();
                inner.schedule_art();
            }
        });
        let weak = with(&inner);
        inner.shelf.connect_activate(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.activate();
            }
        });
        let weak = with(&inner);
        inner.action.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.activate();
            }
        });
        inner.rebuild();
        Self { inner }
    }

    pub fn root(&self) -> &GtkBox {
        &self.inner.root
    }

    pub fn set_titles(&self, titles: Rc<Vec<CloudTitle>>) {
        self.inner.titles.replace(titles);
        self.inner.rebuild();
    }

    pub fn set_consoles(&self, consoles: Vec<ConsoleInfo>) {
        self.inner.consoles.replace(consoles);
        self.inner.rebuild();
    }

    pub fn set_recents(&self, recents: Vec<Recent>) {
        self.inner.recents.replace(recents);
        // What was just played comes first the next time Home shows.
        self.inner.touched.set(false);
        self.inner.pinned.replace(None);
        self.inner.rebuild();
    }

    pub fn set_loading(&self, loading: bool) {
        if self.inner.loading.replace(loading) != loading {
            self.inner.rebuild();
        }
    }

    /// Title and explanation shown when there is nothing to play.
    pub fn set_problem(&self, problem: Option<(String, String)>) {
        self.inner.problem.replace(problem);
        self.inner.render();
    }

    /// Opens one game of the library, placing it first in the row.
    pub fn open_title(&self, title: CloudTitle) {
        let inner = &self.inner;
        let key = HomeItem::Game(title.clone()).key();
        let position = |inner: &HomeInner| {
            inner
                .items
                .borrow()
                .iter()
                .position(|item| item.key() == key)
        };
        if position(inner).is_none() {
            inner.pinned.replace(Some(title));
            inner.touched.set(false);
            inner.rebuild();
        }
        if let Some(index) = position(inner) {
            inner.shelf.select(index);
        }
        inner.touched.set(true);
        inner.render();
    }

    /// Takes or gives back the backdrop as the page comes and goes.
    pub fn set_active(&self, active: bool) {
        let inner = &self.inner;
        inner.active.set(active);
        if active {
            inner.request_tiles();
            inner.load_art();
        } else {
            inner.cancel_settle();
        }
    }

    #[cfg(feature = "preview")]
    pub fn select_for_preview(&self, index: usize) {
        self.inner.shelf.select(index);
    }

    pub fn focus_action(&self) {
        let _ = self.inner.action.grab_focus();
    }

    pub fn focus_start(&self) -> bool {
        self.inner.shelf.grab_focus()
    }

    pub fn set_details(&self, product_id: &str, details: Option<TitleDetails>) {
        let inner = &self.inner;
        inner.details_pending.borrow_mut().remove(product_id);
        let failed = details.is_none();
        inner
            .details
            .borrow_mut()
            .insert(product_id.to_string(), details.unwrap_or_default());
        let selected = matches!(
            inner.current(),
            Some(HomeItem::Game(title)) if title.product_id == product_id
        );
        if selected {
            inner.render();
            inner.load_art();
        }
        if failed {
            inner.details.borrow_mut().remove(product_id);
            let failures = inner.details_failures.get() + 1;
            inner.details_failures.set(failures);
            if selected && failures <= DETAILS_RETRIES {
                inner.schedule_art_in(DETAILS_RETRY_MS);
            }
        } else {
            inner.details_failures.set(0);
        }
    }

    pub fn set_image(&self, url: &str, texture: &gdk::Texture) {
        let inner = &self.inner;
        inner.shelf.set_texture(url, texture);
        if inner.wanted_hero().as_deref() == Some(url) {
            inner.hero.replace(Some((url.to_string(), texture.clone())));
            if inner.active.get() {
                inner.backdrop.set_scene(Scene::Art(texture.clone()));
            }
        }
    }

    /// Without its artwork a game must not keep the previous one behind it.
    pub fn set_image_failed(&self, url: &str) {
        let inner = &self.inner;
        if inner.active.get() && inner.wanted_hero().as_deref() == Some(url) {
            inner.backdrop.set_scene(Scene::Plain);
        }
    }

    /// Frees every texture while a game is running.
    pub fn release_images(&self) {
        self.inner.hero.replace(None);
        self.inner.shelf.clear_textures();
    }

    pub fn reset(&self) {
        let inner = &self.inner;
        inner.titles.replace(Rc::default());
        inner.consoles.borrow_mut().clear();
        inner.recents.borrow_mut().clear();
        inner.pinned.replace(None);
        inner.details.borrow_mut().clear();
        inner.details_pending.borrow_mut().clear();
        inner.problem.replace(None);
        inner.touched.set(false);
        self.release_images();
        inner.rebuild();
    }

    pub fn refresh_labels(&self) {
        let inner = &self.inner;
        let tiles: Vec<Tile> = inner.items.borrow().iter().map(tile_for).collect();
        if !tiles.is_empty() {
            inner.shelf.set_tiles(tiles, inner.shelf.selected());
        }
        inner.render();
    }

    /// Descriptions come in the site language, so changing it drops them.
    pub fn forget_details(&self) {
        self.inner.details.borrow_mut().clear();
    }
}

impl Drop for HomeView {
    fn drop(&mut self) {
        self.inner.cancel_settle();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn title(id: &str, has_entitlement: bool) -> CloudTitle {
        CloudTitle {
            title_id: id.to_string(),
            product_id: id.to_string(),
            name: id.to_string(),
            box_art_url: Some("poster".to_string()),
            artwork_kind: ArtworkKind::Poster,
            alternate_art_url: None,
            has_entitlement,
            game_pass: None,
        }
    }

    fn console(id: &str) -> ConsoleInfo {
        ConsoleInfo {
            device_name: id.to_string(),
            server_id: id.to_string(),
            power_state: "On".to_string(),
            console_type: "XboxSeriesS".to_string(),
            play_path: String::new(),
            out_of_home_warning: false,
            wireless_warning: false,
            is_dev_kit: false,
        }
    }

    fn keys(items: &[HomeItem]) -> Vec<String> {
        items.iter().map(HomeItem::key).collect()
    }

    #[test]
    fn recents_come_first_and_nothing_repeats() {
        let titles = [title("a", true), title("b", false), title("c", true)];
        let consoles = [console("one"), console("two")];
        let recent = |kind, id: &str| Recent {
            kind,
            id: id.to_string(),
        };
        let recents = [
            recent(StreamKind::Home, "two"),
            recent(StreamKind::Cloud, "c"),
            recent(StreamKind::Cloud, "gone"),
        ];
        assert_eq!(
            keys(&home_items(None, &recents, &titles, &consoles)),
            ["console:two", "game:c", "console:one", "game:a", "library"]
        );
        // An opened game shows even when the account does not include it.
        let opened = home_items(Some(&titles[1]), &recents, &titles, &consoles);
        assert_eq!(keys(&opened)[..2], ["game:b", "console:two"]);
    }

    #[test]
    fn the_row_is_bounded_and_empty_without_content() {
        assert!(home_items(None, &[], &[], &[]).is_empty());
        let titles: Vec<_> = (0..40)
            .map(|index| title(&index.to_string(), true))
            .collect();
        let items = home_items(None, &[], &titles, &[]);
        assert_eq!(items.len(), MAX_ITEMS + 1);
        assert_eq!(items.last(), Some(&HomeItem::Library));
        assert_eq!(home_items(None, &[], &[], &[console("x")]).len(), 1);
    }

    #[test]
    fn tiles_use_square_art_when_there_is_any() {
        let mut game = title("a", true);
        assert_eq!(tile_url(&game).as_deref(), Some("poster"));
        game.alternate_art_url = Some("square".to_string());
        assert_eq!(tile_url(&game).as_deref(), Some("square"));
        game.artwork_kind = ArtworkKind::Tile;
        assert_eq!(tile_url(&game).as_deref(), Some("poster"));
        assert_eq!(join_meta(&["Studio", " ", "Racing"]), "Studio  ·  Racing");
    }
}
