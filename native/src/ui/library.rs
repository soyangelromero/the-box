//! Virtualized Cloud Gaming library.
//!
//! The catalog is rendered through a recycled `GtkGridView` backed by
//! `gio::ListStore` -> `FilterListModel` -> `SortListModel`. Cover textures are
//! kept in a bounded LRU cache and assigned to recycled cards through weak
//! list-item slots, so off-screen rows never retain a `GdkTexture`.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering as CmpOrdering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::{Rc, Weak};
use std::time::Duration;

use gtk4::gio::prelude::ListModelExt;
use gtk4::glib::prelude::ObjectType as _;
use gtk4::prelude::*;
use gtk4::{
    gdk, gio, glib, pango, Align, Box as GtkBox, Button, ContentFit, DropDown, FilterChange,
    FilterListModel, GridView, Label, ListItem, NoSelection, Orientation, Overlay, Picture,
    PolicyType, ScrolledWindow, SearchEntry, SignalListItemFactory, SliceListModel, SortListModel,
    SorterChange, Stack,
};

use super::home::format_game_count;
use super::layout::{Message, PosterLayout};
use super::pager::Pager;
use crate::i18n::tr;
use crate::types::{ArtworkKind, CloudTitle};

/// About four screens of posters.
const COVER_CACHE_MAX_BYTES: usize = 40 * 1024 * 1024;
const SEARCH_DEBOUNCE_MS: u64 = 120;
/// Games in a page, rounded to whole rows.
const PAGE_SIZE: u32 = 48;
const PAGE_TURNS: [&str; 4] = [
    "turn-next",
    "turn-next-again",
    "turn-back",
    "turn-back-again",
];
/// Home asks with more, as its artwork is always in view.
const COVER_PRIORITY: u8 = 1;

/// Takes back a cover request; `false` when it is already under way.
pub type WithdrawCover = Rc<dyn Fn(&str, u8) -> bool>;

/// Catalog filters exposed by the library toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryFilter {
    All,
    Included,
    GamePass,
}

/// Catalog ordering exposed by the library toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibrarySort {
    Alphabetical,
    AvailableFirst,
}

/// How a cover texture should be fitted inside its card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverRenderMode {
    PosterCover,
    PortraitContain,
    SquareContain,
    LandscapeContain,
    Monogram,
}

/// Classifies a cover texture from its artwork kind and pixel dimensions.
pub fn classify_cover_render(kind: ArtworkKind, width: i32, height: i32) -> CoverRenderMode {
    if width <= 0 || height <= 0 {
        return CoverRenderMode::Monogram;
    }
    let ratio = width as f32 / height as f32;
    if ratio > 1.15 {
        CoverRenderMode::LandscapeContain
    } else if (0.85..=1.15).contains(&ratio) {
        CoverRenderMode::SquareContain
    } else if kind == ArtworkKind::Poster || (0.60..=0.74).contains(&ratio) {
        CoverRenderMode::PosterCover
    } else {
        CoverRenderMode::PortraitContain
    }
}

/// Produces a compact 1–2 character uppercase monogram for a title.
pub fn title_initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().filter(|w| !w.is_empty()).collect();
    let mut out = String::new();
    if words.len() >= 2 {
        for word in words.iter().take(2) {
            if let Some(ch) = word.chars().find(|ch| ch.is_alphanumeric()) {
                out.extend(ch.to_uppercase());
            }
        }
    } else if let Some(word) = words.first() {
        for ch in word.chars().filter(|ch| ch.is_alphanumeric()).take(2) {
            out.extend(ch.to_uppercase());
        }
    }
    if out.is_empty() {
        "XB".to_string()
    } else {
        out
    }
}

/// Returns whether `title` matches the active filter and search query.
///
/// `GamePass` is true only for explicit `game_pass == Some(true)` metadata;
/// missing entitlement or unknown metadata (`None`) is never treated as Game
/// Pass.
pub fn matches_library_filter(
    title: &CloudTitle,
    filter: LibraryFilter,
    query_lower: &str,
) -> bool {
    let query = query_lower.trim().to_lowercase();
    if !query.is_empty() && !title.name.to_lowercase().contains(&query) {
        return false;
    }
    match filter {
        LibraryFilter::All => true,
        LibraryFilter::Included => title.has_entitlement,
        LibraryFilter::GamePass => title.game_pass == Some(true),
    }
}

/// Deterministic catalog comparison with a `title_id` tie-breaker.
pub fn compare_titles(a: &CloudTitle, b: &CloudTitle, sort: LibrarySort) -> CmpOrdering {
    match sort {
        LibrarySort::Alphabetical => a
            .name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.title_id.cmp(&b.title_id)),
        LibrarySort::AvailableFirst => b
            .has_entitlement
            .cmp(&a.has_entitlement)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.title_id.cmp(&b.title_id)),
    }
}

fn display_cover_url(title: &CloudTitle) -> Option<String> {
    title
        .box_art_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .or_else(|| {
            title
                .alternate_art_url
                .as_deref()
                .map(str::trim)
                .filter(|url| !url.is_empty())
        })
        .map(str::to_string)
}

fn cover_alternate(title: &CloudTitle, selected_url: &str) -> Option<String> {
    title
        .alternate_art_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty() && *url != selected_url)
        .map(str::to_string)
}

struct LruCache<V> {
    entries: HashMap<String, (V, usize)>,
    order: VecDeque<String>,
    total_bytes: usize,
    max_bytes: usize,
}

impl<V> LruCache<V> {
    fn new(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            max_bytes,
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    #[cfg(test)]
    fn contains_key(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    fn get_cloned(&mut self, key: &str) -> Option<V>
    where
        V: Clone,
    {
        if !self.entries.contains_key(key) {
            return None;
        }
        if let Some(position) = self.order.iter().position(|entry| entry == key) {
            if let Some(found) = self.order.remove(position) {
                self.order.push_back(found);
            }
        }
        self.entries.get(key).map(|(value, _)| value.clone())
    }

    /// Inserts/replaces an entry and returns evicted keys (oldest first).
    fn insert(&mut self, key: String, value: V, bytes: usize) -> Vec<String> {
        let mut evicted = Vec::new();
        if let Some((_, old_bytes)) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
            if let Some(position) = self.order.iter().position(|entry| *entry == key) {
                self.order.remove(position);
            }
        }
        if self.max_bytes == 0 || bytes > self.max_bytes {
            return evicted;
        }
        while self.total_bytes.saturating_add(bytes) > self.max_bytes {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some((_, old_bytes)) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
                evicted.push(oldest);
            }
        }
        self.entries.insert(key.clone(), (value, bytes));
        self.order.push_back(key);
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        evicted
    }
}

