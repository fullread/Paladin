//! Current directory listing with names, sizes, attributes and dates.
//!
//! Click a live directory to enter it or double-click a file for a preview.
//! On writable mounts, drag an entry to a directory to move it.

use eframe::egui;
use egui_extras::{Column, TableBuilder};
use paladin_core::{Attr, DirEntry};

use super::{RowIndex, directory_rows};
use crate::app::MenuAction;
use crate::state::{BreadcrumbEntry, MountedVolume};

/// Read the directory on every frame so the listing reflects edits and can
/// clear a stale selection before dispatching row actions.
pub fn show(ui: &mut egui::Ui, mv: &mut MountedVolume) {
    // A failed read invalidates selection even when the mount itself remains open.
    let entries = match mv.img.read_dir(mv.current_dir_clus) {
        Ok(v) => v,
        Err(e) => {
            mv.clear_selection();
            ui.colored_label(
                egui::Color32::from_rgb(220, 80, 80),
                format!("Failed to read directory: {e}"),
            );
            return;
        }
    };

    let rows = directory_rows(&entries, mv.show_deleted);

    if mv.selected_entry.as_ref().is_some_and(|target| {
        entries
            .get(target.index)
            .is_none_or(|entry| !mv.is_live_selected(mv.current_dir_clus, target.index, entry))
    }) || mv.deleted_selection.as_ref().is_some_and(|selection| {
        !mv.show_deleted
            || selection.parent != mv.current_dir_clus
            || entries.get(selection.index) != Some(&selection.entry)
    }) {
        mv.clear_selection();
    }

    // Cover the entire empty listing, including the banner, with one target.
    if rows.is_empty() {
        let (rect, response) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click());
        ui.painter().text(
            egui::pos2(rect.center().x, rect.top() + rect.height() * 0.3),
            egui::Align2::CENTER_CENTER,
            format!("{}  empty directory", egui_phosphor::regular::FOLDER_OPEN),
            egui::FontId::proportional(16.0),
            ui.visuals().weak_text_color(),
        );
        listing_background(&response, mv);
        return;
    }

    // Defer row actions until the table releases its borrows.
    let mut clicked_row = None;
    let mut double_clicked_row = None;
    let mut deleted_row = None;
    let mut secondary_clicked_row = None;
    // Apply a row's menu action after its right-click has updated the selection.
    let mut context_menu_action: Option<MenuAction> = None;
    let mut drop_into_row = None;
    let clipboard_present = mv.clipboard.is_some();

    let mut table = TableBuilder::new(ui);
    if let Some(row) = mv.reveal_listing_row.take() {
        table = table.scroll_to_row(row, Some(egui::Align::Center));
    }
    table
        .striped(true)
        .resizable(true)
        // Drag initiation and ordinary clicks share the same row response.
        .sense(egui::Sense::click_and_drag())
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .column(Column::auto().at_least(260.0)) // Name
        .column(Column::auto()) // Size
        .column(Column::auto()) // Attrs
        .column(Column::remainder().at_least(150.0)) // Date
        .header(22.0, |mut header| {
            header.col(|ui| {
                ui.strong("Name");
            });
            header.col(|ui| {
                ui.strong("Size");
            });
            header.col(|ui| {
                ui.strong("Attrs");
            });
            header.col(|ui| {
                ui.strong("Date");
            });
        })
        .body(|body| {
            body.rows(22.0, rows.len(), |mut row| {
                let (entry, row_index) = rows[row.index()];
                row.set_selected(match row_index {
                    RowIndex::Live(slot) => mv.is_live_selected(mv.current_dir_clus, slot, entry),
                    RowIndex::Deleted(index) => mv.is_deleted_selected(mv.current_dir_clus, index),
                });

                // Keep the same click/drag sense across modifier transitions:
                // egui hit-tests the previous frame's widgets. While idle the
                // label still paints selected text, so Ctrl+C works after Alt
                // is released. Only Alt+primary drag starts a text selection.
                let mut name_response = None;
                row.col(|ui| {
                    let icon = entry_icon(&entry.attr);
                    let name = entry.name_str();
                    if entry.attr.is_deleted() {
                        name_response = Some(
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(format!("{icon}  {name} [deleted]")).weak(),
                                )
                                .extend()
                                .sense(egui::Sense::click())
                                .selectable(false),
                            ),
                        );
                        return;
                    }
                    let select_text =
                        mv.read_only || ui.input(|i| i.modifiers.alt || !i.pointer.primary_down());
                    let response = ui.add(
                        egui::Label::new(format!("{icon}  {name}"))
                            .extend()
                            .sense(egui::Sense::click_and_drag())
                            .selectable(select_text),
                    );
                    name_response = Some(if mv.read_only {
                        response
                    } else {
                        response.on_hover_text("Drag to move · Alt+drag to select text")
                    });
                });

                row.col(|ui| {
                    if entry.attr.is_dir() {
                        ui.weak("—");
                    } else {
                        ui.monospace(format_size(entry.size));
                    }
                });
                row.col(|ui| {
                    ui.monospace(format_attrs(&entry.attr));
                });
                row.col(|ui| {
                    ui.monospace(super::display_timestamp(&entry.datetime));
                });

                // Combine the name label with the rest of the row for pointer interactions.
                let mut row_resp = row.response();
                if let Some(response) = name_response {
                    row_resp |= response;
                }
                let slot = match row_index {
                    RowIndex::Live(slot) => slot,
                    RowIndex::Deleted(index) => {
                        if row_resp.clicked()
                            || row_resp.double_clicked()
                            || row_resp.secondary_clicked()
                        {
                            deleted_row = Some((index, entry));
                        }
                        return;
                    }
                };
                if !mv.read_only
                    && entry.attr.is_dir()
                    && !matches!(entry.name.as_slice(), b"." | b"..")
                {
                    crate::app::transfer::host_target(&row_resp, entry.clus, &entry.name_str());
                }
                if row_resp.clicked() {
                    clicked_row = Some((slot, entry));
                }
                if row_resp.double_clicked() {
                    double_clicked_row = Some(entry);
                }
                if row_resp.secondary_clicked() {
                    secondary_clicked_row = Some((slot, entry));
                }

                if !mv.read_only && !row_resp.ctx.input(|i| i.modifiers.alt) {
                    super::drag_entry(&row_resp, mv.current_dir_clus, slot, entry);
                }
                if !mv.read_only
                    && entry.attr.is_dir()
                    && let Some(payload) = super::dropped_entry(&row_resp)
                {
                    let destination = if entry.name == b".." {
                        // TempleOS can leave `..` pointing to a parent's former cluster.
                        mv.breadcrumbs
                            .iter()
                            .nth_back(1)
                            .map_or(mv.img.boot().root_clus, |parent| parent.clus)
                    } else {
                        entry.clus
                    };
                    drop_into_row = Some((payload, destination));
                }

                // Capture the slot together with the action so the menu acts on this row.
                row_resp.context_menu(|ui| {
                    // The selection is updated after table rendering. Build this menu
                    // from the row under the pointer.
                    let selection =
                        (!matches!(entry.name.as_slice(), b"." | b"..")).then_some(entry);
                    render_context_menu(
                        ui,
                        selection,
                        mv.read_only,
                        clipboard_present,
                        &mut context_menu_action,
                    );
                    if context_menu_action.is_some() {
                        secondary_clicked_row = Some((slot, entry));
                    }
                });
            });
        });

    // Unoccupied space targets the directory displayed by this listing.
    let remaining = ui.available_size_before_wrap();
    if remaining.y > 0.0 {
        let (_, response) = ui.allocate_exact_size(remaining, egui::Sense::click());
        listing_background(&response, mv);
    }

    // Apply row interactions after the table closure has released borrows.
    if let Some((index, entry)) = deleted_row {
        mv.select_deleted(mv.current_dir_clus, index, entry.clone());
    }
    if let Some((idx, entry)) = clicked_row {
        if entry.attr.is_dir() {
            // Both child directories and `..` take a single click.
            if entry.name.as_slice() == b".." {
                pop_breadcrumb(mv);
            } else {
                navigate_into(mv, entry);
            }
        } else {
            // Double-clicking a file also requests a preview below.
            mv.select_live(idx, entry);
        }
    }

    if let Some((idx, entry)) = secondary_clicked_row {
        // The structural parent entry is a navigation target, never a mutable
        // selection (including for keyboard shortcuts after a right-click).
        if matches!(entry.name.as_slice(), b"." | b"..") {
            mv.clear_selection();
        } else {
            mv.select_live(idx, entry);
        }
    }

    // The command handler reads the selection made above.
    if let Some(action) = context_menu_action {
        mv.pending_panel_action = Some(action);
    }
    if let Some(entry) = double_clicked_row
        && !entry.attr.is_dir()
    {
        super::preview::load(mv, entry);
    }

    if let Some((payload, dst_clus)) = drop_into_row {
        crate::app::dispatch_drop(mv, payload, dst_clus);
    }
}

