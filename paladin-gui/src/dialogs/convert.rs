//! Select the stored or expanded bytes to keep when replacing a file in the image.

use eframe::egui;
use paladin_core::FileConversion;

use crate::state::{MountedVolume, PendingAction};

pub fn open(mv: &mut MountedVolume, conversion: FileConversion) {
    if let Some(target) = mv.selected_target() {
        mv.pending = Some(PendingAction::Convert {
            target,
            conversion,
            skip_bytes: String::new(),
            max_bytes: String::new(),
            error: None,
        });
    } else if mv.selected_entry.is_some() {
        mv.pending = Some(PendingAction::ConversionError {
            title: "Could not open file",
            message: "Could not read the selected file. Select it again.".into(),
        });
    }
}

pub fn show(ctx: &egui::Context, mv: &mut MountedVolume) {
    let Some(PendingAction::Convert {
        target,
        conversion,
        skip_bytes,
        max_bytes,
        error,
    }) = &mut mv.pending
    else {
        return;
    };
    let (action, kind) = match conversion {
        FileConversion::Compress => ("Compress", "stored"),
        FileConversion::Decompress => ("Decompress", "expanded"),
    };
    let mut submit = None;
    let mut cancel = false;
    egui::Modal::new(egui::Id::unique("convert_file")).show(ctx, |ui| {
        ui.set_width(420.0);
        ui.heading(format!("{action} file"));
        ui.label(format!("Choose which {kind} bytes to keep from {:?}.", target.entry.name_str()));
        ui.add_space(6.0);
        let range = crate::byte_range::fields(ui, skip_bytes, max_bytes, error, "All remaining bytes").range;
        ui.add_space(6.0);
        ui.label("Leave both fields blank to convert the whole file. Conversion replaces the file in the image and discards bytes outside the range.");
        if let Some(message) = range.as_ref().err().or(error.as_ref()) {
            ui.colored_label(ui.visuals().error_fg_color, message);
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if ui.add_enabled(range.is_ok(), egui::Button::new(action)).clicked() {
                submit = range.ok();
            }
            cancel = ui.button("Cancel").clicked();
        });
    });

    if cancel {
        mv.pending = None;
        return;
    }
    let Some((skip, keep)) = submit else { return };
    // Recheck the captured directory slot before the name-based writer lookup.
    let result = target
        .validate(&mut mv.img, mv.current_dir_clus)
        .and_then(|()| {
            mv.img
                .convert_file_range_in(target.parent, &target.entry.name, *conversion, skip, keep)
                .map_err(|e| e.to_string())
        });
    let converted = match result {
        Ok(file) => file,
        Err(reason) => {
            *error = Some(format!("{}: {reason}", target.entry.name_str()));
            return;
        }
    };
    if let Some(clip) = &mut mv.clipboard
        && clip.source.parent == target.parent
        && clip.source.index == target.index
        && clip.source.name == target.entry.name
    {
        clip.source_display = String::from_utf8_lossy(&converted.name).into_owned();
        clip.source.name.clone_from(&converted.name);
    }
    let selected = mv.selected_entry.as_ref() == Some(target);
    let (parent, slot) = (target.parent, target.index);
    mv.pending = None;
    if selected {
        let was_previewed = mv.preview.is_some() || mv.preview_error.is_some();
        mv.clear_selection();
        if let Ok(entries) = mv.img.read_dir(parent)
            && let Some(entry) = entries.get(slot)
            && !entry.attr.is_deleted()
            && entry.name == converted.name
        {
            mv.select_live(slot, entry);
            if was_previewed {
                crate::panels::preview::load(mv, entry);
            }
        }
    }
}