struct CoverSlot {
    monogram: Label,
    picture: Picture,
    url: RefCell<Option<String>>,
    artwork_kind: Cell<ArtworkKind>,
}

impl CoverSlot {
    fn show_placeholder(&self) {
        self.picture.set_paintable(gdk::Paintable::NONE);
        self.monogram.set_visible(true);
    }

    fn show_texture(&self, texture: &gdk::Texture) {
        let mode =
            classify_cover_render(self.artwork_kind.get(), texture.width(), texture.height());
        if mode == CoverRenderMode::Monogram {
            self.show_placeholder();
            return;
        }
        self.picture
            .set_content_fit(if mode == CoverRenderMode::PosterCover {
                ContentFit::Cover
            } else {
                ContentFit::Contain
            });
        self.picture.set_paintable(Some(texture));
        self.monogram.set_visible(false);
    }
}

struct CardWidgets {
    card: GtkBox,
    cover: Rc<CoverSlot>,
    title_label: Label,
    note_label: Label,
    current_title: RefCell<Option<CloudTitle>>,
}

struct FilterCriteria {
    filter: Cell<LibraryFilter>,
    sort: Cell<LibrarySort>,
    query: RefCell<String>,
}

struct LibraryInner {
    root: GtkBox,
    notice: Label,

    search_entry: SearchEntry,
    filter_buttons: [(Button, LibraryFilter); 3],
    sort_dropdown: DropDown,
    count_label: Label,

    content_stack: Stack,
    loading_label: Label,
    message: Message,
    message_button: Button,

    store: gio::ListStore,
    page: SliceListModel,
    grid: GridView,
    grid_scroll: ScrolledWindow,
    pager: Rc<Pager>,
    /// More games are on their way after the first ones.
    partial: Cell<bool>,
    custom_filter: gtk4::CustomFilter,
    custom_sorter: gtk4::CustomSorter,
    criteria: Rc<FilterCriteria>,

    all_titles: RefCell<Rc<Vec<CloudTitle>>>,
    loading: Cell<bool>,
    entitlement_missing: Cell<bool>,
    offline_cached: Cell<bool>,
    error: RefCell<Option<String>>,
    hydration_warning: RefCell<Option<String>>,

    search_timer: RefCell<Option<glib::SourceId>>,
    suppress_search: Cell<bool>,

    covers: RefCell<LruCache<gdk::Texture>>,
    in_flight: RefCell<HashSet<String>>,
    bound_slots: RefCell<HashMap<String, Vec<Rc<CoverSlot>>>>,
    card_widgets: Rc<RefCell<HashMap<usize, Rc<CardWidgets>>>>,

    on_open: Rc<dyn Fn(CloudTitle)>,
    on_cover: Rc<dyn Fn(String, Option<String>, u8)>,
    on_cover_gone: WithdrawCover,
    on_refresh: Rc<dyn Fn()>,
}

impl LibraryInner {
    fn cancel_search_timer(&self) {
        if let Some(id) = self.search_timer.borrow_mut().take() {
            id.remove();
        }
    }

    fn register_slot(&self, url: &str, slot: Rc<CoverSlot>) {
        self.bound_slots
            .borrow_mut()
            .entry(url.to_string())
            .or_default()
            .push(slot);
    }

    fn unregister_slot(&self, url: &str, slot: &Rc<CoverSlot>) {
        let mut map = self.bound_slots.borrow_mut();
        if let Some(list) = map.get_mut(url) {
            list.retain(|entry| !Rc::ptr_eq(entry, slot));
            if list.is_empty() {
                map.remove(url);
            }
        }
    }

    fn request_cover(&self, url: String, alternate: Option<String>, priority: u8) {
        let should_request = { self.in_flight.borrow_mut().insert(url.clone()) };
        if should_request {
            (self.on_cover)(url, alternate, priority);
        }
    }

    fn restore_placeholder_for_url(&self, url: &str) {
        let slots: Vec<Rc<CoverSlot>> = self
            .bound_slots
            .borrow()
            .get(url)
            .cloned()
            .unwrap_or_default();
        for slot in slots {
            slot.show_placeholder();
        }
    }

    fn unbind_card(&self, widgets: &Rc<CardWidgets>) {
        let bound_url = widgets.cover.url.borrow_mut().take();
        if let Some(url) = bound_url {
            self.unregister_slot(&url, &widgets.cover);
            // Covers that left the screen must not hold up the ones on it.
            let waiting = !self.bound_slots.borrow().contains_key(&url)
                && self.in_flight.borrow().contains(&url);
            if waiting && (self.on_cover_gone)(&url, COVER_PRIORITY) {
                self.in_flight.borrow_mut().remove(&url);
            }
        }
        widgets.cover.show_placeholder();
        widgets.current_title.borrow_mut().take();
    }

    fn bind_card(&self, widgets: &Rc<CardWidgets>, title: CloudTitle) {
        self.unbind_card(widgets);

        widgets.title_label.set_text(&title.name);
        // Only the exception is worth a mark: most of the catalog is playable.
        widgets.note_label.set_visible(!title.has_entitlement);
        widgets.cover.artwork_kind.set(title.artwork_kind);
        widgets
            .cover
            .monogram
            .set_text(&title_initials(&title.name));
        *widgets.current_title.borrow_mut() = Some(title.clone());

        let Some(url) = display_cover_url(&title) else {
            return;
        };
        let alternate = cover_alternate(&title, &url);
        *widgets.cover.url.borrow_mut() = Some(url.clone());
        self.register_slot(&url, Rc::clone(&widgets.cover));

        let cached = self.covers.borrow_mut().get_cloned(&url);
        if let Some(texture) = cached {
            widgets.cover.show_texture(&texture);
        } else {
            self.request_cover(url, alternate, COVER_PRIORITY);
        }
    }

    fn apply_search_query(&self, raw_query: &str) {
        let normalized = raw_query.trim().to_lowercase();
        {
            let mut query = self.criteria.query.borrow_mut();
            if *query == normalized {
                return;
            }
            *query = normalized;
        }
        self.custom_filter.changed(FilterChange::Different);
        self.go_to_page(0);
        self.refresh_view_state();
    }

