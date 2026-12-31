//! Export stored or expanded preview bytes to a host file.

use std::path::{Path, PathBuf};

use eframe::egui;
use paladin_core::compression;

use crate::state::{MountedVolume, PendingAction};

pub fn open(mv: &mut MountedVolume) {
    let selected = mv.selected_target();
    let Some(preview) = &mut mv.preview else {
        return;
    };
    let Some(target) = selected.filter(|selected| selected.entry == preview.entry) else {
        preview.save_error =
            Some("The selected file changed. Open its preview again before saving.".into());
        return;
    };
    preview.save_error = None;
    mv.pending = Some(PendingAction::SavePreview {
        target,
        expanded: preview.show_expanded,
        skip_bytes: String::new(),
        max_bytes: String::new(),
        error: None,
    });
}

fn suggested_filename(name: &[u8], expanded: bool) -> String {
    let name = if expanded {
        compression::unz_filename(name)
    } else {
        name
    };
    // Volume names can contain characters interpreted as host paths.
    let name = String::from_utf8_lossy(name).replace(['/', '\\', ':'], "_");
    if matches!(name.as_str(), "" | "." | "..") {
        "file".into()
    } else {
        name
    }
}

pub(crate) fn save_to(
    mv: &mut MountedVolume,
    destination: &Path,
    skip: u64,
    keep: u64,
) -> Result<u64, String> {
    let selected = mv.selected_target();
    let Some(PendingAction::SavePreview {
        target, expanded, ..
    }) = &mv.pending
    else {
        return Err("Open Save As from the file preview.".into());
    };
    // Read the captured slot only if it still identifies the same live selection.
    if selected.as_ref() != Some(target) {
        return Err("The selected file changed. Cancel and open its preview again.".into());
    }
    let mut stable = mv.preview_reader(&target.entry)?;
    stable
        .as_mut()
        .unwrap_or(&mut mv.img)
        .export_file_range(&target.entry, destination, *expanded, skip, keep)
        .map_err(|err| err.to_string())
}

pub fn show(
    ctx: &egui::Context,
    mv: &mut MountedVolume,
    choose_path: impl FnOnce(&str) -> Option<PathBuf>,
) {
    let Some(PendingAction::SavePreview {
        target,
        expanded,
        skip_bytes,
        max_bytes,
        error,
    }) = &mut mv.pending
    else {
        return;
    };
    let mut submit = None;
    let mut cancel = false;
    egui::Modal::new(egui::Id::unique("save_preview")).show(ctx, |ui| {
        ui.set_width(420.0);
        ui.heading("Save preview as");
        let kind = if *expanded { "expanded" } else { "stored" };
        ui.label(format!(
            "Export {kind} bytes from {:?} to a host file.",
            target.entry.name_str()
        ));
        ui.add_space(6.0);
        let range =
            crate::byte_range::fields(ui, skip_bytes, max_bytes, error, "All remaining bytes")
                .range;
        ui.add_space(6.0);
        ui.label("Leave both fields blank to save the whole file.");
        if let Some(message) = range.as_ref().err().or(error.as_ref()) {
            ui.colored_label(ui.visuals().error_fg_color, message);
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(range.is_ok(), egui::Button::new("Save as…"))
                .clicked()
            {
                submit = range.ok();
            }
            cancel = ui.button("Cancel").clicked();
        });
    });
    if cancel {
        mv.pending = None;
    } else if let Some((skip, keep)) = submit
        && let Some(path) = choose_path(&suggested_filename(&target.entry.name, *expanded))
    {
        match save_to(mv, &path, skip, keep) {
            Ok(_) => mv.pending = None,
            Err(reason) => {
                if let Some(PendingAction::SavePreview { error, .. }) = &mut mv.pending {
                    *error = Some(reason);
                }
            }
        }
    }
}
