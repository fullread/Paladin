//! Report errors from a host import, a move or a paste.
//!
//! For a batch with failures, show each item's outcome in submission order.
//! Successful batches require no dialog because the listing refreshes on the next frame.

use eframe::egui;

use crate::state::{MountedVolume, PendingAction};

/// Render the results held by the active `DropResult` action.
pub fn show(ctx: &egui::Context, mv: &mut MountedVolume) {
    let mut close = false;

    {
        let PendingAction::DropResult { results } =
            mv.pending.as_ref().expect("show: no pending action")
        else {
            unreachable!("show: wrong pending variant");
        };

        let total = results.len();
        let failures = results.iter().filter(|(_, r)| r.is_err()).count();
        let successes = total - failures;

        let title = if failures == total {
            "Transfer failed"
        } else {
            "Transfer completed with errors"
        };

        egui::Window::new(title)
            .resizable(true)
            .collapsible(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(500.0)
            .show(ctx, |ui| {
                ui.set_min_width(440.0);

                ui.label(format!("{successes} succeeded, {failures} failed."));
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);

                // Keep the summary and Close button visible for long batches.
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .show(ui, |ui| {
                        for (name, result) in results {
                            ui.horizontal_wrapped(|ui| match result {
                                Ok(()) => {
                                    ui.colored_label(egui::Color32::from_rgb(120, 180, 100), "✓");
                                    ui.label(name);
                                }
                                Err(msg) => {
                                    ui.colored_label(egui::Color32::from_rgb(220, 90, 80), "✗");
                                    ui.label(format!("{name}: {msg}"));
                                }
                            });
                        }
                    });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            });
    }

    if close {
        mv.pending = None;
    }
}