    fn games(&self) -> u32 {
        self.page.model().map_or(0, |model| model.n_items())
    }

    fn page_number(&self) -> u32 {
        self.page.offset() / self.page.size().max(1)
    }

    fn page_count(&self) -> u32 {
        self.games().div_ceil(self.page.size().max(1))
    }

    /// Returns `false` when there is no such page.
    fn go_to_page(&self, page: u32) -> bool {
        let current = self.page_number();
        if page == current || page >= self.page_count() {
            self.refresh_pager();
            return false;
        }
        self.page.set_offset(page * self.page.size());
        self.grid_scroll.vadjustment().set_value(0.0);
        self.refresh_pager();
        // Two of each, as repeating the same one would not play again.
        let turn = if page > current { 0 } else { 2 };
        let again = self.grid_scroll.has_css_class(PAGE_TURNS[turn]);
        for class in PAGE_TURNS {
            self.grid_scroll.remove_css_class(class);
        }
        self.grid_scroll
            .add_css_class(PAGE_TURNS[turn + usize::from(again)]);
        true
    }

    fn refresh_pager(&self) {
        let pages = self.page_count();
        if self.page_number() >= pages {
            self.page
                .set_offset(pages.saturating_sub(1) * self.page.size());
        }
        self.pager.set(self.page_number(), pages);
    }

    /// Fits the size of a page to the columns, so its last row is whole.
    fn fit_page(&self) {
        let mut columns = 0;
        let mut top = None;
        let mut child = self.grid.first_child();
        while let Some(card) = child {
            let Some(bounds) = card.compute_bounds(&self.grid) else {
                break;
            };
            if *top.get_or_insert(bounds.y()) != bounds.y() {
                break;
            }
            columns += 1;
            child = card.next_sibling();
        }
        // A row that is not full says nothing about the columns.
        if columns < 2 || columns >= self.page.n_items() {
            return;
        }
        let size = (PAGE_SIZE + columns / 2) / columns * columns;
        if size != self.page.size() {
            let page = self.page.offset() / size;
            self.page.set_size(size);
            self.page.set_offset(page * size);
            self.refresh_pager();
        }
    }

    fn set_filter(&self, filter: LibraryFilter) {
        if self.criteria.filter.get() == filter {
            return;
        }
        self.criteria.filter.set(filter);
        self.update_filter_styles();
        self.custom_filter.changed(FilterChange::Different);
        self.go_to_page(0);
        self.refresh_view_state();
    }

    fn set_sort(&self, sort: LibrarySort) {
        if self.criteria.sort.get() == sort {
            return;
        }
        self.criteria.sort.set(sort);
        self.custom_sorter.changed(SorterChange::Different);
        self.go_to_page(0);
    }

    fn update_filter_styles(&self) {
        let active = self.criteria.filter.get();
        for (button, filter) in &self.filter_buttons {
            if active == *filter {
                button.add_css_class("current");
            } else {
                button.remove_css_class("current");
            }
        }
    }

    fn clear_filters(&self) {
        self.cancel_search_timer();
        self.suppress_search.set(true);
        self.search_entry.set_text("");
        self.suppress_search.set(false);
        *self.criteria.query.borrow_mut() = String::new();
        self.criteria.filter.set(LibraryFilter::All);
        self.criteria.sort.set(LibrarySort::Alphabetical);
        if self.sort_dropdown.selected() != 0 {
            self.sort_dropdown.set_selected(0);
        }
        self.custom_sorter.changed(SorterChange::Different);
        self.update_filter_styles();
        self.custom_filter.changed(FilterChange::Different);
        self.refresh_view_state();
    }

    /// One quiet line when what is shown is not the whole, fresh catalog.
    fn refresh_notice(&self) {
        let text = if self.offline_cached.get() {
            Some(offline_text().to_string())
        } else if self.partial.get() {
            Some(partial_text().to_string())
        } else {
            self.hydration_warning.borrow().clone()
        };
        self.notice.set_text(text.as_deref().unwrap_or_default());
        self.notice.set_visible(text.is_some());
    }

    fn state(&self, visible: usize) -> &'static str {
        let filtered = !self.criteria.query.borrow().trim().is_empty()
            || self.criteria.filter.get() != LibraryFilter::All;
        library_state(
            self.loading.get(),
            self.entitlement_missing.get(),
            self.error.borrow().is_some(),
            self.all_titles.borrow().len(),
            visible,
            filtered,
        )
    }

    fn visible_count(&self) -> usize {
        let query = self.criteria.query.borrow();
        let filter = self.criteria.filter.get();
        self.all_titles
            .borrow()
            .iter()
            .filter(|title| matches_library_filter(title, filter, &query))
            .count()
    }

    fn refresh_view_state(&self) {
        let visible = self.visible_count();
        self.count_label.set_text(&format_game_count(visible));
        let state = self.state(visible);
        match state {
            "grid" | "loading" => self.content_stack.set_visible_child_name(state),
            _ => {
                let error = self.error.borrow().clone();
                let (title, text) = message_for(state, error.as_deref());
                self.message.set(title, &text);
                self.message_button.set_label(if state == "search-empty" {
                    clear_filters_label()
                } else {
                    retry_label()
                });
                self.message_button
                    .set_visible(state != "entitlement-missing");
                self.content_stack.set_visible_child_name("message");
            }
        }
        self.update_filter_styles();
        self.refresh_notice();
        self.refresh_pager();
    }

    fn message_action(&self) {
        if self.state(self.visible_count()) == "search-empty" {
            self.clear_filters();
        } else {
            (self.on_refresh)();
        }
    }

    fn refresh_sort_dropdown_labels(&self) {
        let selected = self.sort_dropdown.selected();
        if let Some(model) = self.sort_dropdown.model() {
            if let Some(list) = model.downcast_ref::<gtk4::StringList>() {
                list.splice(
                    0,
                    list.n_items(),
                    &[
                        sort_label(LibrarySort::Alphabetical),
                        sort_label(LibrarySort::AvailableFirst),
                    ],
                );
            }
        }
        let clamped = selected.min(1);
        if self.sort_dropdown.selected() != clamped {
            self.sort_dropdown.set_selected(clamped);
        }
    }

    fn apply_static_labels(&self) {
        self.search_entry
            .set_placeholder_text(Some(search_placeholder_text()));
        for (button, filter) in &self.filter_buttons {
            button.set_label(filter_label(*filter));
        }
        self.sort_dropdown
            .set_tooltip_text(Some(sort_tooltip_text()));
        self.loading_label.set_text(loading_text());
        for widgets in self.card_widgets.borrow().values() {
            widgets.note_label.set_text(not_included_label());
        }
        self.refresh_sort_dropdown_labels();
        self.pager.refresh_labels();
    }
}

