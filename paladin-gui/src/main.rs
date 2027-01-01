//! Paladin is a desktop file manager for RedSea volumes.
//!
//! The desktop targets are Windows x64 and Debian 13 amd64 with X11 or
//! Wayland. See the workspace README for setup and supported image formats.
//!
//! This entry point configures eframe's native window and starts [`PaladinApp`].

// Keep a console for debug diagnostics and launch release builds as Windows GUI applications.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod byte_range;
mod dialogs;
#[cfg(target_os = "linux")]
mod linux_drop;
mod panels;
mod state;

use app::PaladinApp;
use eframe::egui;

const DEFAULT_WINDOW: egui::Vec2 = egui::vec2(1280.0, 800.0);
const MIN_WINDOW: egui::Vec2 = egui::vec2(760.0, 460.0);

// Wayland compositors look up the shield using the installed desktop entry.
#[cfg(target_os = "linux")]
const APP_ID: &str = "io.github.fullread.Paladin";

#[cfg(target_os = "linux")]
fn linux_viewport(viewport: egui::ViewportBuilder, wayland: bool) -> egui::ViewportBuilder {
    // Before mapping, eframe sees Wayland's integer output scale (e.g. 2 for
    // 105%). A window placed at that smaller size can grow off screen because
    // only the compositor can position it. Let winit apply the compositor's
    // bounds, then fit the splash using the actual scale. Keep X11's clamp.
    viewport
        .with_app_id(APP_ID)
        .with_clamp_size_to_monitor_size(!wayland)
}

#[cfg(test)]
fn stock_iso() -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PALADIN_ISO").map_or_else(
        || {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../Tos_distro_2017.11.20_19-52.iso")
        },
        std::path::PathBuf::from,
    );
    let present = path.is_file();
    assert!(
        present || std::env::var_os("PALADIN_REQUIRE_ORACLES").as_deref() != Some("1".as_ref()),
        "PALADIN_REQUIRE_ORACLES=1 requires fixture {}",
        path.display()
    );
    present.then_some(path)
}

fn main() -> eframe::Result<()> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/paladin-icon.png"))
        .map_err(|error| eframe::Error::AppCreation(Box::new(error)))?;
    let viewport = egui::ViewportBuilder::default()
        .with_title("Paladin")
        .with_icon(icon)
        .with_inner_size(DEFAULT_WINDOW)
        .with_min_inner_size(MIN_WINDOW);
    #[cfg(target_os = "linux")]
    let viewport = linux_viewport(
        viewport,
        ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|s| !s.is_empty())),
    );
    let native_options = eframe::NativeOptions {
        viewport,
        persist_window: false,
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "Paladin",
        native_options,
        Box::new(|cc| {
            let app = PaladinApp::new(cc);
            #[cfg(target_os = "linux")]
            let app = linux_drop::Desktop::new(app, cc);
            Ok(Box::new(app))
        }),
    )
}
