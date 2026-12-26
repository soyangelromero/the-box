//! The cloud games last seen, so the library shows at once the next time.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::types::CloudTitle;

#[derive(Serialize, Deserialize)]
struct Saved {
    /// Names and artwork depend on the language.
    locale: String,
    titles: Vec<CloudTitle>,
}

fn catalog_path() -> PathBuf {
    crate::config::config_file_path().with_file_name("native-catalog.json")
}

fn load_from(path: &Path, locale: &str) -> Option<Vec<CloudTitle>> {
    let saved: Saved = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (saved.locale == locale && !saved.titles.is_empty()).then_some(saved.titles)
}

fn save_to(path: &Path, locale: &str, titles: &[CloudTitle]) {
    let saved = Saved {
        locale: locale.to_string(),
        titles: titles.to_vec(),
    };
    if let Ok(json) = serde_json::to_vec(&saved) {
        let _ = crate::atomic_file::write_atomic(path, &json);
    }
}

pub fn load(locale: &str) -> Option<Vec<CloudTitle>> {
    load_from(&catalog_path(), locale)
}

pub fn save(locale: &str, titles: &[CloudTitle]) {
    save_to(&catalog_path(), locale, titles);
}

pub fn forget() {
    let _ = std::fs::remove_file(catalog_path());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_come_back_only_in_the_same_language() {
        let path = std::env::temp_dir().join(format!("the-box-catalog-{}", std::process::id()));
        assert!(load_from(&path, "es-ES").is_none());

        let title: CloudTitle = serde_json::from_value(serde_json::json!({
            "title_id": "HALO", "product_id": "9P", "name": "Halo", "box_art_url": null,
            "has_entitlement": true, "game_pass": true,
        }))
        .expect("title");
        save_to(&path, "es-ES", std::slice::from_ref(&title));
        assert_eq!(load_from(&path, "es-ES"), Some(vec![title]));
        assert!(load_from(&path, "en-US").is_none());

        save_to(&path, "es-ES", &[]);
        assert!(load_from(&path, "es-ES").is_none());
        std::fs::write(&path, b"{").expect("write");
        assert!(load_from(&path, "es-ES").is_none());
        let _ = std::fs::remove_file(&path);
    }
}