/// Builds a reusable card: the poster and, below, the name.
fn build_card_widgets() -> Rc<CardWidgets> {
    let card = GtkBox::new(Orientation::Vertical, 0);
    card.add_css_class("game");
    card.set_hexpand(true);
    card.set_vexpand(false);

    let frame = GtkBox::new(Orientation::Vertical, 0);
    frame.add_css_class("poster");
    frame.set_overflow(gtk4::Overflow::Hidden);
    frame.set_hexpand(true);
    frame.set_layout_manager(Some(PosterLayout::new()));

    let monogram = Label::new(None);
    monogram.add_css_class("poster-initials");
    monogram.set_hexpand(true);
    monogram.set_vexpand(true);

    let picture = Picture::new();
    picture.set_can_shrink(true);
    picture.set_content_fit(ContentFit::Cover);

    let overlay = Overlay::new();
    overlay.set_child(Some(&monogram));
    overlay.add_overlay(&picture);
    frame.append(&overlay);
    card.append(&frame);

    let title_label = Label::new(None);
    title_label.add_css_class("game-name");
    title_label.set_xalign(0.0);
    title_label.set_halign(Align::Start);
    title_label.set_wrap(true);
    title_label.set_lines(2);
    title_label.set_ellipsize(pango::EllipsizeMode::End);
    title_label.set_max_width_chars(22);
    card.append(&title_label);

    let note_label = Label::new(Some(not_included_label()));
    note_label.add_css_class("game-note");
    note_label.set_xalign(0.0);
    note_label.set_halign(Align::Start);
    note_label.set_visible(false);
    card.append(&note_label);

    let cover = Rc::new(CoverSlot {
        monogram,
        picture,
        url: RefCell::new(None),
        artwork_kind: Cell::new(ArtworkKind::Unknown),
    });
    Rc::new(CardWidgets {
        card,
        cover,
        title_label,
        note_label,
        current_title: RefCell::new(None),
    })
}

/// Which page of the content stack to show. A reload keeps the current grid.
fn library_state(
    loading: bool,
    entitlement_missing: bool,
    has_error: bool,
    total: usize,
    visible: usize,
    filtered: bool,
) -> &'static str {
    if loading && total == 0 {
        "loading"
    } else if entitlement_missing {
        "entitlement-missing"
    } else if has_error && total == 0 {
        "error"
    } else if visible > 0 {
        "grid"
    } else if total > 0 && filtered {
        "search-empty"
    } else {
        "catalog-empty"
    }
}

/// Title and explanation of each state without games.
fn message_for(state: &str, error: Option<&str>) -> (&'static str, String) {
    let (title, text) = match state {
        "search-empty" => (
            tr(
                "Ningún juego coincide",
                "No game matches",
                "Nenhum jogo corresponde",
            ),
            tr(
                "Prueba con otro nombre o quita los filtros.",
                "Try another name or clear the filters.",
                "Tente outro nome ou remova os filtros.",
            ),
        ),
        "entitlement-missing" => cloud_unavailable_text(),
        "error" => (
            tr(
                "No pudimos traer tus juegos",
                "We could not get your games",
                "Não conseguimos buscar seus jogos",
            ),
            error.unwrap_or_default(),
        ),
        _ => (
            tr(
                "El catálogo llegó vacío",
                "The catalog came back empty",
                "O catálogo veio vazio",
            ),
            tr(
                "A veces pasa. Vuelve a intentarlo en un momento.",
                "It happens. Try again in a moment.",
                "Às vezes acontece. Tente de novo em instantes.",
            ),
        ),
    };
    (title, text.to_string())
}

pub fn cloud_unavailable_text() -> (&'static str, &'static str) {
    (
        tr(
            "Tu cuenta no tiene juego en la nube",
            "Your account has no cloud gaming",
            "Sua conta não tem jogos na nuvem",
        ),
        tr(
            "Hace falta Game Pass. Si ya lo tienes y tu país no está disponible, elige otro en Ajustes > Red.",
            "It needs Game Pass. If you have it and your country is not supported, pick another one in Settings > Network.",
            "É preciso ter o Game Pass. Se você já tem e seu país não é atendido, escolha outro em Ajustes > Rede.",
        ),
    )
}

/// Cloud Gaming library with virtualized cards.
pub struct LibraryView {
    inner: Rc<LibraryInner>,
}

