//! Read-only, zoomable view of the selected volume's allocation bitmap.

use std::ops::Range;

use eframe::egui::{self, Color32};
use paladin_core::verify::{AllocationMap, AllocationRegion};

use super::verify::{Inspection, size};
use crate::state::{MountedVolume, PendingAction};

const CELLS: u16 = 256;
const FREE: Color32 = Color32::from_rgb(44, 171, 124);
const ALLOCATED: Color32 = Color32::from_rgb(68, 127, 201);
const METADATA: Color32 = Color32::from_rgb(143, 129, 155);
const MIXED: Color32 = Color32::from_rgb(218, 155, 58);

pub(crate) type MapInspection = Inspection<Box<MapView>>;

pub(crate) struct MapView {
    map: AllocationMap,
    range: Range<i64>,
    history: Vec<Range<i64>>,
    cells: Vec<AllocationRegion>,
}

impl MapView {
    fn new(map: AllocationMap) -> Self {
        let range = map.sectors();
        let cells = map.regions(range.clone(), CELLS);
        Self {
            map,
            range,
            cells,
            history: Vec::new(),
        }
    }

    fn zoom(&mut self, range: Range<i64>) {
        if range != self.range {
            self.cells = self.map.regions(range.clone(), CELLS);
            self.history.push(std::mem::replace(&mut self.range, range));
        }
    }

    fn back(&mut self) {
        if let Some(previous) = self.history.pop() {
            self.cells = self.map.regions(previous.clone(), CELLS);
            self.range = previous;
        }
    }

    fn draw(&mut self, ui: &mut egui::Ui) {
        let usage = self.map.usage();
        ui.label(format!(
            "{} free of {}",
            size(usage.free_bytes),
            size(usage.capacity_bytes)
        ));
        if let Some(run) = self.map.largest_free_run() {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "Largest free run  ·  {}  ·  {}",
                    size(usage.largest_free_extent_bytes),
                    sector_label(&run)
                ));
                if ui
                    .add_enabled(run != self.range, egui::Button::new("Show run"))
                    .clicked()
                {
                    self.zoom(run);
                }
            });
        } else {
            ui.label("All data sectors are allocated.");
        }
        ui.separator();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.history.is_empty(), egui::Button::new("Back"))
                .clicked()
            {
                self.back();
            }
            ui.strong(sector_label(&self.range));
        });
        ui.horizontal_wrapped(|ui| {
            for (color, text) in [
                (FREE, "Free"),
                (ALLOCATED, "Allocated"),
                (METADATA, "Boot / bitmap"),
                (MIXED, "Mixed"),
            ] {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter().rect_filled(rect, 1.0, color);
                ui.label(text);
            }
        });
        let width = ui.available_width().max(1.0);
        let columns = (width / 17.0).floor().clamp(8.0, 32.0) as usize;
        let cell_width = width / columns as f32;
        let row_height = 16.0;
        let rows = self.cells.len().div_ceil(columns);
        let (grid, response) = ui.allocate_exact_size(
            egui::vec2(width, row_height * rows as f32),
            egui::Sense::click(),
        );
        let pointer = response.hover_pos();
        let mut hovered = None;
        for (index, cell) in self.cells.iter().enumerate() {
            let left = (index % columns) as f32 * cell_width;
            let top = (index / columns) as f32 * row_height;
            let rect = egui::Rect::from_min_size(
                grid.min + egui::vec2(left, top),
                egui::vec2(cell_width, row_height),
            );
            let kinds = (cell.metadata > 0, cell.allocated > 0, cell.free > 0);
            let color = match kinds {
                (true, false, false) => METADATA,
                (false, true, false) => ALLOCATED,
                (false, false, true) => FREE,
                _ => MIXED,
            };
            ui.painter().rect_filled(rect.shrink(1.0), 1.0, color);
            if pointer.is_some_and(|p| rect.contains(p)) {
                ui.painter().rect_stroke(
                    rect.shrink(1.0),
                    1.0,
                    (1.5, ui.visuals().text_color()),
                    egui::StrokeKind::Inside,
                );
                hovered = Some(cell);
            }
        }
        if let Some(cell) = hovered {
            let clicked = response.clicked();
            response.on_hover_text_at_pointer(format!(
                "{}\n{} free  ·  {} allocated  ·  {} boot / bitmap",
                sector_label(&cell.sectors),
                cell.free,
                cell.allocated,
                cell.metadata
            ));
            if clicked && cell.sectors.end - cell.sectors.start > 1 {
                self.zoom(cell.sectors.clone());
            }
        }
        ui.weak("Hover for sector counts. Click a multi-sector block to zoom in.");
    }
}

fn sector_label(range: &Range<i64>) -> String {
    if range.end - range.start == 1 {
        format!("Sector {}", range.start)
    } else {
        format!("Sectors {}–{}", range.start, range.end - 1)
    }
}

