//! Linux display language detection and user interface preference.

use serde::{Deserialize, Serialize};
use std::env;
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

fn from_locale_str(raw: &str) -> Language {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.starts_with("es") {
        Language::Spanish
    } else if lower.starts_with("pt") {
        Language::Portuguese
    } else {
        Language::English
    }
}

pub fn system() -> Language {
    static SYSTEM: OnceLock<Language> = OnceLock::new();
    *SYSTEM.get_or_init(|| {
        for key in ["LC_ALL", "LC_MESSAGES", "LANGUAGE", "LANG"] {
            if let Ok(value) = env::var(key) {
                let first = value.split(':').next().unwrap_or("").trim();
                if !first.is_empty() && !first.eq_ignore_ascii_case("c") && !first.starts_with("C.")
                {
                    return from_locale_str(first);
                }
            }
        }
        Language::English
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

#[allow(dead_code)]
pub fn splash(template: &str) -> String {
    template
        .replace("{{lang}}", tr("es", "en", "pt-BR"))
        .replace(
            "{{loading}}",
            tr(
                "Iniciando The Box Native…",
                "Starting The Box Native…",
                "Iniciando o The Box Native…",
            ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_detection_handles_regional_variants() {
        assert_eq!(from_locale_str("es_ES.UTF-8"), Language::Spanish);
        assert_eq!(from_locale_str("es_MX.UTF-8"), Language::Spanish);
        assert_eq!(from_locale_str("pt_BR.UTF-8"), Language::Portuguese);
        assert_eq!(from_locale_str("en_US.UTF-8"), Language::English);
        assert_eq!(from_locale_str("fr_FR.UTF-8"), Language::English);
    }
}