impl LibraryView {
    pub fn new(
        on_open: Rc<dyn Fn(CloudTitle)>,
        on_cover: Rc<dyn Fn(String, Option<String>, u8)>,
        on_cover_gone: WithdrawCover,
        on_refresh: Rc<dyn Fn()>,
    ) -> Self {
        let criteria = Rc::new(FilterCriteria {
            filter: Cell::new(LibraryFilter::All),
            sort: Cell::new(LibrarySort::Alphabetical),
            query: RefCell::new(String::new()),
        });
        let card_widgets: Rc<RefCell<HashMap<usize, Rc<CardWidgets>>>> =
            Rc::new(RefCell::new(HashMap::new()));

        let inner = Rc::new_cyclic(|weak: &Weak<LibraryInner>| {
            let root = GtkBox::new(Orientation::Vertical, 0);
            root.add_css_class("page");
            root.set_hexpand(true);
            root.set_vexpand(true);

            let toolbar = GtkBox::new(Orientation::Horizontal, 10);
            toolbar.add_css_class("library-bar");
            let filter_buttons = [
                LibraryFilter::All,
                LibraryFilter::Included,
                LibraryFilter::GamePass,
            ]
            .map(|filter| {
                let button = Button::with_label(filter_label(filter));
                button.add_css_class("tab");
                let weak_filter = weak.clone();
                button.connect_clicked(move |_| {
                    if let Some(inner) = weak_filter.upgrade() {
                        inner.set_filter(filter);
                    }
                });
                toolbar.append(&button);
                (button, filter)
            });
            let count_label = Label::new(None);
            count_label.add_css_class("library-count");
            count_label.set_hexpand(true);
            count_label.set_xalign(0.0);
            count_label.set_ellipsize(pango::EllipsizeMode::End);
            toolbar.append(&count_label);

            let search_entry = SearchEntry::new();
            search_entry.set_placeholder_text(Some(search_placeholder_text()));
            search_entry.set_width_chars(20);
            search_entry.set_valign(Align::Center);
            toolbar.append(&search_entry);

            let sort_dropdown = DropDown::from_strings(&[
                sort_label(LibrarySort::Alphabetical),
                sort_label(LibrarySort::AvailableFirst),
            ]);
            sort_dropdown.set_selected(0);
            sort_dropdown.set_tooltip_text(Some(sort_tooltip_text()));
            sort_dropdown.set_valign(Align::Center);
            toolbar.append(&sort_dropdown);

            let weak_sort = weak.clone();
            sort_dropdown.connect_selected_notify(move |dropdown| {
                let Some(inner) = weak_sort.upgrade() else {
                    return;
                };
                let sort = if dropdown.selected() == 1 {
                    LibrarySort::AvailableFirst
                } else {
                    LibrarySort::Alphabetical
                };
                inner.set_sort(sort);
            });

            root.append(&toolbar);
            let notice = Label::new(None);
            notice.add_css_class("notice");
            notice.set_wrap(true);
            notice.set_xalign(0.0);
            root.append(&notice);

            // Virtualized grid model chain.
            let store = gio::ListStore::new::<glib::BoxedAnyObject>();

            let filter_criteria = Rc::clone(&criteria);
            let custom_filter = gtk4::CustomFilter::new(move |object| {
                let Some(boxed) = object.downcast_ref::<glib::BoxedAnyObject>() else {
                    return false;
                };
                let Ok(title) = boxed.try_borrow::<CloudTitle>() else {
                    return false;
                };
                matches_library_filter(
                    &title,
                    filter_criteria.filter.get(),
                    &filter_criteria.query.borrow(),
                )
            });

            let sort_criteria = Rc::clone(&criteria);
            let custom_sorter = gtk4::CustomSorter::new(move |a, b| {
                let (Some(box_a), Some(box_b)) = (
                    a.downcast_ref::<glib::BoxedAnyObject>(),
                    b.downcast_ref::<glib::BoxedAnyObject>(),
                ) else {
                    return gtk4::Ordering::Equal;
                };
                let (Ok(title_a), Ok(title_b)) = (
                    box_a.try_borrow::<CloudTitle>(),
                    box_b.try_borrow::<CloudTitle>(),
                ) else {
                    return gtk4::Ordering::Equal;
                };
                match compare_titles(&title_a, &title_b, sort_criteria.sort.get()) {
                    CmpOrdering::Less => gtk4::Ordering::Smaller,
                    CmpOrdering::Equal => gtk4::Ordering::Equal,
                    CmpOrdering::Greater => gtk4::Ordering::Larger,
                }
            });

            let filter_model =
                FilterListModel::new(Some(store.clone()), Some(custom_filter.clone()));
            let sort_model =
                SortListModel::new(Some(filter_model.clone()), Some(custom_sorter.clone()));
            // Only one page is ever built, so only its covers are fetched.
            let page = SliceListModel::new(Some(sort_model), 0, PAGE_SIZE);
            let selection = NoSelection::new(Some(page.clone()));

            let factory = SignalListItemFactory::new();
            let setup_widgets = Rc::clone(&card_widgets);
            factory.connect_setup(move |_, object| {
                let Some(list_item) = object.downcast_ref::<ListItem>() else {
                    return;
                };
                let widgets = build_card_widgets();
                list_item.set_child(Some(&widgets.card));
                setup_widgets
                    .borrow_mut()
                    .insert(list_item.as_ptr() as usize, widgets);
            });

            let weak_bind = weak.clone();
            factory.connect_bind(move |_, object| {
                let Some(list_item) = object.downcast_ref::<ListItem>() else {
                    return;
                };
                let Some(inner) = weak_bind.upgrade() else {
                    return;
                };
                let widgets = {
                    inner
                        .card_widgets
                        .borrow()
                        .get(&(list_item.as_ptr() as usize))
                        .cloned()
                };
                let Some(widgets) = widgets else {
                    return;
                };
                let title = list_item
                    .item()
                    .and_then(|item| item.downcast::<glib::BoxedAnyObject>().ok())
                    .map(|boxed| CloudTitle::clone(&boxed.borrow::<CloudTitle>()));
                if let Some(title) = title {
                    inner.bind_card(&widgets, title);
                }
            });

            let weak_unbind = weak.clone();
            factory.connect_unbind(move |_, object| {
                let Some(list_item) = object.downcast_ref::<ListItem>() else {
                    return;
                };
                let Some(inner) = weak_unbind.upgrade() else {
                    return;
                };
                let widgets = {
                    inner
                        .card_widgets
                        .borrow()
                        .get(&(list_item.as_ptr() as usize))
                        .cloned()
                };
                if let Some(widgets) = widgets {
                    inner.unbind_card(&widgets);
                }
            });

            let weak_teardown = weak.clone();
            factory.connect_teardown(move |_, object| {
                let Some(list_item) = object.downcast_ref::<ListItem>() else {
                    return;
                };
                let Some(inner) = weak_teardown.upgrade() else {
                    return;
                };
                let widgets = inner
                    .card_widgets
                    .borrow_mut()
                    .remove(&(list_item.as_ptr() as usize));
                if let Some(widgets) = widgets {
                    inner.unbind_card(&widgets);
                }
            });

            let grid = GridView::new(Some(selection.clone()), Some(factory.clone()));
            grid.add_css_class("library-grid");
            grid.set_min_columns(2);
            grid.set_max_columns(8);
            grid.set_single_click_activate(true);
            grid.set_hexpand(true);
            grid.set_vexpand(true);

            {
                let weak_activate = weak.clone();
                let page = page.clone();
                grid.connect_activate(move |_, position| {
                    let Some(inner) = weak_activate.upgrade() else {
                        return;
                    };
                    let Some(title) = page
                        .item(position)
                        .and_then(|item| item.downcast::<glib::BoxedAnyObject>().ok())
                        .map(|boxed| CloudTitle::clone(&boxed.borrow::<CloudTitle>()))
                    else {
                        return;
                    };
                    (inner.on_open)(title);
                });
            }

            let grid_scroll = ScrolledWindow::new();
            grid_scroll.set_policy(PolicyType::Never, PolicyType::Automatic);
            grid_scroll.set_hexpand(true);
            grid_scroll.set_vexpand(true);
            grid_scroll.set_min_content_height(180);
            grid_scroll.set_child(Some(&grid));
            let weak_fit = weak.clone();
            // Its range follows the height of the rows, hence the columns.
            grid_scroll.vadjustment().connect_changed(move |_| {
                let weak_fit = weak_fit.clone();
                glib::idle_add_local_once(move || {
                    if let Some(inner) = weak_fit.upgrade() {
                        inner.fit_page();
                    }
                });
            });
            let weak_page = weak.clone();
            let pager = Pager::new(move |page| {
                if let Some(inner) = weak_page.upgrade() {
                    inner.go_to_page(page);
                }
            });
            let pages = GtkBox::new(Orientation::Vertical, 0);
            pages.append(&grid_scroll);
            pages.append(pager.widget());

            let loading_label = Label::new(None);
            loading_label.add_css_class("message-text");

            let message_button = Button::new();
            message_button.add_css_class("secondary");
            let weak_message = weak.clone();
            message_button.connect_clicked(move |_| {
                if let Some(inner) = weak_message.upgrade() {
                    inner.message_action();
                }
            });
            let message = Message::new(Some(&message_button));

            let content_stack = Stack::new();
            content_stack.set_hexpand(true);
            content_stack.set_vexpand(true);
            content_stack.set_vhomogeneous(false);
            content_stack.set_hhomogeneous(false);
            content_stack.add_named(&pages, Some("grid"));
            content_stack.add_named(&loading_label, Some("loading"));
            content_stack.add_named(&message.root, Some("message"));
            root.append(&content_stack);

            // Search debounce (120 ms) with explicit timer removal.
            let weak_search = weak.clone();
            search_entry.connect_search_changed(move |_entry| {
                let Some(inner) = weak_search.upgrade() else {
                    return;
                };
                if inner.suppress_search.get() {
                    return;
                }
                inner.cancel_search_timer();
                let weak_timer = Rc::downgrade(&inner);
                let id =
                    glib::timeout_add_local(Duration::from_millis(SEARCH_DEBOUNCE_MS), move || {
                        let Some(inner) = weak_timer.upgrade() else {
                            return glib::ControlFlow::Break;
                        };
                        let _ = inner.search_timer.borrow_mut().take();
                        let text = inner.search_entry.text().to_string();
                        inner.apply_search_query(&text);
                        glib::ControlFlow::Break
                    });
                *inner.search_timer.borrow_mut() = Some(id);
            });

            search_entry.connect_stop_search(|entry| entry.set_text(""));

            LibraryInner {
                root,
                notice,
                search_entry,
                filter_buttons,
                sort_dropdown,
                count_label,
                content_stack,
                loading_label,
                message,
                message_button,
                store,
                page,
                grid,
                grid_scroll,
                pager,
                partial: Cell::new(false),
                custom_filter,
                custom_sorter,
                criteria,
                all_titles: RefCell::default(),
                loading: Cell::new(false),
                entitlement_missing: Cell::new(false),
                offline_cached: Cell::new(false),
                error: RefCell::new(None),
                hydration_warning: RefCell::new(None),
                search_timer: RefCell::new(None),
                suppress_search: Cell::new(false),
                covers: RefCell::new(LruCache::new(COVER_CACHE_MAX_BYTES)),
                in_flight: RefCell::new(HashSet::new()),
                bound_slots: RefCell::new(HashMap::new()),
                card_widgets,
                on_open,
                on_cover,
                on_cover_gone,
                on_refresh,
            }
        });

        let view = Self { inner };
        view.inner.apply_static_labels();
        view.inner.refresh_view_state();
        view
    }