pub(super) fn show(ctx: &egui::Context, mv: &mut MountedVolume) {
    if matches!(mv.pending, Some(PendingAction::AllocationMap(None))) {
        let job = Inspection::start(mv, ctx, |img| {
            AllocationMap::read(img)
                .map(|map| Box::new(MapView::new(map)))
                .map_err(|err| err.to_string())
        });
        mv.pending = Some(PendingAction::AllocationMap(Some(job)));
    }
    let Some(PendingAction::AllocationMap(Some(job))) = &mut mv.pending else {
        return;
    };
    job.poll();
    let mut close = false;
    egui::Modal::new(egui::Id::unique("volume_allocation_map")).show(ctx, |ui| {
        ui.set_width((ctx.content_rect().width() - 40.0).clamp(1.0, 620.0));
        ui.heading("Allocation map");
        match job {
            Inspection::Running(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Reading allocation bitmap…");
                });
                return;
            }
            Inspection::Done(Err(message)) => {
                ui.colored_label(ui.visuals().error_fg_color, message.as_str());
            }
            Inspection::Done(Ok(view)) => {
                let height = (ctx.content_rect().height() - 120.0).clamp(80.0, 440.0);
                egui::ScrollArea::vertical()
                    .min_scrolled_height(height)
                    .max_height(height)
                    .show(ui, |ui| view.draw(ui));
            }
        }
        close = ui.button("Close").clicked()
            || ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    });
    if close {
        mv.pending = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{
        PaladinApp,
        clipboard_tests::{click, frame},
        dialog_tests::click_control,
        drag_tests::with_mounted_volume_of_size,
        mount_image_with_mode,
    };
    use crate::state::AppState;
    use std::{
        fs,
        time::{Duration, Instant},
    };

    fn view(app: &PaladinApp) -> Option<&MapView> {
        let AppState::Mounted(mv) = &app.state else {
            panic!("lost mount")
        };
        match &mv.pending {
            Some(PendingAction::AllocationMap(Some(Inspection::Done(Ok(view))))) => Some(view),
            Some(PendingAction::AllocationMap(Some(Inspection::Done(Err(error))))) => {
                panic!("{error}")
            }
            _ => None,
        }
    }

    #[test]
    fn allocation_map_zoom_shows_sector_ranges_without_changing_either_mount_mode() {
        with_mounted_volume_of_size(1024, |volume| {
            let path = volume.path.clone();
            drop(volume);
            let original = fs::read(&path).unwrap();
            for read_only in [false, true] {
                let mv = mount_image_with_mode(path.clone(), 0, read_only).unwrap();
                let mut app = PaladinApp {
                    state: AppState::Mounted(Box::new(mv)),
                };
                let ctx = egui::Context::default();
                // Hit-test the cell fill after the modal has reached full opacity.
                ctx.global_style_mut(|style| style.animation_time = 0.0);
                click_control(&mut app, &ctx, "View");
                click_control(&mut app, &ctx, "Allocation map…");
                let deadline = Instant::now() + Duration::from_secs(10);
                while view(&app).is_none() {
                    frame(&mut app, &ctx, vec![]);
                    assert!(Instant::now() < deadline, "map did not load");
                    std::thread::yield_now();
                }
                assert_eq!(view(&app).unwrap().range, 0..1024);
                assert_eq!(view(&app).unwrap().cells.len(), 256);
                // First four sectors contain boot, bitmap, root and one free sector.
                frame(&mut app, &ctx, vec![]);
                let screen = frame(&mut app, &ctx, vec![]);
                assert!(screen.shapes.iter().any(|s|
                    matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().starts_with("Hover for sector counts"))));
                let first_cell = screen
                    .shapes
                    .iter()
                    .find_map(|s| match &s.shape {
                        egui::Shape::Rect(rect)
                            if rect.fill == MIXED && rect.rect.width() > 10.0 =>
                        {
                            Some(rect.rect.center())
                        }
                        _ => None,
                    })
                    .expect("mixed allocation block");
                click(&mut app, &ctx, first_cell, egui::PointerButton::Primary);
                assert_eq!(view(&app).unwrap().range, 0..4);
                assert_eq!(view(&app).unwrap().cells[3].free, 1);
                click_control(&mut app, &ctx, "Back");
                assert_eq!(view(&app).unwrap().range, 0..1024);
                click_control(&mut app, &ctx, "Show run");
                assert_eq!(view(&app).unwrap().range, 3..1024);
                click_control(&mut app, &ctx, "Close");
                assert!(
                    matches!(&app.state, AppState::Mounted(mv) if mv.pending.is_none() && mv.read_only == read_only)
                );
                assert_eq!(fs::read(&path).unwrap(), original);
            }
        });
    }
}
