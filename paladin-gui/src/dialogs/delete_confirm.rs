//! Confirm removal of the specific live file or folder selected by the user.

use eframe::egui;

use crate::state::{MountedVolume, PendingAction};

pub fn show(ctx: &egui::Context, mv: &mut MountedVolume) {
    let Some(PendingAction::DeleteConfirm {
        target,
        live_child_count,
        error,
    }) = &mv.pending
    else {
        return;
    };
    let is_dir = target.entry.attr.is_dir();
    let recursive = live_child_count.is_some_and(|n| n > 0);
    let title = if !is_dir {
        "Delete file?"
    } else if recursive {
        "Delete folder and contents?"
    } else {
        "Delete folder?"
    };

    let mut confirm = false;
    let mut cancel = false;
    egui::Modal::new(egui::Id::unique("delete_confirmation")).show(ctx, |ui| {
        ui.set_width(460.0);
        ui.heading(title);
        ui.label(format!("Delete {:?}?", target.entry.name_str()));
        ui.add_space(6.0);
        let caveat = match (is_dir, live_child_count) {
            (false, _) => "Paladin will mark the file deleted. Its sectors stay allocated.".into(),
            (true, Some(0)) => "Paladin will mark this empty folder deleted. Its sectors stay allocated.".into(),
            (true, Some(n)) => format!(
                "This folder contains {n} item{}. Paladin will mark the folder and all its descendants deleted. Their sectors stay allocated. Paladin cannot undo this action.",
                if *n == 1 { "" } else { "s" },
            ),
            (true, None) => "The folder contents could not be read. Cancel and reopen the confirmation to retry.".into(),
        };
        ui.label(egui::RichText::new(caveat).weak().small());
        if let Some(err) = error {
            ui.add_space(8.0);
            ui.colored_label(egui::Color32::from_rgb(220, 90, 80), err);
        }
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            let label = if recursive { "Delete all" } else { "Delete" };
            let button = egui::Button::new(egui::RichText::new(label).color(egui::Color32::from_rgb(220, 90, 80)));
            confirm = ui.add_enabled(live_child_count.is_some(), button).clicked();
            cancel = ui.button("Cancel").clicked();
        });
    });

    if cancel {
        mv.pending = None;
    } else if confirm {
        submit(mv);
    }
}

fn submit(mv: &mut MountedVolume) {
    let Some(PendingAction::DeleteConfirm {
        target,
        live_child_count: Some(count),
        error,
    }) = &mut mv.pending
    else {
        return;
    };

    let result = target
        .validate(&mut mv.img, mv.current_dir_clus)
        .and_then(|()| {
            if target.entry.attr.is_dir() {
                if mv
                    .img
                    .count_live_children(target.entry.clus)
                    .map_err(|e| e.to_string())?
                    != *count
                {
                    return Err(
                        "The folder contents changed. Cancel and review the folder again.".into(),
                    );
                }
                // Even an empty folder's parent record can be reachable via two paths.
                mv.img.rmdir_recursive_in(target.parent, &target.entry.name)
            } else {
                mv.img.delete_in(target.parent, &target.entry.name)
            }
            .map_err(|e| e.to_string())
        });
    // A partially completed recursive deletion can also remove the clipboard
    // source. Check it before another GUI action can reuse the name.
    if let Some(clip) = &mv.clipboard
        && clip.source.validate(&mut mv.img).is_err()
    {
        mv.clipboard = None;
    }
    if let Err(e) = result {
        *error = Some(e);
        return;
    }
    mv.clear_selection();
    mv.pending = None;
}
