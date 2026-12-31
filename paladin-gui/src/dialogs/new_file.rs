//! Import a host file into the current directory.
//!
//! The destination name defaults to the host filename. Compression previews
//! the archive name and, if different from the input, the expanded filename.
//! The cached size is for display only. At submission the writer validates the
//! destination and streams the current host file.

use std::fs;

use eframe::egui;
use paladin_core::compression::{unz_filename, z_filename};

use crate::state::{MountedVolume, PendingAction};

/// Render the active Add file form.
pub fn show(ctx: &egui::Context, mv: &mut MountedVolume) {
    // Defer the import until the window releases its borrow of the form.
    let mut submit = false;
    let mut cancel = false;

    {
        let PendingAction::NewFile {
            host_path,
            name,
            host_size,
            compress,
            error,
        } = mv.pending.as_mut().expect("show: no pending action")
        else {
            unreachable!("show: wrong pending variant");
        };

        egui::Window::new("Add file")
            .resizable(false)
            .collapsible(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_min_width(460.0);

                ui.label("Host file to import:");
                ui.horizontal(|ui| {
                    let display = host_path.as_ref().map_or_else(
                        || "(none selected)".to_string(),
                        |p| p.display().to_string(),
                    );
                    ui.add(
                        egui::Label::new(egui::RichText::new(display).monospace().weak())
                            .truncate(),
                    );
                });

                if ui.button("Browse...").clicked()
                    && let Some(path) = rfd::FileDialog::new().pick_file()
                {
                    if let Some(fname) = path.file_name() {
                        *name = fname.to_string_lossy().into_owned();
                    }
                    *host_size = fs::metadata(&path).ok().map(|m| m.len());
                    *host_path = Some(path);
                    *error = None;
                }

                if let Some(sz) = *host_size {
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(format!("{sz} bytes")).weak().small());
                }

                ui.add_space(10.0);

                if ui.checkbox(compress, "Compress as TempleOS .Z").changed() {
                    *error = None;
                }
                ui.label("Import filename");
                let name_resp = ui.add(
                    egui::TextEdit::singleline(name)
                        .desired_width(300.0)
                        .hint_text("filename"),
                );
                if name_resp.changed() {
                    *error = None;
                }
                if *compress && !name.is_empty() {
                    let archive_name = z_filename(name.as_bytes());
                    ui.label(format!(
                        "Stored as {}",
                        String::from_utf8_lossy(&archive_name)
                    ));
                    let expanded_name = unz_filename(&archive_name);
                    if expanded_name != name.as_bytes() {
                        ui.label(format!(
                            "Expands to “{}”",
                            String::from_utf8_lossy(expanded_name)
                        ));
                    }
                }

                if let Some(err) = error.as_ref() {
                    ui.add_space(8.0);
                    ui.colored_label(
                        egui::Color32::from_rgb(220, 90, 80),
                        format!("Error: {err}"),
                    );
                }

                ui.add_space(14.0);

                ui.horizontal(|ui| {
                    // The writer validates the target name on submission.
                    let can_submit = host_path.is_some() && !name.is_empty();
                    if ui
                        .add_enabled(can_submit, egui::Button::new("Create"))
                        .clicked()
                    {
                        submit = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
    }

    if cancel {
        mv.pending = None;
        return;
    }
    if !submit {
        return;
    }

    // Release the dialog borrow before importing into the mounted volume.
    let (host_path_val, name, compress) = {
        let Some(PendingAction::NewFile {
            host_path,
            name,
            compress,
            ..
        }) = mv.pending.as_ref()
        else {
            return;
        };
        (host_path.clone(), name.clone(), *compress)
    };

    let Some(host_path_val) = host_path_val else {
        set_pending_error(mv, "no host file selected");
        return;
    };
    if name.is_empty() {
        set_pending_error(mv, "name cannot be empty");
        return;
    }

    // Keep the form open on failure so the user can correct the input.
    match crate::app::import_host_file(
        mv,
        mv.current_dir_clus,
        name.as_bytes(),
        &host_path_val,
        compress,
    ) {
        Ok(_) => mv.pending = None,
        Err(e) => set_pending_error(mv, &e.to_string()),
    }
}

/// Show an import error in the active form.
fn set_pending_error(mv: &mut MountedVolume, msg: &str) {
    if let Some(PendingAction::NewFile { error, .. }) = mv.pending.as_mut() {
        *error = Some(msg.to_string());
    }
}
