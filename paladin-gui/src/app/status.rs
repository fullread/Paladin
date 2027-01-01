//! The three sections of the mounted volume's status bar.

use eframe::egui::{self, Align, Layout, Panel};

use crate::state::MountedVolume;

const VOLUME_BAR: &str = "status_bar";

// The center section can wrap on narrow windows. Use its measured height
// for both side sections without estimating label widths or panel margins.
pub(super) fn height(ui: &egui::Ui) -> Option<f32> {
    egui::PanelState::load(ui.ctx(), ui.make_persistent_id(VOLUME_BAR)).map(|bar| bar.size().y)
}

fn side_bar(height: Option<f32>) -> Panel {
    let bar = Panel::bottom("pane_status");
    match height {
        Some(height) => bar.exact_size(height),
        None => bar,
    }
}

pub(super) fn image(ui: &mut egui::Ui, mv: &MountedVolume, height: Option<f32>) {
    side_bar(height).show(ui, |ui| {
        // Reserve the mount mode first so a long image name cannot hide it.
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if mv.read_only {
                ui.label("Read-only");
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let name = mv
                    .path
                    .file_name()
                    .map_or_else(|| "<unknown>".into(), |name| name.to_string_lossy());
                let title = format!("{}  {name}", egui_phosphor::regular::HARD_DRIVES);
                ui.add(egui::Label::new(egui::RichText::new(title).strong()).truncate())
                    .on_hover_text(mv.path.display().to_string());
            });
        });
    });
}

/// The mount picker and mounted footer share the same labels, icons and explanations.
pub(crate) fn boot_indicator<'a>(
    ui: &egui::Ui,
    status: Option<Result<&'a paladin_core::verify::BootStatus, &'a String>>,
) -> (egui::RichText, &'static str, &'a str) {
    use egui_phosphor::regular::{CHECK_CIRCLE, CLOCK, MINUS_CIRCLE, QUESTION, WARNING_CIRCLE};
    use paladin_core::verify::BootStatus;

    let muted = ui.visuals().text_color();
    let warning = ui.visuals().warn_fg_color;
    let green = if ui.visuals().dark_mode {
        egui::Color32::from_rgb(112, 211, 152)
    } else {
        egui::Color32::from_rgb(24, 116, 64)
    };
    let (icon, color, label, detail) = match status {
        Some(Ok(boot)) => {
            let (icon, color, label) = match boot {
                BootStatus::BootableIso | BootStatus::BootablePartition => {
                    (CHECK_CIRCLE, green, "Bootable")
                }
                BootStatus::NoLoader => (MINUS_CIRCLE, muted, "Not bootable"),
                BootStatus::Invalid(_) => (WARNING_CIRCLE, warning, "Not bootable"),
                BootStatus::Unrecognized => (QUESTION, warning, "Boot status unknown"),
            };
            (icon, color, label, boot.detail())
        }
        Some(Err(error)) => (QUESTION, warning, "Boot status unknown", error.as_str()),
        None => (
            CLOCK,
            muted,
            "Checking boot status…",
            "Inspecting the selected volume.",
        ),
    };
    (egui::RichText::new(icon).color(color), label, detail)
}

pub(super) fn boot(ui: &mut egui::Ui, mv: &MountedVolume, height: Option<f32>) {
    let status =
        super::verify::current_status(mv).map(|result| result.and_then(|s| s.boot.as_ref()));
    let (icon, label, detail) = boot_indicator(ui, status);
    side_bar(height)
        .show(ui, |ui| {
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.label(icon);
                ui.label(label);
            });
        })
        .response
        .on_hover_text(detail);
}

