//! How to install what is missing, in the words of each distribution.

use std::path::Path;

/// Everything the app needs from GStreamer, by its Arch name.
pub const ALL: [&str; 7] = [
    "libnice",
    "gst-plugins-base",
    "gst-plugins-good",
    "gst-plugins-bad",
    "gst-plugin-pipewire",
    "gst-plugin-va",
    "gst-libav",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Manager {
    Pacman,
    Apt,
    Dnf,
}

impl Manager {
    fn installed() -> Option<Self> {
        [
            ("/usr/bin/pacman", Self::Pacman),
            ("/usr/bin/apt", Self::Apt),
            ("/usr/bin/dnf", Self::Dnf),
        ]
        .into_iter()
        .find_map(|(path, manager)| Path::new(path).exists().then_some(manager))
    }

    fn command(self) -> &'static str {
        match self {
            Self::Pacman => "sudo pacman -S --needed",
            Self::Apt => "sudo apt install",
            Self::Dnf => "sudo dnf install",
        }
    }

    fn package(self, arch_name: &'static str) -> &'static str {
        match (self, arch_name) {
            (Self::Apt, "libnice") => "gstreamer1.0-nice",
            (Self::Apt, "gst-plugins-base") => "gstreamer1.0-plugins-base",
            (Self::Apt, "gst-plugins-good") => "gstreamer1.0-plugins-good",
            (Self::Apt, "gst-plugins-bad" | "gst-plugin-va") => "gstreamer1.0-plugins-bad",
            (Self::Apt, "gst-plugin-pipewire") => "gstreamer1.0-pipewire",
            (Self::Apt, "gst-libav") => "gstreamer1.0-libav",
            (Self::Dnf, "libnice") => "libnice-gstreamer1",
            (Self::Dnf, "gst-plugins-base") => "gstreamer1-plugins-base",
            (Self::Dnf, "gst-plugins-good") => "gstreamer1-plugins-good",
            (Self::Dnf, "gst-plugins-bad" | "gst-plugin-va") => "gstreamer1-plugins-bad-free",
            (Self::Dnf, "gst-plugin-pipewire") => "pipewire-gstreamer",
            // The libavcodec of Fedora has no H.264; the one of RPM Fusion does.
            (Self::Dnf, "gst-libav") => "gstreamer1-plugin-libav libavcodec-freeworld",
            _ => arch_name,
        }
    }
}

/// The command that installs `arch_names` here. Where the package manager is
/// unknown, just the names.
pub fn install_command(arch_names: &[&'static str]) -> String {
    command_for(Manager::installed(), arch_names)
}

fn command_for(manager: Option<Manager>, arch_names: &[&'static str]) -> String {
    let Some(manager) = manager else {
        return arch_names.join(" ");
    };
    let mut names: Vec<&str> = Vec::new();
    for name in arch_names.iter().map(|name| manager.package(name)) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    format!("{} {}", manager.command(), names.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_distribution_gets_its_own_names() {
        let missing = ["gst-plugins-bad", "gst-plugin-va", "gst-libav"];
        assert_eq!(
            command_for(Some(Manager::Pacman), &missing),
            "sudo pacman -S --needed gst-plugins-bad gst-plugin-va gst-libav"
        );
        assert_eq!(
            command_for(Some(Manager::Apt), &missing),
            "sudo apt install gstreamer1.0-plugins-bad gstreamer1.0-libav"
        );
        assert_eq!(
            command_for(Some(Manager::Dnf), &missing),
            "sudo dnf install gstreamer1-plugins-bad-free gstreamer1-plugin-libav libavcodec-freeworld"
        );
        assert_eq!(command_for(None, &["libnice"]), "libnice");
    }

    #[test]
    fn no_arch_name_is_left_untranslated() {
        for manager in [Manager::Apt, Manager::Dnf] {
            for name in ALL {
                assert_ne!(manager.package(name), name, "{manager:?}");
            }
        }
    }
}
