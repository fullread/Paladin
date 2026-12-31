//! Right-side preview panel for live file contents and deleted entry metadata.
//!
//! Recognized archives open expanded when decoding succeeds. A decode error
//! leaves the stored view available. Both views display up to one MiB at a
//! time. Save As can export any range of the selected representation.

use eframe::egui;
use paladin_core::{DirEntry, RedSeaImage, compression};
use std::fs::File;

use crate::state::{MountedVolume, PreviewBytes, PreviewState, PreviewView};

pub(crate) mod doldoc;

/// Maximum displayed bytes per page. Expansion can read the full stored archive.
pub const PREVIEW_BYTE_CAP: usize = 1024 * 1024;

impl PreviewBytes {
    fn matches_range(&self, skip: u64, keep: u64) -> bool {
        skip.min(self.total_size) == self.offset
            && keep.min(PREVIEW_BYTE_CAP as u64) == self.page_size
    }

    fn initial(bytes: Vec<u8>, total_size: u64) -> Self {
        Self {
            bytes,
            offset: 0,
            total_size,
            page_size: PREVIEW_BYTE_CAP as u64,
            skip_bytes: String::new(),
            max_bytes: String::new(),
            page_input: String::new(),
            range_error: None,
        }
    }
}

fn read_expanded_range(
    image: &mut RedSeaImage<File>,
    entry: &DirEntry,
    cached: Option<&PreviewBytes>,
    skip: u64,
    keep: u64,
) -> paladin_core::Result<(Vec<u8>, u64)> {
    // The decoder needs the encoded archive. Small archives are often already
    // entirely in the stored preview, even when their expansion is much larger.
    let archive;
    let input = if let Some(stored) =
        cached.filter(|s| s.offset == 0 && s.bytes.len() as u64 == s.total_size)
    {
        &stored.bytes
    } else {
        archive = image.read_file(entry)?;
        &archive
    };
    let total_size = compression::expanded_size(input)?;
    let bytes = compression::decompress_range(input, skip, keep)?;
    Ok((bytes, total_size))
}

pub(crate) fn load(mv: &mut MountedVolume, entry: &DirEntry) {
    let result = mv.preview_reader(entry).and_then(|mut stable| {
        read_preview(stable.as_mut().unwrap_or(&mut mv.img), entry).map_err(|e| e.to_string())
    });
    match result {
        Ok(preview) => {
            mv.preview = Some(preview);
            mv.preview_error = None;
        }
        Err(error) => {
            mv.preview = None;
            mv.preview_error = Some(format!("Could not preview {}: {error}", entry.name_str()));
        }
    }
}

pub(crate) fn read_preview(
    image: &mut RedSeaImage<File>,
    entry: &DirEntry,
) -> paladin_core::Result<PreviewState> {
    let bytes = image.read_file_prefix(entry, PREVIEW_BYTE_CAP as u64)?;
    let total_size = u64::try_from(entry.size).expect("read_file_prefix validated the file size");
    let stored = PreviewBytes::initial(bytes, total_size);
    let expanded = entry.is_archive().then(|| {
        read_expanded_range(image, entry, Some(&stored), 0, PREVIEW_BYTE_CAP as u64)
            .map(|(bytes, size)| PreviewBytes::initial(bytes, size))
            .map_err(|e| e.to_string())
    });
    let show_expanded = matches!(expanded, Some(Ok(_)));
    let mut preview = PreviewState {
        entry: entry.clone(),
        stored,
        expanded,
        show_expanded,
        view: PreviewView::Hex,
        save_error: None,
        document: None,
        link_error: None,
        linked_view: None,
        reset_scroll: true,
    };
    preview.select_default_view();
    Ok(preview)
}

