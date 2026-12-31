//! Create a subdirectory and show any name or allocation error inline.

use eframe::egui;

use crate::state::{MountedVolume, PendingAction};

/// Render the active New folder form.
pub fn show(ctx: &egui::Context, mv: &mut MountedVolume) {
    let mut submit = false;
    let mut cancel = false;

    {
        let PendingAction::NewFolder { name, error } =
            mv.pending.as_mut().expect("show: no pending action")
        else {
            unreachable!("show: wrong pending variant");
        };

        egui::Window::new("New folder")
            .resizable(false)
            .collapsible(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_min_width(380.0);

                ui.label("Folder name:");
                let name_resp = ui.add(
                    egui::TextEdit::singleline(name)
                        .desired_width(300.0)
                        .hint_text("folder"),
                );
                if name_resp.changed() {
                    *error = None;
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
                    let can_submit = !name.is_empty();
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

    // Release the form borrow before creating the folder and refreshing the parent.
    let name = {
        let Some(PendingAction::NewFolder { name, .. }) = mv.pending.as_ref() else {
            return;
        };
        name.clone()
    };
    if name.is_empty() {
        set_pending_error(mv, "name cannot be empty");
        return;
    }

    let parent_clus = mv.current_dir_clus;
    match mv.img.mkdir_in_with_parent(parent_clus, name.as_bytes()) {
        Ok((new_parent, _)) => {
            crate::app::refresh_destination(mv, parent_clus, new_parent);
            mv.pending = None;
        }
        Err(e) => set_pending_error(mv, &e.to_string()),
    }
}

fn set_pending_error(mv: &mut MountedVolume, msg: &str) {
    if let Some(PendingAction::NewFolder { error, .. }) = mv.pending.as_mut() {
        *error = Some(msg.to_string());
    }
}