fn listing_background(response: &egui::Response, mv: &mut MountedVolume) {
    let mut action = None;
    response.context_menu(|ui| {
        let selection = mv.selected_target();
        let entry = selection.as_ref().map(|target| &target.entry);
        render_context_menu(ui, entry, mv.read_only, mv.clipboard.is_some(), &mut action);
    });
    if let Some(action) = action {
        mv.pending_panel_action = Some(action);
    }
    if !mv.read_only
        && let Some(payload) = super::dropped_entry(response)
    {
        crate::app::dispatch_drop(mv, payload, mv.current_dir_clus);
    }
}

// ======================================================================
// Helpers
// ======================================================================

/// Pick an icon glyph for a directory entry based on its attributes.
fn entry_icon(attr: &Attr) -> &'static str {
    if attr.is_dir() {
        egui_phosphor::regular::FOLDER
    } else if attr.is_compressed() {
        egui_phosphor::regular::FILE_ZIP
    } else {
        egui_phosphor::regular::FILE
    }
}

/// Format a file size as a human-readable string. ASCII-only.
fn format_size(bytes: i64) -> String {
    if bytes < 0 {
        return format!("{bytes}");
    }
    // The scaled display rounds to one or two decimal places. Converting a
    // large integer to floating point here never affects the stored size.
    #[allow(clippy::cast_precision_loss)]
    let b = bytes as f64;
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    if b < KB {
        format!("{bytes}")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.2} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

/// Format an attribute bitfield as a compact string of flag indicators.
/// Single-letter codes: D=dir, R=read-only, H=hidden, S=system,
/// A=archive, C=compressed, T=contiguous, X=deleted, M=resident, F=fixed.
/// Unset flags render as `·` (middle dot) for column alignment.
fn format_attrs(attr: &Attr) -> String {
    let raw = attr.raw();
    let mut s = String::with_capacity(10);
    s.push(flag_char(raw, 0x0010, 'D')); // DIR
    s.push(flag_char(raw, 0x0001, 'R')); // READ_ONLY
    s.push(flag_char(raw, 0x0002, 'H')); // HIDDEN
    s.push(flag_char(raw, 0x0004, 'S')); // SYSTEM
    s.push(flag_char(raw, 0x0020, 'A')); // ARCHIVE
    s.push(flag_char(raw, 0x0400, 'C')); // COMPRESSED
    s.push(flag_char(raw, 0x0800, 'T')); // CONTIGUOUS
    s.push(flag_char(raw, 0x0100, 'X')); // DELETED
    s.push(flag_char(raw, 0x0200, 'M')); // RESIDENT
    s.push(flag_char(raw, 0x1000, 'F')); // FIXED
    s
}

/// Per-flag helper: either the flag's letter or the unset placeholder.
const fn flag_char(raw: u16, mask: u16, set: char) -> char {
    if raw & mask != 0 { set } else { '·' }
}

// ======================================================================
// Navigation
// ======================================================================

/// Descend into a subdirectory. Appends a breadcrumb, updates
/// `current_dir_clus`, clears selection and preview.
fn navigate_into(mv: &mut MountedVolume, entry: &DirEntry) {
    let name = String::from_utf8_lossy(&entry.name).into_owned();
    mv.breadcrumbs.push(BreadcrumbEntry {
        name,
        clus: entry.clus,
    });
    mv.current_dir_clus = entry.clus;
    mv.clear_selection();
}

/// Clicking `..` follows the breadcrumb trail up to, but never above, the root.
fn pop_breadcrumb(mv: &mut MountedVolume) {
    if mv.breadcrumbs.len() > 1 {
        mv.breadcrumbs.pop();
        mv.current_dir_clus = mv
            .breadcrumbs
            .last()
            .expect("breadcrumb trail has at least root after pop check")
            .clus;
        mv.clear_selection();
    }
}

// Context menus

/// Rows and empty space share the same menu. Disabled actions use
/// `on_disabled_hover_text` so their explanations remain accessible.
fn render_context_menu(
    ui: &mut egui::Ui,
    selection: Option<&DirEntry>,
    read_only: bool,
    clipboard_present: bool,
    out: &mut Option<MenuAction>,
) {
    if read_only {
        *out = super::read_only_entry_menu(ui, selection);
        return;
    }
    let has_selection = selection.is_some();
    let is_dir = selection.is_some_and(|e| e.attr.is_dir());

    // --- Rename ---
    let rename_label = if !has_selection {
        "Rename..."
    } else if is_dir {
        "Rename folder..."
    } else {
        "Rename file..."
    };
    let mut resp = ui.add_enabled(has_selection, egui::Button::new(rename_label));
    if !has_selection {
        resp = resp.on_disabled_hover_text("select an entry first");
    }
    if resp.clicked() {
        *out = Some(MenuAction::Rename);
        ui.close();
    }

    // --- Delete ---
    let delete_label = if !has_selection {
        "Delete"
    } else if is_dir {
        "Delete folder"
    } else {
        "Delete file"
    };
    let mut resp = ui.add_enabled(has_selection, egui::Button::new(delete_label));
    if !has_selection {
        resp = resp.on_disabled_hover_text("select an entry first");
    }
    if resp.clicked() {
        *out = Some(MenuAction::Delete);
        ui.close();
    }

    if let Some(action) = selection.and_then(|entry| super::folder_menu_items(ui, entry)) {
        *out = Some(action);
    }
    if let Some(action) = selection.and_then(|entry| super::conversion_menu_item(ui, entry)) {
        *out = Some(action);
    }

    ui.separator();

    // --- Cut ---
    let mut resp = ui.add_enabled(has_selection, egui::Button::new("Cut"));
    if !has_selection {
        resp = resp.on_disabled_hover_text("select an entry first");
    }
    if resp.clicked() {
        *out = Some(MenuAction::Cut);
        ui.close();
    }

    // --- Copy ---
    let resp = ui
        .add_enabled(has_selection, egui::Button::new("Copy"))
        .on_disabled_hover_text("select an entry first");
    if resp.clicked() {
        *out = Some(MenuAction::Copy);
        ui.close();
    }

    // --- Paste ---
    let mut resp = ui.add_enabled(clipboard_present, egui::Button::new("Paste"));
    if !clipboard_present {
        resp = resp.on_disabled_hover_text("clipboard is empty — Cut or Copy something first");
    }
    if resp.clicked() {
        *out = Some(MenuAction::Paste);
        ui.close();
    }

    ui.separator();

    // --- New File / New Folder ---
    // Always enabled; these don't depend on selection. Putting them
    // in the context menu means the user can right-click anywhere
    // (including empty space when no selection exists) and create
    // new entries without needing to navigate to the menu bar.
    if ui.button("New File...").clicked() {
        *out = Some(MenuAction::NewFile);
        ui.close();
    }
    if ui.button("New Folder...").clicked() {
        *out = Some(MenuAction::NewFolder);
        ui.close();
    }
}

// ======================================================================
// Tests
// ======================================================================

#[cfg(test)]
mod tests {
    use super::{flag_char, format_size};

    #[test]
    fn size_formatting_boundaries() {
        assert_eq!(format_size(0), "0");
        assert_eq!(format_size(1023), "1023");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1_048_576), "1.00 MB");
        assert_eq!(format_size(1_073_741_824), "1.00 GB");
    }

    #[test]
    fn size_formatting_negative() {
        assert_eq!(format_size(-1), "-1");
    }

    #[test]
    fn flag_char_set_and_unset() {
        assert_eq!(flag_char(0x0010, 0x0010, 'D'), 'D');
        assert_eq!(flag_char(0x0000, 0x0010, 'D'), '·');
        assert_eq!(flag_char(0x0030, 0x0010, 'D'), 'D');
        assert_eq!(flag_char(0x0030, 0x0020, 'A'), 'A');
        assert_eq!(flag_char(0x0030, 0x0100, 'X'), '·');
    }
}
