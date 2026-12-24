//! System tray icon and context menu.
//!
//! The tray is built with a small RGBA icon generated at runtime so the
//! executable has no external image dependency. Menu identifiers are mapped
//! back to [`TrayAction`] values for the event loop.

use crate::i18n::tr;
use tray_icon::menu::{CheckMenuItem, Menu, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

const ICON_SIZE: u32 = 32;

/// Actions that can be triggered from the tray context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    /// Show or hide the main window.
    ToggleWindow,
    /// Open or close the in-page control panel.
    TogglePanel,
    /// Switch to the modern `play.xbox.com` portal.
    SwitchToPlayXbox,
    /// Switch to `www.xbox.com/play` with Better xCloud.
    SwitchToClassicBx,
    /// Toggle borderless fullscreen.
    ToggleFullscreen,
    /// Trim the working set of the process tree.
    TrimMemory,
    /// Reload the current page.
    Reload,
    /// Check for a stable release and install for the next launch.
    UpdateApp,
    /// Opt in to installing stable updates at startup.
    ToggleUpdates,
    /// Exit the application.
    Quit,
}

fn menu_entries() -> [(&'static str, &'static str, TrayAction); 9] {
    [
        (
            "toggle-window",
            tr(
                "Mostrar / ocultar ventana",
                "Show / hide window",
                "Mostrar / ocultar janela",
            ),
            TrayAction::ToggleWindow,
        ),
        (
            "toggle-panel",
            tr(
                "Mostrar / ocultar panel",
                "Show / hide panel",
                "Mostrar / ocultar painel",
            ),
            TrayAction::TogglePanel,
        ),
        (
            "switch-play",
            tr(
                "Modo Play (Xbox Cloud)",
                "Play mode (Xbox Cloud)",
                "Modo Play (Xbox Cloud)",
            ),
            TrayAction::SwitchToPlayXbox,
        ),
        (
            "switch-classic-bx",
            tr(
                "Modo clásico (Better xCloud)",
                "Classic mode (Better xCloud)",
                "Modo clássico (Better xCloud)",
            ),
            TrayAction::SwitchToClassicBx,
        ),
        (
            "toggle-fullscreen",
            tr("Pantalla completa", "Fullscreen", "Tela cheia"),
            TrayAction::ToggleFullscreen,
        ),
        (
            "trim-memory",
            tr("Liberar memoria", "Free memory", "Liberar memória"),
            TrayAction::TrimMemory,
        ),
        (
            "reload",
            tr("Recargar", "Reload", "Recarregar"),
            TrayAction::Reload,
        ),
        (
            "update-app",
            tr(
                "Actualizar The Box desde GitHub",
                "Update The Box from GitHub",
                "Atualizar o The Box pelo GitHub",
            ),
            TrayAction::UpdateApp,
        ),
        ("quit", tr("Salir", "Quit", "Sair"), TrayAction::Quit),
    ]
}

/// Owns the tray icon, its menu and the identifier-to-action mapping.
pub struct AppTray {
    _tray: TrayIcon,
    pub auto_updates: CheckMenuItem,
    _menu: Menu,
    items: Vec<MenuItem>,
    entries: Vec<(MenuId, TrayAction)>,
}

impl AppTray {
    /// Creates the tray icon and its localized context menu.
    pub fn new(auto_update: bool) -> Result<Self, String> {
        let icon = build_icon()?;
        let labels = menu_entries();

        let mut menu_items = Vec::with_capacity(labels.len());
        let mut entries = Vec::with_capacity(labels.len());

        for (id, label, action) in &labels {
            let menu_id = MenuId::new(id);
            let item = MenuItem::with_id(menu_id.clone(), label, true, None);

            entries.push((menu_id, *action));
            menu_items.push(item);
        }

        let menu = Menu::new();
        let auto_id = MenuId::new("auto-update-app");
        let auto_updates = CheckMenuItem::with_id(
            auto_id.clone(),
            tr(
                "Actualizar The Box al iniciar",
                "Update The Box at startup",
                "Atualizar o The Box ao iniciar",
            ),
            true,
            auto_update,
            None,
        );
        entries.push((auto_id, TrayAction::ToggleUpdates));
        let separator = PredefinedMenuItem::separator();

        for (index, item) in menu_items.iter().enumerate() {
            // Visually split navigation, stream mode and utility actions.
            if index == 5 {
                menu.append(&separator).map_err(|error| {
                    format!(
                        "{}: {error}",
                        tr(
                            "No se pudo crear el menú",
                            "Could not create menu",
                            "Não foi possível criar o menu"
                        )
                    )
                })?;
            }

            if index == labels.len() - 1 {
                menu.append(&auto_updates).map_err(|e| e.to_string())?;
            }
            menu.append(item).map_err(|error| {
                format!(
                    "{}: {error}",
                    tr(
                        "No se pudo crear el menú",
                        "Could not create menu",
                        "Não foi possível criar o menu"
                    )
                )
            })?;
        }

        let tray = TrayIconBuilder::new()
            .with_tooltip("The Box")
            .with_icon(icon)
            .with_menu(Box::new(menu.clone()))
            .build()
            .map_err(|error| {
                format!(
                    "{}: {error}",
                    tr(
                        "No se pudo crear el icono de bandeja",
                        "Could not create tray icon",
                        "Não foi possível criar o ícone da bandeja"
                    )
                )
            })?;

        Ok(Self {
            _tray: tray,
            auto_updates,
            _menu: menu,
            items: menu_items,
            entries,
        })
    }