    pub fn root(&self) -> &GtkBox {
        &self.inner.root
    }

    /// Replaces the catalog. Covers already loaded stay in place, and nothing
    /// is rebuilt when a reload brings the same games.
    pub fn set_titles(&self, titles: Rc<Vec<CloudTitle>>) {
        if **self.inner.all_titles.borrow() != *titles {
            let objects: Vec<glib::BoxedAnyObject> = titles
                .iter()
                .cloned()
                .map(glib::BoxedAnyObject::new)
                .collect();
            // Only what changed, so an update does not move what is on screen.
            let old = self.inner.all_titles.replace(Rc::clone(&titles));
            let same = |(old, new): &(&CloudTitle, &CloudTitle)| old == new;
            let start = old.iter().zip(titles.iter()).take_while(same).count();
            let end = old[start..]
                .iter()
                .rev()
                .zip(titles[start..].iter().rev())
                .take_while(same)
                .count();
            self.inner.store.splice(
                start as u32,
                (old.len() - end - start) as u32,
                &objects[start..titles.len() - end],
            );
        }
        self.request_visible_covers();
        self.inner.refresh_view_state();
    }

    /// Moves to the next (1) or previous (-1) page and to its first game.
    pub fn turn_page(&self, step: i32) {
        let page = self.inner.page_number().checked_add_signed(step);
        if page.is_some_and(|page| self.inner.go_to_page(page)) {
            self.inner
                .grid
                .scroll_to(0, gtk4::ListScrollFlags::FOCUS, None);
        }
    }

    /// Tells that only the first games are here yet.
    pub fn set_partial(&self, partial: bool) {
        self.inner.partial.set(partial);
        self.inner.refresh_notice();
    }

    /// In a narrow window the search takes the room of the count.
    pub fn set_compact(&self, compact: bool) {
        self.inner.count_label.set_visible(!compact);
        self.inner
            .search_entry
            .set_width_chars(if compact { 6 } else { 20 });
        self.inner.search_entry.set_hexpand(compact);
    }

    /// Returns `false` when there was nothing to clear.
    pub fn clear_search(&self) -> bool {
        let had_text = !self.inner.search_entry.text().is_empty();
        self.inner.search_entry.set_text("");
        had_text
    }