pub(super) fn volume(ui: &mut egui::Ui, mv: &mut MountedVolume, height: Option<f32>) {
    let boot = mv.img.boot();
    let drv_offset = boot.drv_offset;
    let sects = boot.sects;
    let root_clus = boot.root_clus;
    let bitmap_sects = boot.bitmap_sects;
    let bar = Panel::bottom(VOLUME_BAR).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            super::verify::space_label(ui, mv);
            // Keep the geometry together on a second line when possible.
            // At minimum width, wrap whole fields without orphaned separators.
            let fields = [
                format!("offset 0x{:X}", mv.volume_byte_offset),
                format!("drv_offset={drv_offset}"),
                format!("sects={sects}"),
                format!("root_clus={root_clus}"),
                format!("bitmap_sects={bitmap_sects}"),
            ]
            .map(|text| {
                ui.painter().layout_no_wrap(
                    text,
                    egui::FontId::proportional(12.0),
                    ui.visuals().text_color(),
                )
            });
            let spacing = ui.spacing().item_spacing.x;
            let gap = 2.0 + spacing * 2.0;
            let width = fields.iter().map(|field| field.size().x + gap).sum::<f32>() - gap;
            if width <= ui.max_rect().width()
                && width + gap - spacing > ui.available_size_before_wrap().x
            {
                ui.end_row();
            }
            for field in fields {
                let remaining = ui.available_size_before_wrap().x;
                if remaining < field.size().x + gap - spacing {
                    ui.end_row();
                } else if remaining < ui.max_rect().width() {
                    ui.add(egui::Separator::default().spacing(2.0));
                }
                ui.label(field);
            }
        });
    });
    if height != Some(bar.response.rect.height()) {
        ui.ctx().request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{
        drag_tests::with_volume,
        render_mounted, test_frame,
        verify::{Inspection, VolumeStatus},
    };

    #[test]
    fn pane_dividers_continue_through_the_status_bar_at_both_window_sizes() {
        with_volume(|mv| {
            let ctx = egui::Context::default();
            let snapshot = VolumeStatus::read(&mut mv.img);
            mv.status = Some((mv.img.revision(), Inspection::Done(Ok(snapshot))));
            mv.path
                .set_file_name(format!("{}.iso", "long-image-name".repeat(8)));

            for (size, read_only) in [(crate::DEFAULT_WINDOW, false), (crate::MIN_WINDOW, true)] {
                mv.read_only = read_only;
                let mut render = || {
                    let input = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                        ..Default::default()
                    };
                    test_frame(&ctx, input, |ui| {
                        render_mounted(ui, mv);
                    })
                };
                // Allow the wrapped center section to set the common footer height.
                render();
                render();
                let output = render();
                let mut dividers = Vec::new();
                let mut tops = Vec::new();
                for shape in &output.shapes {
                    if let egui::Shape::LineSegment { points: [a, b], .. } = &shape.shape {
                        if a.x == b.x && a.y <= 1.0 && b.y >= size.y - 1.0 {
                            dividers.push(a.x);
                        }
                        if a.y == b.y && a.y > size.y - 100.0 && b.x - a.x > 100.0 {
                            tops.push(a.y);
                        }
                    }
                }
                assert_eq!(dividers.len(), 2, "full-height dividers at {size:?}");
                assert_eq!(tops.len(), 3, "footer edges at {size:?}: {tops:?}");
                assert!(tops.iter().all(|y| (y - tops[0]).abs() < 1.0), "{tops:?}");
                let bounds = |prefix: &str| {
                    output.shapes.iter().find_map(|s| match &s.shape {
                        egui::Shape::Text(t) if t.galley.text().starts_with(prefix) => {
                            Some(t.visual_bounding_rect())
                        }
                        _ => None,
                    })
                };
                let name = output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(t) if t.galley.text().contains("long-image-name") => {
                            Some(t.visual_bounding_rect())
                        }
                        _ => None,
                    })
                    .expect("mounted image name");
                assert!(name.right() < dividers[0]);
                let mode = bounds("Read-only");
                assert_eq!(mode.is_some(), read_only);
                if let Some(mode) = mode {
                    assert!(name.right() < mode.left());
                    assert!(mode.right() <= dividers[0]);
                }
                for prefix in [
                    "Free ",
                    "offset 0x",
                    "drv_offset=",
                    "sects=",
                    "root_clus=",
                    "bitmap_sects=",
                ] {
                    let rect = bounds(prefix).unwrap_or_else(|| panic!("missing {prefix}"));
                    assert!(
                        rect.left() > dividers[0] && rect.right() < dividers[1],
                        "{prefix}"
                    );
                }
                let root = bounds("root_clus=").unwrap();
                assert!(bounds("offset 0x").unwrap().height() <= root.height() + 1.0);
                let indicator = bounds("Not bootable").expect("blank image boot status");
                assert!(indicator.left() > dividers[1] && indicator.right() < size.x);
            }
        });
    }
}