    pub fn refresh_language(&self) {
        for (item, (_, label, _)) in self.items.iter().zip(menu_entries()) {
            item.set_text(label);
        }
        self.auto_updates.set_text(tr(
            "Actualizar The Box al iniciar",
            "Update The Box at startup",
            "Atualizar o The Box ao iniciar",
        ));
    }

    /// Maps a menu identifier emitted by `tray_icon` to its action.
    pub fn match_menu_id(&self, id: &MenuId) -> Option<TrayAction> {
        self.entries
            .iter()
            .find(|(menu_id, _)| menu_id == id)
            .map(|(_, action)| *action)
    }
}

/// Generates a 32x32 RGBA icon: Xbox-green disc with a white play triangle.
fn build_icon() -> Result<Icon, String> {
    let rgba = icon_rgba();
    Icon::from_rgba(rgba, ICON_SIZE, ICON_SIZE).map_err(|error| {
        format!(
            "{}: {error}",
            tr("Icono inválido", "Invalid icon", "Ícone inválido")
        )
    })
}

/// Renders the tray icon pixels as a flat RGBA buffer.
fn icon_rgba() -> Vec<u8> {
    let size = ICON_SIZE;
    let mut rgba = vec![0u8; (size * size * 4) as usize];

    let center = (size as f32 - 1.0) / 2.0;
    let radius = center;

    // Play triangle vertices inset from the disc edge.
    let triangle = [(12.0f32, 9.0f32), (12.0, 23.0), (24.0, 16.0)];

    const GREEN: [f32; 3] = [0x10 as f32, 0x7C as f32, 0x10 as f32];
    const WHITE: [f32; 3] = [0xF5 as f32, 0xF5 as f32, 0xF5 as f32];
    const SAMPLES: u32 = 4;
    const SAMPLE_COUNT: f32 = (SAMPLES * SAMPLES) as f32;

    for y in 0..size {
        for x in 0..size {
            let mut disc_samples = 0u32;
            let mut triangle_samples = 0u32;

            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let px = x as f32 + (sx as f32 + 0.5) / SAMPLES as f32;
                    let py = y as f32 + (sy as f32 + 0.5) / SAMPLES as f32;

                    let dx = px - center;
                    let dy = py - center;

                    if dx * dx + dy * dy <= radius * radius {
                        disc_samples += 1;

                        if point_in_triangle((px, py), triangle) {
                            triangle_samples += 1;
                        }
                    }
                }
            }

            let disc_coverage = disc_samples as f32 / SAMPLE_COUNT;
            let triangle_coverage = if disc_samples == 0 {
                0.0
            } else {
                triangle_samples as f32 / disc_samples as f32
            };

            let index = ((y * size + x) * 4) as usize;

            if disc_coverage <= 0.0 {
                continue;
            }

            for channel in 0..3 {
                let color =
                    GREEN[channel] * (1.0 - triangle_coverage) + WHITE[channel] * triangle_coverage;
                rgba[index + channel] = color.round().clamp(0.0, 255.0) as u8;
            }

            rgba[index + 3] = (disc_coverage * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }

    rgba
}

/// Point-in-triangle test using the barycentric sign method.
fn point_in_triangle(point: (f32, f32), vertices: [(f32, f32); 3]) -> bool {
    let (px, py) = point;
    let (ax, ay) = vertices[0];
    let (bx, by) = vertices[1];
    let (cx, cy) = vertices[2];

    let d1 = (px - bx) * (ay - by) - (ax - bx) * (py - by);
    let d2 = (px - cx) * (by - cy) - (bx - cx) * (py - cy);
    let d3 = (px - ax) * (cy - ay) - (cx - ax) * (py - ay);

    let has_negative = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_positive = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;

    !(has_negative && has_positive)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(rgba: &[u8], x: u32, y: u32) -> [u8; 4] {
        let index = ((y * ICON_SIZE + x) * 4) as usize;
        [
            rgba[index],
            rgba[index + 1],
            rgba[index + 2],
            rgba[index + 3],
        ]
    }

    #[test]
    fn icon_has_expected_dimensions() {
        assert_eq!(icon_rgba().len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
    }

    #[test]
    fn icon_corners_are_transparent() {
        let rgba = icon_rgba();

        for (x, y) in [
            (0, 0),
            (ICON_SIZE - 1, 0),
            (0, ICON_SIZE - 1),
            (ICON_SIZE - 1, ICON_SIZE - 1),
        ] {
            assert_eq!(pixel(&rgba, x, y)[3], 0);
        }
    }

    #[test]
    fn icon_center_is_opaque_and_light() {
        let rgba = icon_rgba();
        let center = pixel(&rgba, ICON_SIZE / 2, ICON_SIZE / 2);

        assert_eq!(center[3], 255);
        assert!(center[0] > 200 && center[1] > 200 && center[2] > 200);
    }

    #[test]
    fn icon_edge_is_green() {
        let rgba = icon_rgba();
        let edge = pixel(&rgba, 1, ICON_SIZE / 2);

        assert_eq!(edge[3], 255);
        assert_eq!([edge[0], edge[1], edge[2]], [0x10, 0x7C, 0x10]);
    }

    #[test]
    fn triangle_test_accepts_inside_and_rejects_outside() {
        let triangle = [(0.0, 0.0), (0.0, 10.0), (10.0, 5.0)];

        assert!(point_in_triangle((2.0, 5.0), triangle));
        assert!(!point_in_triangle((9.0, 9.0), triangle));
    }
}
