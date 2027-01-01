//! Breadcrumbs above the directory listing.
//!
//! The final segment identifies the current folder. Clicking an ancestor
//! truncates the trail at that segment and opens the corresponding directory.

use eframe::egui;

use crate::state::MountedVolume;

/// Draw the current path and handle navigation to its ancestors.
pub fn show(ui: &mut egui::Ui, mv: &mut MountedVolume) {
    let mut clicked_idx: Option<usize> = None;

    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(egui_phosphor::regular::HARD_DRIVES).weak());
        ui.add_space(4.0);

        let last_idx = mv.breadcrumbs.len().saturating_sub(1);
        for (i, crumb) in mv.breadcrumbs.iter().enumerate() {
            let is_last = i == last_idx;
            let name = crate::app::compare::display_path(&crumb.name);

            if is_last {
                ui.label(egui::RichText::new(name).strong());
            } else {
                let resp = ui.add(egui::Link::new(name));
                if resp.clicked() {
                    clicked_idx = Some(i);
                }
                ui.label(
                    egui::RichText::new(egui_phosphor::regular::CARET_RIGHT)
                        .weak()
                        .small(),
                );
            }
        }
    });

    // Apply navigation after the bar releases its borrow of the path.
    if let Some(idx) = clicked_idx {
        mv.breadcrumbs.truncate(idx + 1);
        mv.current_dir_clus = mv.breadcrumbs[idx].clus;
        mv.clear_selection();
    }
}