/// Replace the displayed window only after the selected range is read successfully.
pub(crate) fn load_range(mv: &mut MountedVolume, skip: u64, keep: u64) -> Result<(), String> {
    let selected = mv
        .selected_target()
        .ok_or("Select the file again to preview its bytes.")?;
    let mut stable = mv.preview_reader(&selected.entry)?;
    let preview = mv.preview.as_mut().ok_or("Open a file preview first.")?;
    if selected.entry != preview.entry {
        return Err("The selected file changed. Open its preview again.".into());
    }
    let keep = keep.min(PREVIEW_BYTE_CAP as u64);
    let image = stable.as_mut().unwrap_or(&mut mv.img);
    let (bytes, total_size) = if preview.show_expanded {
        let cached = (!mv.read_only).then_some(&preview.stored);
        read_expanded_range(image, &selected.entry, cached, skip, keep)
    } else {
        image
            .read_file_range(&selected.entry, skip, keep)
            .map(|bytes| (bytes, preview.stored.total_size))
    }
    .map_err(|e| e.to_string())?;
    let content = preview.content_mut();
    content.bytes = bytes;
    content.offset = skip.min(total_size);
    content.total_size = total_size;
    content.page_size = keep;
    content.page_input.clear();
    content.range_error = None;
    // Document formatting describes the specific link destination. A native
    // plain-text link selects the file's encoding across all of its pages.
    if preview.linked_view == Some(PreviewView::Document) {
        preview.linked_view = None;
    }
    if preview.view == PreviewView::Document && !preview.can_render_document() {
        preview.select_default_view();
    } else if preview.view == PreviewView::Text
        && !preview.native_plain()
        && std::str::from_utf8(&preview.content().bytes).is_err()
    {
        preview.view = PreviewView::Hex;
    }
    preview.document = None;
    preview.link_error = None;
    Ok(())
}

impl PreviewState {
    fn native_plain(&self) -> bool {
        self.linked_view == Some(PreviewView::Text)
            && (self.show_expanded || self.expanded.is_none())
    }

    fn can_render_document(&self) -> bool {
        let name = &self.entry.name;
        let ends_with = |suffix: &[u8]| {
            name.len() >= suffix.len()
                && name[name.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
        };
        (self.expanded.is_none() || self.show_expanded)
            && (self.linked_view == Some(PreviewView::Document)
                || (self.content().offset == 0
                    && (ends_with(b".DD") || (self.show_expanded && ends_with(b".DD.Z")))))
    }

    fn content(&self) -> &PreviewBytes {
        if self.show_expanded
            && let Some(Ok(content)) = &self.expanded
        {
            return content;
        }
        &self.stored
    }

    fn content_mut(&mut self) -> &mut PreviewBytes {
        if self.show_expanded
            && let Some(Ok(content)) = &mut self.expanded
        {
            return content;
        }
        &mut self.stored
    }

    fn select_default_view(&mut self) {
        let bytes = &self.content().bytes;
        self.view = if let Some(view) = self
            .linked_view
            .filter(|_| self.show_expanded || self.expanded.is_none())
        {
            view
        } else if self.can_render_document() {
            PreviewView::Document
        } else if (self.show_expanded || self.expanded.is_none())
            && std::str::from_utf8(bytes).is_ok()
            && bytes.iter().any(|&b| b >= 0x20 || b == b'\n' || b == b'\t')
        {
            PreviewView::Text
        } else {
            PreviewView::Hex
        };
    }
}

/// Render the preview panel.
pub fn show(ui: &mut egui::Ui, mv: &mut MountedVolume) {
    if let Some(selection) = &mv.deleted_selection {
        render_deleted_record(ui, &selection.entry);
        return;
    }
    let Some(preview) = mv.preview.as_mut() else {
        render_empty_state(ui, mv);
        return;
    };

    if let Some(expanded) = &preview.expanded {
        if let Err(error) = expanded {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Cannot expand .Z archive: {error}"),
            );
        } else {
            let previous = preview.show_expanded;
            ui.horizontal(|ui| {
                ui.selectable_value(&mut preview.show_expanded, true, "Expanded");
                ui.selectable_value(&mut preview.show_expanded, false, "Stored archive");
            });
            if preview.show_expanded != previous {
                preview.select_default_view();
                preview.save_error = None;
                preview.link_error = None;
            }
        }
    }

