//! Rename a selected directory record in place, retaining its slot and data.

use eframe::egui;
use paladin_core::{DirEntry, compression::has_z_suffix};

use crate::state::{MountedVolume, PendingAction};

pub(crate) fn editable_name(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(text) => text.to_owned(),
        Err(_) => raw
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn name_bytes(text: &str, hex: bool) -> Option<Vec<u8>> {
    if hex {
        text.split_ascii_whitespace()
            .map(|pair| {
                if pair.len() == 2 && pair.bytes().all(|b| b.is_ascii_hexdigit()) {
                    u8::from_str_radix(pair, 16).ok()
                } else {
                    None
                }
            })
            .collect()
    } else {
        Some(text.as_bytes().to_vec())
    }
}

pub fn show(ctx: &egui::Context, mv: &mut MountedVolume) {
    let Some(PendingAction::Rename {
        target,
        new_name,
        error,
    }) = &mut mv.pending
    else {
        return;
    };
    let hex = std::str::from_utf8(&target.entry.name).is_err();
    let mut submit = None;
    let mut cancel = false;
    egui::Modal::new(egui::Id::unique("rename_confirmation")).show(ctx, |ui| {
        ui.set_width(420.0);
        ui.heading("Rename");
        ui.label(format!("Rename {:?} to", target.entry.name_str()));
        if hex {
            ui.label("Edit the filename as space-separated hexadecimal bytes.");
        }
        ui.add_space(6.0);
        if ui
            .add(egui::TextEdit::singleline(new_name).desired_width(300.0))
            .changed()
        {
            *error = None;
        }
        let bytes = name_bytes(new_name, hex);
        let warning = bytes
            .as_deref()
            .and_then(|name| archive_rename_warning(&target.entry, name));
        if let Some(message) = warning {
            ui.add_space(8.0);
            ui.colored_label(ui.visuals().warn_fg_color, message);
            ui.label("Rename preserves the stored bytes and compression flag. Use Compress or Decompress to convert the file.");
        }
        if let Some(err) = error.as_ref() {
            ui.add_space(8.0);
            ui.colored_label(egui::Color32::from_rgb(220, 90, 80), err);
        }
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            let changed = bytes
                .as_ref()
                .is_some_and(|b| !b.is_empty() && *b != target.entry.name);
            let label = if warning.is_some() { "Rename without converting" } else { "Rename" };
            if ui
                .add_enabled(changed, egui::Button::new(label))
                .clicked()
            {
                submit = bytes;
            }
            cancel = ui.button("Cancel").clicked();
        });
    });

    if cancel {
        mv.pending = None;
    } else if let Some(bytes) = submit {
        let result = target
            .validate(&mut mv.img, mv.current_dir_clus)
            .and_then(|()| {
                mv.img
                    .rename_in_place(target.parent, &target.entry.name, &bytes)
                    .map_err(|e| e.to_string())
            });
        if result.is_ok()
            && let Some(selected) = &mut mv.selected_entry
            && selected.parent == target.parent
            && selected.index == target.index
        {
            selected.entry.name.clone_from(&bytes);
        }
        if let Some(clip) = &mut mv.clipboard
            && clip.source.parent == target.parent
            && clip.source.index == target.index
            && clip.source.name == target.entry.name
        {
            if result.is_ok() {
                clip.source_display = String::from_utf8_lossy(&bytes).into_owned();
                clip.source.name = bytes;
            } else if target.validate(&mut mv.img, target.parent).is_err() {
                // A stale target or failed rollback can invalidate a cut source.
                mv.clipboard = None;
            }
        }
        if let Err(e) = result {
            *error = Some(e);
            return;
        }
        mv.clear_preview();
        mv.pending = None;
    }
}

/// Describe how the new name changes archive recognition on disk or in preview.
fn archive_rename_warning(entry: &DirEntry, name: &[u8]) -> Option<&'static str> {
    if entry.attr.is_dir() || name.is_empty() {
        return None;
    }
    let native = has_z_suffix(name);
    let preview = entry.attr.is_compressed() || name.ends_with(b".Z");
    if native == has_z_suffix(&entry.name) && preview == entry.is_archive() {
        return None;
    }
    Some(if native {
        "TempleOS disk reads and Paladin previews will try to expand the file."
    } else if preview {
        "TempleOS disk reads will return the stored bytes. Paladin will try to expand the file for preview."
    } else {
        "TempleOS disk reads and Paladin previews will use the stored bytes."
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use paladin_core::{
        Attr,
        attr::raw::{COMPRESSED, DIR},
    };

    #[test]
    fn warning_follows_native_disk_and_paladin_preview_recognition() {
        for (old, new, attrs, warns) in [
            (b"host".as_slice(), b"host.Z".as_slice(), 0, true),
            (b"host.Z", b"host.z", 0, true),
            (b"host.Z", b"host", COMPRESSED, false),
            (b"host.Z", b"host..Z", COMPRESSED, true),
            (b"host.HC.Z", b"host.HC.z", COMPRESSED, true),
            (b"host.HC.Z", b"host..Z", 0, false),
            (b"host.HC", b"host.hc", 0, false),
            (b"folder", b"folder.HC.Z", DIR, false),
        ] {
            let entry = DirEntry {
                attr: Attr::from_raw(attrs),
                name: old.to_vec(),
                clus: 10,
                size: 32,
                datetime: [0; 8],
            };
            assert_eq!(
                archive_rename_warning(&entry, new).is_some(),
                warns,
                "{old:?} -> {new:?} with attributes {attrs:#x}"
            );
        }
    }
}
