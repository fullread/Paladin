//! Panels for a mounted RedSea volume.
//!
//! The tree and listing share row filtering, menus and drag handling. Panels
//! update the browsing session and queue commands for the app's update loop.

pub mod breadcrumbs;
pub mod listing;
pub mod preview;
pub mod tree;

use eframe::egui;
use paladin_core::{DirEntry, attr::raw};

use crate::app::MenuAction;
use crate::state::EntrySource;

#[derive(Clone, Copy)]
enum RowIndex {
    Live(usize),
    Deleted(usize), // Slot in the unfiltered read_dir result.
}

/// Keep the original slot identity when filtering or grouping the visible rows.
fn directory_rows(entries: &[DirEntry], show_deleted: bool) -> Vec<(&DirEntry, RowIndex)> {
    let mut rows = Vec::with_capacity(entries.len());
    for (slot, entry) in entries.iter().enumerate() {
        let index = if entry.attr.is_deleted() {
            if !show_deleted {
                continue;
            }
            RowIndex::Deleted(slot)
        } else {
            RowIndex::Live(slot)
        };
        rows.push((entry, index));
    }
    rows
}

/// Actions that use an entry as a source on a read-only mount.
fn read_only_entry_menu(ui: &mut egui::Ui, entry: Option<&DirEntry>) -> Option<MenuAction> {
    let (label, action) = match entry {
        Some(entry) if entry.attr.is_dir() => return folder_menu_items(ui, entry),
        Some(_) => ("Preview file", MenuAction::PreviewFile),
        None => ("Export current folder…", MenuAction::ExportCurrentFolder),
    };
    ui.button(label).clicked().then(|| {
        ui.close();
        action
    })
}

/// A live folder is a source for both operations in either mount mode.
fn folder_menu_items(ui: &mut egui::Ui, entry: &DirEntry) -> Option<MenuAction> {
    if !entry.is_live_child_dir() {
        return None;
    }
    if ui.button("Export folder…").clicked() {
        ui.close();
        return Some(MenuAction::ExportFolder);
    }
    compare_folder_item(ui, MenuAction::CompareFolder)
}

fn compare_folder_item(ui: &mut egui::Ui, action: MenuAction) -> Option<MenuAction> {
    ui.button("Compare with host folder…").clicked().then(|| {
        ui.close();
        action
    })
}

/// Offer the conversion that applies to this live file in either file browser.
fn conversion_menu_item(ui: &mut egui::Ui, entry: &DirEntry) -> Option<MenuAction> {
    if entry.attr.has_any(raw::DIR | raw::DELETED | raw::VOL_ID)
        || matches!(entry.name.as_slice(), b"." | b"..")
    {
        return None;
    }
    let (label, action, hint) = if entry.is_archive() {
        (
            "Decompress",
            MenuAction::Decompress,
            "Choose how many expanded bytes to keep when replacing this archive.",
        )
    } else {
        (
            "Compress",
            MenuAction::Compress,
            "Choose which bytes to archive when replacing this file with a TempleOS .Z archive.",
        )
    };
    if ui.button(label).on_hover_text(hint).clicked() {
        ui.close();
        Some(action)
    } else {
        None
    }
}

fn display_timestamp(bytes: &[u8; 8]) -> String {
    // Paladin's writer leaves the timestamp zero when it creates an entry.
    if *bytes == [0; 8] {
        "Not recorded".to_owned()
    } else {
        paladin_core::format_cdate(bytes)
    }
}

/// Keep the exact on-disk name. Allocating the payload only when a primary
/// drag starts also leaves ordinary clicks and right-click menus alone.
fn drag_entry(response: &egui::Response, parent: i64, index: usize, entry: &DirEntry) {
    if response.drag_started_by(egui::PointerButton::Primary)
        && !matches!(entry.name.as_slice(), b"." | b"..")
    {
        response.dnd_set_drag_payload(EntrySource {
            parent,
            index,
            name: entry.name.clone(),
        });
    }
}

/// All internal targets use the same typed payload, including the tree root.
/// A secondary release during a primary drag must not commit a move.
fn dropped_entry(response: &egui::Response) -> Option<EntrySource> {
    response.dnd_hover_payload::<EntrySource>()?;
    response
        .ctx
        .layer_painter(response.layer_id)
        .with_clip_rect(response.interact_rect)
        .rect_stroke(
            response.rect,
            2.0,
            response.ctx.global_style().visuals.selection.stroke,
            egui::StrokeKind::Inside,
        );
    if response
        .ctx
        .input(|i| i.pointer.button_released(egui::PointerButton::Primary))
    {
        response
            .dnd_release_payload::<EntrySource>()
            .map(|p| (*p).clone())
    } else {
        None
    }
}