    let native_plain = preview.native_plain();
    let is_utf8 = std::str::from_utf8(&preview.content().bytes).is_ok();
    let mut save_requested = false;
    ui.horizontal_wrapped(|ui| {
        if preview.can_render_document() {
            ui.selectable_value(&mut preview.view, PreviewView::Document, "Document");
        }
        ui.selectable_value(&mut preview.view, PreviewView::Hex, "Hex");
        ui.add_enabled_ui(is_utf8 || native_plain, |ui| {
            ui.selectable_value(&mut preview.view, PreviewView::Text, "Text");
        });
        let label = if preview.show_expanded {
            "Save expanded…"
        } else if preview.expanded.is_some() {
            "Save archive…"
        } else {
            "Save as…"
        };
        save_requested = ui.button(label).clicked();
    });

    ui.horizontal_wrapped(|ui| {
        ui.label("Modified");
        ui.monospace(super::display_timestamp(&preview.entry.datetime));
    });
    if let Some(error) = &preview.save_error {
        ui.colored_label(
            ui.visuals().error_fg_color,
            format!("Could not save file: {error}"),
        );
    }
    let page_input_id =
        ui.make_persistent_id(("go_to_page", preview.entry.clus, preview.show_expanded));
    let content = preview.content_mut();
    // Leave preview shortcuts with any menu or modal covering the browser.
    let shortcuts_enabled = ui.is_enabled()
        && !ui.memory(|m| {
            m.layer_ids()
                .any(|layer| layer.order == egui::Order::Foreground && m.areas().is_visible(&layer))
        });
    if shortcuts_enabled {
        focus_page_shortcut(ui, page_input_id, content);
    }
    let range_input = crate::byte_range::fields(
        ui,
        &mut content.skip_bytes,
        &mut content.max_bytes,
        &mut content.range_error,
        "Up to 1 MiB",
    );
    let range = range_input.range;
    let current_range = range
        .as_ref()
        .is_ok_and(|&(skip, keep)| content.matches_range(skip, keep));
    let apply = ui
        .horizontal_wrapped(|ui| {
            let apply = ui
                .add_enabled(range.is_ok(), egui::Button::new("Apply"))
                .clicked();
            if range.is_ok() && !current_range {
                ui.weak("Apply edits to page");
            } else {
                ui.weak("1 MiB per preview");
            }
            apply
        })
        .inner;
    let page_offset = page_navigation(
        ui,
        content,
        current_range,
        page_input_id,
        shortcuts_enabled && !range_input.has_focus,
    );
    if let Some(error) = range.as_ref().err().or(content.range_error.as_ref()) {
        ui.colored_label(ui.visuals().error_fg_color, error);
    }
    let len = content.bytes.len();
    if len == 0 {
        ui.weak(format!(
            "0 bytes at offset {} · {} bytes total",
            content.offset, content.total_size
        ));
    } else {
        let last = content.offset + len as u64 - 1;
        ui.weak(format!(
            "Offsets {}–{last} · {} bytes total",
            content.offset, content.total_size
        ));
    }
    ui.separator();