    /// Returns `false` while there are no games to focus.
    pub fn focus_games(&self) -> bool {
        match self.inner.content_stack.visible_child() {
            Some(child) => child.child_focus(gtk4::DirectionType::TabForward),
            None => false,
        }
    }

    pub fn focus_search(&self) {
        let _ = self.inner.search_entry.grab_focus();
    }

    pub fn set_loading(&self, loading: bool) {
        self.inner.loading.set(loading);
        self.inner.refresh_view_state();
    }

    pub fn set_error(&self, error: Option<&str>) {
        let normalized = error
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string);
        *self.inner.error.borrow_mut() = normalized;
        self.inner.refresh_view_state();
    }

    pub fn set_hydration_warning(&self, warning: Option<&str>) {
        let normalized = warning
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string);
        *self.inner.hydration_warning.borrow_mut() = normalized;
        self.inner.refresh_notice();
    }

    pub fn set_entitlement_missing(&self, missing: bool) {
        self.inner.entitlement_missing.set(missing);
        self.inner.refresh_view_state();
    }

    pub fn set_offline_cached(&self, offline: bool) {
        self.inner.offline_cached.set(offline);
        self.inner.refresh_notice();
    }

    pub fn set_cover(&self, url: &str, texture: &gdk::Texture) {
        let url = url.trim();
        if url.is_empty() {
            return;
        }
        self.inner.in_flight.borrow_mut().remove(url);
        let bytes = (texture.width().max(0) as usize)
            .saturating_mul(texture.height().max(0) as usize)
            .saturating_mul(4);
        // Evicted entries keep showing: every bound picture owns its texture.
        self.inner
            .covers
            .borrow_mut()
            .insert(url.to_string(), texture.clone(), bytes);
        let slots: Vec<Rc<CoverSlot>> = self
            .inner
            .bound_slots
            .borrow()
            .get(url)
            .cloned()
            .unwrap_or_default();
        for slot in slots {
            slot.show_texture(texture);
        }
    }

    pub fn set_cover_failed(&self, url: &str) {
        let url = url.trim();
        if url.is_empty() {
            return;
        }
        self.inner.in_flight.borrow_mut().remove(url);
        self.inner.restore_placeholder_for_url(url);
    }

    /// Requests covers for every card on screen that lacks one, for use after
    /// the cover generation advanced and dropped pending results.
    pub fn request_visible_covers(&self) {
        self.inner.in_flight.borrow_mut().clear();
        let wanted: Vec<(Rc<CoverSlot>, CloudTitle)> = self
            .inner
            .card_widgets
            .borrow()
            .values()
            .filter_map(|widgets| {
                let title = widgets.current_title.borrow().clone()?;
                Some((Rc::clone(&widgets.cover), title))
            })
            .collect();
        for (slot, title) in wanted {
            let Some(url) = slot.url.borrow().clone() else {
                continue;
            };
            let cached = self.inner.covers.borrow_mut().get_cloned(&url);
            match cached {
                Some(texture) => slot.show_texture(&texture),
                None => {
                    let alternate = cover_alternate(&title, &url);
                    self.inner.request_cover(url, alternate, COVER_PRIORITY);
                }
            }
        }
    }

    /// Frees every cover, on screen or cached, while a game is running.
    pub fn release_covers(&self) {
        self.inner.covers.borrow_mut().clear();
        self.inner.in_flight.borrow_mut().clear();
        let urls: Vec<String> = self.inner.bound_slots.borrow().keys().cloned().collect();
        for url in urls {
            self.inner.restore_placeholder_for_url(&url);
        }
    }

    pub fn refresh_labels(&self) {
        self.inner.apply_static_labels();
        self.inner.refresh_view_state();
    }
}

impl Drop for LibraryView {
    fn drop(&mut self) {
        self.inner.cancel_search_timer();
    }
}

fn retry_label() -> &'static str {
    tr("Reintentar", "Try again", "Tentar novamente")
}

fn search_placeholder_text() -> &'static str {
    tr("Buscar un juego", "Find a game", "Buscar um jogo")
}

fn filter_label(filter: LibraryFilter) -> &'static str {
    match filter {
        LibraryFilter::All => tr("Todos", "All", "Todos"),
        LibraryFilter::Included => tr("Los que tienes", "Yours", "Os seus"),
        LibraryFilter::GamePass => "Game Pass",
    }
}

fn not_included_label() -> &'static str {
    tr("No incluido", "Not included", "Não incluído")
}

fn loading_text() -> &'static str {
    tr(
        "Trayendo tus juegos…",
        "Getting your games…",
        "Buscando seus jogos…",
    )
}

fn sort_label(sort: LibrarySort) -> &'static str {
    match sort {
        LibrarySort::Alphabetical => tr("De la A a la Z", "A to Z", "De A a Z"),
        LibrarySort::AvailableFirst => tr(
            "Disponibles primero",
            "Available first",
            "Disponíveis primeiro",
        ),
    }
}

fn sort_tooltip_text() -> &'static str {
    tr("Ordenar catálogo", "Sort catalog", "Ordenar catálogo")
}

fn clear_filters_label() -> &'static str {
    tr("Quitar filtros", "Clear filters", "Remover filtros")
}

fn partial_text() -> &'static str {
    tr(
        "Estos son los primeros. Ya vienen los demás…",
        "These are the first ones. The rest are on their way…",
        "Estes são os primeiros. Os demais já estão vindo…",
    )
}

