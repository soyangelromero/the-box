//! A key combination the player can choose.

use gtk4::gdk::{Key, ModifierType};

const MODIFIERS: [(ModifierType, &str); 4] = [
    (ModifierType::CONTROL_MASK, "Ctrl"),
    (ModifierType::ALT_MASK, "Alt"),
    (ModifierType::SHIFT_MASK, "Shift"),
    (ModifierType::SUPER_MASK, "Super"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shortcut {
    key: Key,
    modifiers: ModifierType,
}

impl Shortcut {
    /// Ignores Caps Lock, Num Lock and anything else that is not held on purpose.
    pub fn new(key: Key, modifiers: ModifierType) -> Self {
        let known = MODIFIERS
            .iter()
            .fold(ModifierType::empty(), |all, (modifier, _)| all | *modifier);
        Self {
            key: key.to_lower(),
            modifiers: modifiers & known,
        }
    }

    /// The one for the microphone, or the usual one if `text` is no use.
    pub fn microphone(text: &str) -> Self {
        Self::parse(text)
            .filter(|shortcut| !shortcut.is_taken())
            .unwrap_or_else(|| {
                Self::new(
                    Key::m,
                    ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK,
                )
            })
    }

    fn parse(text: &str) -> Option<Self> {
        let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let key = Key::from_name(parts.pop()?)?;
        let mut modifiers = ModifierType::empty();
        for part in parts {
            modifiers |= MODIFIERS.iter().find(|(_, name)| *name == part)?.0;
        }
        Some(Self::new(key, modifiers))
    }

    /// What goes to the settings file.
    pub fn to_text(self) -> String {
        self.join(self.key.name().unwrap_or_default().to_string())
    }

    /// What the player reads.
    pub fn label(self) -> String {
        let name = self.key.name().unwrap_or_default().to_string();
        let symbol = self
            .key
            .to_unicode()
            .filter(|symbol| !symbol.is_control() && !symbol.is_whitespace())
            .filter(|_| !name.starts_with("KP_"));
        self.join(match symbol {
            Some(symbol) => symbol.to_uppercase().to_string(),
            None => name.replace('_', " "),
        })
    }

    fn join(self, key: String) -> String {
        MODIFIERS
            .iter()
            .filter(|(modifier, _)| self.modifiers.contains(*modifier))
            .map(|(_, name)| name.to_string())
            .chain([key])
            .collect::<Vec<_>>()
            .join("+")
    }

    /// Presses the focused button, so it can never be a shortcut by itself.
    pub fn is_press(self) -> bool {
        (self.modifiers - ModifierType::SHIFT_MASK).is_empty()
            && matches!(self.key, Key::Return | Key::KP_Enter | Key::space)
    }

    /// Whether the app already uses it for something else.
    pub fn is_taken(self) -> bool {
        let plain = (self.modifiers - ModifierType::SHIFT_MASK).is_empty();
        let both = ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK;
        matches!(self.key, Key::Escape | Key::F9 | Key::F11)
            || self.modifiers.contains(both) && matches!(self.key, Key::x | Key::s)
            || self.is_press()
            || plain
                && matches!(
                    self.key,
                    Key::Tab | Key::ISO_Left_Tab | Key::Up | Key::Down | Key::Left | Key::Right
                )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL: ModifierType = ModifierType::CONTROL_MASK;
    const SHIFT: ModifierType = ModifierType::SHIFT_MASK;
    const NONE: ModifierType = ModifierType::empty();

    #[test]
    fn a_shortcut_survives_the_settings_file() {
        for (key, modifiers, label) in [
            (Key::M, CTRL | SHIFT, "Ctrl+Shift+M"),
            (Key::F8, NONE, "F8"),
            (Key::v, NONE, "V"),
            (Key::plus, CTRL, "Ctrl++"),
            (Key::KP_1, NONE, "KP 1"),
            (Key::ntilde, ModifierType::ALT_MASK, "Alt+Ñ"),
            (Key::space, CTRL, "Ctrl+space"),
        ] {
            let shortcut = Shortcut::new(key, modifiers);
            assert_eq!(shortcut.label(), label);
            assert!(!shortcut.is_taken(), "{label}");
            assert_eq!(Shortcut::microphone(&shortcut.to_text()), shortcut);
        }
    }

    #[test]
    fn locks_and_capitals_do_not_change_a_shortcut() {
        let pressed = Shortcut::new(Key::V, ModifierType::LOCK_MASK);
        assert_eq!(pressed, Shortcut::new(Key::v, NONE));
    }

    #[test]
    fn useless_or_taken_shortcuts_fall_back_to_the_usual_one() {
        let usual = Shortcut::new(Key::m, CTRL | SHIFT);
        for text in [
            "",
            "+",
            "Hyper+m",
            "nonsense",
            "F9",
            "Escape",
            "Ctrl+Shift+s",
            "Return",
        ] {
            assert_eq!(Shortcut::microphone(text), usual, "{text}");
        }
    }
}