    if let Some(error) = &preview.link_error {
        ui.colored_label(ui.visuals().error_fg_color, error);
    }
    let mut link = None;
    let reset_scroll = std::mem::take(&mut preview.reset_scroll);
    ui.push_id(
        (
            preview.entry.clus,
            preview.show_expanded,
            preview.content().offset,
        ),
        |ui| match preview.view {
            PreviewView::Hex => render_hex(ui, &preview.content().bytes, preview.content().offset),
            PreviewView::Text => {
                let bytes = &preview.content().bytes;
                let text = if native_plain {
                    std::borrow::Cow::Owned(doldoc::decode(
                        bytes.split(|&b| b == 0).next().unwrap_or_default(),
                    ))
                } else {
                    String::from_utf8_lossy(bytes)
                };
                render_text(ui, &text, reset_scroll);
            }
            PreviewView::Document => {
                if preview.document.is_none() {
                    preview.document = Some(doldoc::Document::parse(&preview.content().bytes));
                }
                if let Some(document) = &mut preview.document {
                    link = document.show(ui, reset_scroll);
                }
            }
        },
    );
    if let Some(path) = link {
        if let Err(message) = doldoc::open_link(mv, &path)
            && let Some(preview) = &mut mv.preview
        {
            preview.link_error = Some(message);
        }
        return;
    }
    if (apply || page_offset.is_some())
        && let Ok((skip, keep)) = range
    {
        let result = load_range(mv, page_offset.unwrap_or(skip), keep);
        if let Some(preview) = &mut mv.preview {
            let content = preview.content_mut();
            match result {
                Ok(()) => {
                    if let Some(offset) = page_offset {
                        content.skip_bytes = offset.to_string();
                    }
                }
                Err(error) => content.range_error = Some(error),
            }
        }
        ui.ctx().request_repaint();
    }
    if save_requested {
        crate::dialogs::save_preview::open(mv);
    }
}

// ======================================================================
// Sub-views
// ======================================================================

/// Transfer focus before the range editors can receive digits typed after Ctrl+G.
fn focus_page_shortcut(ui: &egui::Ui, page_input_id: egui::Id, content: &PreviewBytes) {
    use egui::text::{CCursor, CCursorRange};

    if content.total_size == 0 || content.page_size == 0 {
        return;
    }
    let shortcut_index =
        ui.input(|input| {
            input.events.iter().position(|event| matches!(event,
            egui::Event::Key { key: egui::Key::G, pressed: true, repeat: false, modifiers, .. }
            if (modifiers.matches_exact(egui::Modifiers::CTRL) && !modifiers.mac_cmd)
                || (modifiers.matches_exact(egui::Modifiers::COMMAND) && !modifiers.ctrl)
        ))
        });
    let Some(index) = shortcut_index else { return };
    let range = crate::byte_range::parse_range(&content.skip_bytes, &content.max_bytes);
    if !range.is_ok_and(|(skip, keep)| content.matches_range(skip, keep)) {
        return;
    }
    ui.input_mut(|input| input.events.remove(index));
    let mut state = egui::TextEdit::load_state(ui.ctx(), page_input_id).unwrap_or_default();
    let end = CCursor::new(content.page_input.chars().count());
    state
        .cursor
        .set_char_range(Some(CCursorRange::two(CCursor::new(0), end)));
    state.store(ui.ctx(), page_input_id);
    ui.memory_mut(|m| m.request_focus(page_input_id));
}

