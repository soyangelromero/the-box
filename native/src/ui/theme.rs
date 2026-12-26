//! Fonts and stylesheet.

use std::path::{Path, PathBuf};

use gtk4::gdk::Display;
use gtk4::prelude::*;
use gtk4::{CssProvider, STYLE_PROVIDER_PRIORITY_APPLICATION};

pub const CSS: &str = include_str!("theme.css");

/// Selawik is Microsoft's open, metric-compatible Segoe UI (SIL OFL).
const FONTS: [(&str, &[u8]); 3] = [
    (
        "selawik-regular.ttf",
        include_bytes!("../../assets/fonts/selawk.ttf"),
    ),
    (
        "selawik-semilight.ttf",
        include_bytes!("../../assets/fonts/selawksl.ttf"),
    ),
    (
        "selawik-semibold.ttf",
        include_bytes!("../../assets/fonts/selawksb.ttf"),
    ),
];

pub fn install(display: &Display) {
    install_fonts();
    let provider = CssProvider::new();
    provider.load_from_string(CSS);
    // The palette is dark only; stock widgets must not follow a light theme.
    let settings = gtk4::Settings::for_display(display);
    // GTK 4.20 replaced the old switch and warns about it.
    let dark = settings
        .find_property("gtk-interface-color-scheme")
        .and_then(|property| gtk4::glib::EnumClass::with_type(property.value_type()))
        .and_then(|scheme| scheme.to_value_by_nick("dark"));
    match dark {
        Some(dark) => settings.set_property_from_value("gtk-interface-color-scheme", &dark),
        None => settings.set_gtk_application_prefer_dark_theme(true),
    }
    gtk4::style_context_add_provider_for_display(
        display,
        &provider,
        STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

/// Pango only loads fonts from files, so the embedded ones go to the cache
/// folder first. Without them the stylesheet falls back to system fonts.
fn install_fonts() {
    let Some(map) = gtk4::Label::new(None).pango_context().font_map() else {
        return;
    };
    let dir = font_dir();
    for (name, bytes) in FONTS {
        if let Some(path) = ensure_font_file(&dir, name, bytes) {
            let _ = map.add_font_file(path);
        }
    }
}

fn font_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("the-box-native")
        .join("fonts")
}

fn ensure_font_file(dir: &Path, name: &str, bytes: &[u8]) -> Option<PathBuf> {
    let path = dir.join(name);
    if std::fs::read(&path).is_ok_and(|current| current == bytes) {
        return Some(path);
    }
    std::fs::create_dir_all(dir).ok()?;
    crate::atomic_file::write_atomic(&path, bytes).ok()?;
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_files_are_written_once_and_repaired() {
        let dir = std::env::temp_dir().join(format!("the-box-fonts-{}", std::process::id()));
        let path = ensure_font_file(&dir, "a.ttf", b"font").expect("written");
        std::fs::write(&path, b"broken").unwrap();
        ensure_font_file(&dir, "a.ttf", b"font").expect("repaired");
        assert_eq!(std::fs::read(&path).unwrap(), b"font");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