fn offline_text() -> &'static str {
    tr(
        "No pudimos actualizar el catálogo; este es el último que cargó.",
        "We could not refresh the catalog; this is the last one that loaded.",
        "Não conseguimos atualizar o catálogo; este é o último que carregou.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_state_keeps_the_grid_while_reloading() {
        for (args, expected) in [
            ((true, false, false, 0, 0, false), "loading"),
            ((true, false, false, 8, 8, false), "grid"),
            ((false, false, true, 0, 0, false), "error"),
            ((false, false, true, 8, 8, false), "grid"),
            ((false, true, false, 0, 0, false), "entitlement-missing"),
            ((false, false, false, 8, 0, true), "search-empty"),
            ((false, false, false, 0, 0, true), "catalog-empty"),
            ((false, false, false, 0, 0, false), "catalog-empty"),
        ] {
            let (loading, missing, error, total, visible, filtered) = args;
            assert_eq!(
                library_state(loading, missing, error, total, visible, filtered),
                expected,
                "{args:?}"
            );
        }
    }

    fn title(id: &str, name: &str, has_entitlement: bool, game_pass: Option<bool>) -> CloudTitle {
        CloudTitle {
            title_id: id.to_string(),
            product_id: format!("product-{id}"),
            name: name.to_string(),
            box_art_url: None,
            artwork_kind: ArtworkKind::Unknown,
            alternate_art_url: None,
            has_entitlement,
            game_pass,
        }
    }

    #[test]
    fn game_pass_filter_requires_explicit_true() {
        let unknown = title("1", "Halo Infinite", true, None);
        let not_gp = title("2", "Forza", false, Some(false));
        let gp = title("3", "Sea of Thieves", false, Some(true));

        assert!(!matches_library_filter(
            &unknown,
            LibraryFilter::GamePass,
            ""
        ));
        assert!(!matches_library_filter(
            &not_gp,
            LibraryFilter::GamePass,
            ""
        ));
        assert!(matches_library_filter(&gp, LibraryFilter::GamePass, ""));
        assert!(matches_library_filter(
            &unknown,
            LibraryFilter::Included,
            ""
        ));
        assert!(!matches_library_filter(
            &not_gp,
            LibraryFilter::Included,
            ""
        ));
        assert!(matches_library_filter(&gp, LibraryFilter::All, ""));
    }

    #[test]
    fn search_is_case_insensitive_and_combines_with_filter() {
        let halo = title("1", "Halo Infinite", true, Some(true));
        let forza = title("2", "Forza Horizon", true, Some(false));

        assert!(matches_library_filter(&halo, LibraryFilter::All, "HALO"));
        assert!(matches_library_filter(
            &halo,
            LibraryFilter::All,
            "infinite"
        ));
        assert!(!matches_library_filter(&forza, LibraryFilter::All, "halo"));
        assert!(matches_library_filter(
            &halo,
            LibraryFilter::GamePass,
            "  halo "
        ));
        assert!(!matches_library_filter(
            &forza,
            LibraryFilter::GamePass,
            "forza"
        ));
    }

    #[test]
    fn sorting_is_stable_and_tie_breaks_by_title_id() {
        let a = title("b", "Alpha", false, None);
        let mut b = title("a", "alpha", true, None);
        b.has_entitlement = true;
        let c = title("c", "Beta", true, None);

        assert_eq!(
            compare_titles(&b, &a, LibrarySort::Alphabetical),
            CmpOrdering::Less
        );
        assert_eq!(
            compare_titles(&a, &b, LibrarySort::Alphabetical),
            CmpOrdering::Greater
        );
        let same_name_a = title("z", "Same", true, None);
        let same_name_b = title("a", "same", true, None);
        assert_eq!(
            compare_titles(&same_name_a, &same_name_b, LibrarySort::Alphabetical),
            CmpOrdering::Greater
        );
        assert_eq!(
            compare_titles(&a, &b, LibrarySort::AvailableFirst),
            CmpOrdering::Greater
        );
        assert_eq!(
            compare_titles(&b, &c, LibrarySort::AvailableFirst),
            CmpOrdering::Less
        );
        assert_eq!(
            compare_titles(&b, &c, LibrarySort::Alphabetical),
            CmpOrdering::Less
        );
    }

    #[test]
    fn cover_render_classification_covers_all_ratios() {
        assert_eq!(
            classify_cover_render(ArtworkKind::Unknown, 0, 300),
            CoverRenderMode::Monogram
        );
        assert_eq!(
            classify_cover_render(ArtworkKind::Poster, 300, -1),
            CoverRenderMode::Monogram
        );
        assert_eq!(
            classify_cover_render(ArtworkKind::Unknown, 1600, 900),
            CoverRenderMode::LandscapeContain
        );
        assert_eq!(
            classify_cover_render(ArtworkKind::Unknown, 920, 800),
            CoverRenderMode::SquareContain
        );
        assert_eq!(
            classify_cover_render(ArtworkKind::Unknown, 1000, 1000),
            CoverRenderMode::SquareContain
        );
        assert_eq!(
            classify_cover_render(ArtworkKind::Poster, 600, 900),
            CoverRenderMode::PosterCover
        );
        assert_eq!(
            classify_cover_render(ArtworkKind::Unknown, 650, 1000),
            CoverRenderMode::PosterCover
        );
        assert_eq!(
            classify_cover_render(ArtworkKind::Unknown, 780, 1000),
            CoverRenderMode::PortraitContain
        );
        assert_eq!(
            classify_cover_render(ArtworkKind::Tile, 780, 1000),
            CoverRenderMode::PortraitContain
        );
    }

    #[test]
    fn initials_are_uppercase_alphanumeric() {
        assert_eq!(title_initials("Halo Infinite"), "HI");
        assert_eq!(title_initials("halo"), "HA");
        assert_eq!(title_initials("  the   box "), "TB");
        assert_eq!(title_initials("the-box"), "TH");
        assert_eq!(title_initials("- 123"), "1");
        assert_eq!(title_initials("  "), "XB");
    }

    #[test]
    fn lru_cache_evicts_oldest_by_byte_budget() {
        let mut cache: LruCache<u32> = LruCache::new(100);
        assert!(cache.insert("a".to_string(), 1, 40).is_empty());
        assert!(cache.insert("b".to_string(), 2, 40).is_empty());
        assert_eq!(cache.total_bytes(), 80);
        assert_eq!(cache.get_cloned("a"), Some(1));

        let evicted = cache.insert("c".to_string(), 3, 40);
        assert_eq!(evicted, vec!["b".to_string()]);
        assert_eq!(cache.len(), 2);
        assert!(cache.contains_key("a"));
        assert!(cache.contains_key("c"));
        assert!(!cache.contains_key("b"));
        assert_eq!(cache.total_bytes(), 80);

        let replacement_evicted = cache.insert("a".to_string(), 9, 70);
        assert_eq!(replacement_evicted, vec!["c".to_string()]);
        assert_eq!(cache.get_cloned("a"), Some(9));
        assert_eq!(cache.total_bytes(), 70);
    }

    #[test]
    fn lru_cache_rejects_oversized_entries() {
        let mut cache: LruCache<u32> = LruCache::new(64);
        assert!(cache.insert("big".to_string(), 1, 65).is_empty());
        assert!(!cache.contains_key("big"));
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.total_bytes(), 0);
    }
}