fn page_navigation(
    ui: &mut egui::Ui,
    content: &mut PreviewBytes,
    current_range: bool,
    page_input_id: egui::Id,
    page_keys_enabled: bool,
) -> Option<u64> {
    let size = content.page_size;
    let (current_page, total_pages) = if size > 0 && content.total_size > 0 {
        // A manual skip can land at EOF. Use the final real page there.
        let last_byte = content.total_size - 1;
        (
            content.offset.min(last_byte) / size + 1,
            content.total_size.div_ceil(size),
        )
    } else {
        (0, 0)
    };
    let can_page = current_range && total_pages > 0;
    let destinations = [
        ("First", egui::Key::Home, 0),
        (
            "Previous",
            egui::Key::PageUp,
            content.offset.saturating_sub(size),
        ),
        (
            "Next",
            egui::Key::PageDown,
            content.offset.saturating_add(size),
        ),
        ("Last", egui::Key::End, total_pages.saturating_sub(1) * size),
    ]
    .map(|(label, key, offset)| {
        let enabled = can_page && offset != content.offset && offset < content.total_size;
        (label, key, enabled.then_some(offset))
    });
    let mut requested = None;
    ui.horizontal_wrapped(|ui| {
        for (label, key, target) in destinations {
            if ui
                .add_enabled(target.is_some(), egui::Button::new(label))
                .on_hover_text(key.name())
                .clicked()
            {
                requested = target;
            }
        }
        ui.label(format!("Page {current_page} of {total_pages}"));
    });

    let (invalid_page, page_has_focus) = ui
        .horizontal_wrapped(|ui| {
            let label = ui.label("Go to page");
            // egui releases focus on Escape before drawing widgets. Ctrl+G can also
            // have focused the field during this frame.
            let editing_page =
                ui.memory(|m| m.has_focus(page_input_id) || m.had_focus_last_frame(page_input_id));
            let cancel = page_keys_enabled
                && editing_page
                && ui.input_mut(|input| {
                    let before = input.events.len();
                    input.events.retain(|event| {
                        !matches!(
                            event,
                            egui::Event::Key {
                                key: egui::Key::Escape,
                                pressed: true,
                                modifiers: egui::Modifiers::NONE,
                                ..
                            }
                        )
                    });
                    input.events.len() < before
                });
            if cancel {
                content.page_input.clear();
                ui.memory_mut(|m| m.surrender_focus(page_input_id));
            }
            let had_focus = ui.memory(|m| m.has_focus(page_input_id));
            let input = egui::TextEdit::singleline(&mut content.page_input)
                .id(page_input_id)
                .hint_text("Page number")
                .desired_width(96.0);
            let shortcut = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::G);
            let response = ui
                .add_enabled(can_page, input)
                .labelled_by(label.id)
                .on_hover_text(format!(
                    "{} to focus, Escape to cancel",
                    ui.ctx().format_shortcut(&shortcut)
                ));
            if response.changed() {
                content.range_error = None;
            }
            let text = content.page_input.trim();
            let target = text
                .parse::<u64>()
                .ok()
                .filter(|page| (1..=total_pages).contains(page))
                .map(|page| (page - 1) * size);
            let can_jump = can_page && target.is_some_and(|offset| offset != content.offset);
            let go = ui.add_enabled(can_jump, egui::Button::new("Go")).clicked();
            let enter =
                had_focus && !response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if can_jump && (go || enter) {
                requested = target;
            }
            (
                can_page && !text.is_empty() && target.is_none(),
                response.has_focus(),
            )
        })
        .inner;
    if invalid_page {
        ui.colored_label(
            ui.visuals().error_fg_color,
            format!("Enter a page number from 1 to {total_pages}."),
        );
    }
    if requested.is_some() || !can_page || !page_keys_enabled || page_has_focus {
        return requested;
    }
    ui.input_mut(|input| {
        // Match the modifiers on the event so Shift+Home/End still select text.
        let (index, offset) = input.events.iter().enumerate().find_map(|(index, event)| {
            let egui::Event::Key {
                key,
                modifiers: egui::Modifiers::NONE,
                pressed: true,
                ..
            } = event
            else {
                return None;
            };
            let (_, _, target) = destinations.iter().find(|(_, binding, _)| binding == key)?;
            target.map(|offset| (index, offset))
        })?;
        input.events.remove(index);
        Some(offset)
    })
}

