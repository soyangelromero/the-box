//! Windows display language and the user's independent interface preference.
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicU8, Ordering},
    OnceLock,
};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[repr(u8)]
pub enum Language {
    #[serde(rename = "es")]
    Spanish,
    #[serde(rename = "en")]
    English,
    #[serde(rename = "pt-BR")]
    Portuguese,
    #[default]
    #[serde(rename = "auto", other)]
    Auto,
}

static CURRENT: AtomicU8 = AtomicU8::new(Language::English as u8);

fn from_langid(id: u16) -> Language {
    // PRIMARYLANGID: accept all regional variants of Spanish and Portuguese.
    match id & 0x03ff {
        0x0a => Language::Spanish,
        0x16 => Language::Portuguese,
        _ => Language::English,
    }
}

pub fn system() -> Language {
    static WINDOWS: OnceLock<Language> = OnceLock::new();
    *WINDOWS.get_or_init(|| {
        // SAFETY: no pointers or preconditions, reads the current user's UI language.
        from_langid(unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() })
    })
}

pub fn activate(preference: Language) {
    let selected = if preference == Language::Auto {
        system()
    } else {
        preference
    };
    CURRENT.store(selected as u8, Ordering::Relaxed);
}

pub fn tr(es: &'static str, en: &'static str, pt: &'static str) -> &'static str {
    match CURRENT.load(Ordering::Relaxed) {
        n if n == Language::Spanish as u8 => es,
        n if n == Language::Portuguese as u8 => pt,
        _ => en,
    }
}

pub fn splash(template: &str) -> String {
    template
        .replace("{{lang}}", tr("es", "en", "pt-BR"))
        .replace(
            "{{loading}}",
            tr(
                "Iniciando The Box…",
                "Starting The Box…",
                "Iniciando o The Box…",
            ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn regional_variants_and_fallback() {
        for id in [0x240a, 0x0c0a, 0x080a] {
            assert_eq!(from_langid(id), Language::Spanish);
        }
        for id in [0x0416, 0x0816] {
            assert_eq!(from_langid(id), Language::Portuguese);
        }
        for id in [0x0409, 0x040c, 0] {
            assert_eq!(from_langid(id), Language::English);
        }
    }

    #[test]
    fn preferences_preserve_portal_and_stream_settings() {
        use crate::config::AppConfig;
        for value in ["auto", "es", "en", "pt-BR", "unknown"] {
            let cfg: AppConfig = serde_json::from_value(serde_json::json!({
                "ui_language":value,"site_locale":"fr-FR","stream_locale":"ja-JP"
            }))
            .unwrap();
            assert_eq!(cfg.site_locale, "fr-FR");
            assert_eq!(cfg.stream_locale, "ja-JP");
            assert_eq!(
                serde_json::to_value(cfg.ui_language).unwrap(),
                if value == "unknown" { "auto" } else { value }
            );
        }
        assert_eq!(
            serde_json::from_str::<AppConfig>("{}").unwrap().ui_language,
            Language::Auto
        );
    }
}
