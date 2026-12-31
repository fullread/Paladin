//! Paladin is a desktop file manager for RedSea volumes.
//!
//! Windows is the verified GUI platform for Paladin 1.0. See the workspace
//! README for the status of other platforms, workflows and image formats.
//!
//! This entry point configures eframe's native window and starts [`PaladinApp`].

// Keep a console for debug diagnostics and launch release builds as Windows GUI applications.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod byte_range;
mod dialogs;
mod panels;
mod state;

use app::PaladinApp;
use eframe::egui;

const DEFAULT_WINDOW: egui::Vec2 = egui::vec2(1280.0, 800.0);
const MIN_WINDOW: egui::Vec2 = egui::vec2(760.0, 460.0);

// Older sessions can restore a small window even when saving window geometry
// is disabled. Size it once, when the monitor dimensions in points are known.
fn size_startup_window(ctx: &egui::Context) {
    let Some(monitor) = ctx.input(|i| {
        let viewport = i.viewport();
        if viewport.maximized == Some(true) || viewport.fullscreen == Some(true) {
            return None;
        }
        viewport.monitor_size
    }) else {
        return;
    };
    // Leave space for window borders, the title bar and the taskbar.
    let size = (monitor - egui::vec2(48.0, 112.0)).clamp(MIN_WINDOW, DEFAULT_WINDOW);
    if (ctx.content_rect().size() - size).length() > 1.0 {
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        let origin = (monitor - size).max(egui::Vec2::ZERO) * 0.5;
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(origin.to_pos2()));
    }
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
    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Paladin")
            .with_icon(icon)
            .with_inner_size(DEFAULT_WINDOW)
            .with_min_inner_size(MIN_WINDOW),
        persist_window: false,
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "Paladin",
        native_options,
        Box::new(|cc| Ok(Box::new(PaladinApp::new(cc)))),
    )
}