fn render_deleted_record(ui: &mut egui::Ui, entry: &DirEntry) {
    ui.heading(if entry.attr.is_dir() {
        "Deleted directory"
    } else {
        "Deleted file"
    });
    ui.separator();
    let hex_bytes = |bytes: &[u8]| {
        bytes
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    egui::ScrollArea::vertical().show(ui, |ui| {
        egui::Grid::new("deleted_record_metadata")
            .max_col_width((ui.available_width() - 90.0).max(80.0))
            .show(ui, |ui| {
                for (label, value) in [
                    ("Name", entry.name_str().into_owned()),
                    ("Name bytes", hex_bytes(&entry.name)),
                    ("Attributes", format!("{:#06x}", entry.attr.raw())),
                    ("Cluster", entry.clus.to_string()),
                    ("Stored size", format!("{} bytes", entry.size)),
                    ("Modified", super::display_timestamp(&entry.datetime)),
                    ("Date bytes", hex_bytes(&entry.datetime)),
                ] {
                    ui.label(label);
                    ui.add(
                        egui::Label::new(egui::RichText::new(value).monospace())
                            .wrap()
                            .selectable(true),
                    );
                    ui.end_row();
                }
            });
    });
}

/// Render the "no preview" banner when `mv.preview` is None. Shown
/// whenever no file is selected OR the user hasn't triggered preview
/// loading yet.
fn render_empty_state(ui: &mut egui::Ui, mv: &MountedVolume) {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.3);
        if let Some(error) = &mv.preview_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
            return;
        }
        let msg = if mv.selected_entry.is_some() {
            format!(
                "{}  double-click a file to preview",
                egui_phosphor::regular::FILE_MAGNIFYING_GLASS,
            )
        } else {
            format!("{}  no file selected", egui_phosphor::regular::FILE_DASHED,)
        };
        ui.label(egui::RichText::new(msg).weak().size(14.0));
    });
}

/// Render a hex dump of the bytes. Each row is:
/// `OFFSET  H1 H2 H3 ... H16  |ASCII|`, where non-printable ASCII
/// becomes `.` in the gutter. Uses a ScrollArea so large files stay
/// navigable without blowing out the panel height.
fn render_hex(ui: &mut egui::Ui, bytes: &[u8], start_offset: u64) {
    let font = egui::FontId::monospace(12.0);
    let row_height = ui.fonts_mut(|fonts| fonts.row_height(&font));
    ui.spacing_mut().item_spacing.y = 0.0;
    egui::ScrollArea::both()
        .auto_shrink([false, false])
        .show_rows(ui, row_height, bytes.len().div_ceil(16), |ui, rows| {
            // A MiB spans 65,536 rows. Format only the ones on screen.
            let mut out = String::with_capacity(rows.len() * 80);
            for row in rows {
                let start = row * 16;
                let chunk = &bytes[start..(start + 16).min(bytes.len())];
                let offset = start_offset + start as u64;
                out.push_str(&format!("{offset:08x}  "));

                // Hex bytes, space-separated, with an extra space at
                // the 8-byte midpoint to aid eyeballing.
                for (i, b) in chunk.iter().enumerate() {
                    if i == 8 {
                        out.push(' ');
                    }
                    out.push_str(&format!("{b:02x} "));
                }
                // Pad short final row so the ASCII gutter aligns.
                for i in chunk.len()..16 {
                    if i == 8 {
                        out.push(' ');
                    }
                    out.push_str("   ");
                }

                // ASCII gutter.
                out.push_str(" |");
                for &b in chunk {
                    out.push(if (0x20..0x7F).contains(&b) {
                        b as char
                    } else {
                        '.'
                    });
                }
                out.push_str("|\n");
            }
            out.pop(); // The last row already occupies its own line.
            ui.add(
                egui::Label::new(egui::RichText::new(out).font(font))
                    .extend()
                    .selectable(true),
            );
        });
}

/// Following a link also resets a previously visited file's scroll position.
fn link_scroll(scroll: egui::ScrollArea, reset: bool) -> egui::ScrollArea {
    if reset {
        scroll.scroll_offset(egui::Vec2::ZERO)
    } else {
        scroll
    }
}

fn render_text(ui: &mut egui::Ui, mut text: &str, reset_scroll: bool) {
    link_scroll(egui::ScrollArea::both(), reset_scroll)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // A read-only multiline TextEdit gives us selectable text
            // with soft-wrap via desired_width. TextEdit is the
            // idiomatic egui primitive for scrollable+selectable text
            // blocks; Label::new wraps poorly with ScrollArea.
            ui.add(
                egui::TextEdit::multiline(&mut text)
                    .font(egui::TextStyle::Monospace)
                    .desired_width(f32::INFINITY)
                    .desired_rows(30)
                    .code_editor(),
            );
        });
}
