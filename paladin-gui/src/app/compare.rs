//! Read-only comparison of a live image folder with a host folder.

use std::fmt::Write;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use eframe::egui;
use egui_extras::{Column, TableBuilder};
use paladin_core::compare::{Difference, DifferenceKind, compare_folder};

use crate::state::{MountedVolume, PendingAction, validate_folder_trail};

enum Scan {
    Running {
        result: mpsc::Receiver<Result<Vec<Difference>, String>>,
        // The worker stops when Cancel or closing the app drops this token.
        lifetime: Option<Arc<()>>,
    },
    Done(Result<Vec<Difference>, String>),
}

pub(crate) struct CompareWindow {
    image_folder: String,
    host_folder: PathBuf,
    scan: Scan,
}

pub(super) fn choose_folder(mv: &mut MountedVolume, root: bool) {
    if let Err(message) = start(mv, root, || {
        rfd::FileDialog::new()
            .set_title("Choose a host folder to compare")
            .pick_folder()
    }) {
        mv.pending = Some(PendingAction::ConversionError {
            title: "Folder comparison failed",
            message,
        });
    }
}

fn start(
    mv: &mut MountedVolume,
    root: bool,
    choose: impl FnOnce() -> Option<PathBuf>,
) -> Result<(), String> {
    let root_cluster = mv.img.boot().root_clus;
    let mut image_folder = String::from("/");
    let selected = if root {
        None
    } else {
        let target = mv
            .selected_target()
            .filter(|t| t.entry.is_live_child_dir())
            .ok_or("Select a live image folder to compare.")?;
        for parent in mv.breadcrumbs.iter().skip(1) {
            image_folder.push_str(&display_path(&parent.name));
            image_folder.push('/');
        }
        image_folder.push_str(&display_path(&target.entry.name));
        Some((mv.breadcrumbs.clone(), target))
    };
    let Some(host_folder) = choose() else {
        return Ok(());
    };

    let mut image = mv.inspection_reader().map_err(|err| err.to_string())?;
    let host = host_folder.clone();
    let (sender, result) = mpsc::channel();
    let lifetime = Arc::new(());
    let active = Arc::downgrade(&lifetime);
    std::thread::Builder::new()
        .name("compare-folders".into())
        .spawn(move || {
            let scan = (|| {
                if image.boot().root_clus != root_cluster {
                    return Err("The image root changed. Reopen the volume and try again.".into());
                }
                let cluster = if let Some((trail, target)) = selected {
                    // Recheck the record after the picker closes and the image is locked.
                    validate_folder_trail(&mut image, target.parent, &trail)?;
                    target.validate(&mut image, target.parent)?;
                    target.entry.clus
                } else {
                    root_cluster
                };
                compare_folder(&mut image, cluster, &host, || active.strong_count() != 0)
                    .map_err(|err| err.to_string())
            })();
            drop(image);
            let _ = sender.send(scan);
        })
        .map_err(|err| err.to_string())?;
    mv.pending = Some(PendingAction::Compare(CompareWindow {
        image_folder,
        host_folder,
        scan: Scan::Running {
            result,
            lifetime: Some(lifetime),
        },
    }));
    Ok(())
}

pub(super) fn show(ctx: &egui::Context, mv: &mut MountedVolume) {
    let Some(PendingAction::Compare(window)) = &mut mv.pending else {
        return;
    };
    if let Scan::Running { result, lifetime } = &window.scan {
        let result = match result.try_recv() {
            Ok(report) => Some(report),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err("The comparison was interrupted.".into()))
            }
        };
        if let Some(result) = result {
            if lifetime.is_none() {
                mv.pending = None;
                return;
            }
            window.scan = Scan::Done(result);
        }
    }

    let mut dismiss = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    egui::Modal::new(egui::Id::unique("compare_host_folder")).show(ctx, |ui| {
        ui.set_width((ctx.content_rect().width() - 40.0).clamp(1.0, 680.0));
        ui.heading("Compare with host folder");
        egui::Grid::new("comparison_roots")
            .max_col_width((ui.available_width() - 100.0).max(1.0))
            .show(ui, |ui| {
                ui.strong("Image folder");
                ui.add(egui::Label::new(&window.image_folder).truncate());
                ui.end_row();
                ui.strong("Host folder");
                ui.add(egui::Label::new(window.host_folder.display().to_string()).truncate());
                ui.end_row();
            });
        ui.separator();
        match &window.scan {
            Scan::Running { lifetime, .. } => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(if lifetime.is_some() {
                        "Comparing folders…"
                    } else {
                        "Canceling…"
                    });
                });
                // Keep polling even if the host platform disables spinner animations.
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                dismiss |= ui
                    .add_enabled(lifetime.is_some(), egui::Button::new("Cancel"))
                    .clicked();
            }
            Scan::Done(report) => {
                match report {
                    Ok(rows) => show_report(ui, rows),
                    Err(message) => {
                        ui.colored_label(
                            ui.visuals().error_fg_color,
                            format!("Comparison failed. {message}"),
                        );
                    }
                }
                dismiss |= ui.button("Close").clicked();
            }
        }
    });
    if dismiss {
        match &mut window.scan {
            Scan::Running { lifetime, .. } => *lifetime = None,
            Scan::Done(_) => mv.pending = None,
        }
    }
}

fn show_report(ui: &mut egui::Ui, rows: &[Difference]) {
    if rows.is_empty() {
        ui.label("Folders match. No differences found.");
        return;
    }
    ui.strong(match rows.len() {
        1 => "1 difference".into(),
        n => format!("{n} differences"),
    });
    let height = (ui.ctx().content_rect().height() - 215.0).clamp(64.0, 360.0);
    let row_height = ui.spacing().interact_size.y;
    TableBuilder::new(ui)
        .striped(true)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .column(Column::auto().at_least(135.0))
        .column(Column::remainder())
        .min_scrolled_height(height)
        .max_scroll_height(height)
        .header(row_height, |mut header| {
            header.col(|ui| {
                ui.strong("Difference");
            });
            header.col(|ui| {
                ui.strong("Relative path");
            });
        })
        .body(|body| {
            body.rows(row_height, rows.len(), |mut row| {
                let diff = &rows[row.index()];
                row.col(|ui| {
                    ui.label(match diff.kind {
                        DifferenceKind::OnlyInImage => "Only in image",
                        DifferenceKind::OnlyOnHost => "Only on host",
                        DifferenceKind::DifferentBytes => "Different stored bytes",
                        DifferenceKind::TypeMismatch => "File/folder mismatch",
                    });
                });
                row.col(|ui| {
                    ui.add(
                        egui::Label::new(egui::RichText::new(display_path(&diff.path)).monospace())
                            .truncate(),
                    );
                });
            })
        });
}

// Preserve Unicode names and distinguish raw filename bytes that share a lossy rendering.
pub(crate) fn display_path(path: &[u8]) -> String {
    let mut name = String::new();
    for chunk in path.utf8_chunks() {
        for ch in chunk.valid().chars() {
            if ch.is_control() || ch == '\\' {
                name.extend(ch.escape_default());
            } else {
                name.push(ch);
            }
        }
        for byte in chunk.invalid() {
            write!(name, "\\x{byte:02X}").expect("writing to a String");
        }
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{drag_tests::with_test_image, mount_image, mount_image_with_mode};
    use std::fs;
    use std::time::{Duration, Instant};

    fn wait_for_report(mv: &mut MountedVolume) -> egui::FullOutput {
        let ctx = egui::Context::default();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let _ =
                crate::app::test_frame(&ctx, egui::RawInput::default(), |ui| show(ui.ctx(), mv));
            if matches!(
                mv.pending,
                Some(PendingAction::Compare(CompareWindow {
                    scan: Scan::Done(_),
                    ..
                }))
            ) {
                return crate::app::test_frame(&ctx, egui::RawInput::default(), |ui| {
                    show(ui.ctx(), mv)
                });
            }
            assert!(Instant::now() < deadline, "comparison did not finish");
            std::thread::yield_now();
        }
    }

    fn select_folder(mv: &mut MountedVolume, name: &[u8]) {
        crate::app::dialog_tests::select(mv, name);
    }

    #[test]
    fn both_mount_modes_show_scoped_differences_without_writing() {
        with_test_image(|path| {
            let mut mv = mount_image(path.to_owned(), 0).unwrap();
            let folder = mv.img.mkdir(b"Project").unwrap();
            mv.img.add_file(b"Outside", b"elsewhere").unwrap();
            mv.img.add_file_in(folder, b"Changed", b"old").unwrap();
            mv.img.mkdir_in(folder, b"Mismatch").unwrap();
            mv.img.mkdir_in(folder, b"Empty").unwrap();
            drop(mv);
            let original = fs::read(path).unwrap();
            let host = path.with_extension("compare-host");
            fs::create_dir(&host).unwrap();
            fs::write(host.join("Changed"), b"new").unwrap();
            fs::write(host.join("Mismatch"), []).unwrap();
            fs::write(host.join("Extra"), []).unwrap();
            for read_only in [true, false] {
                let mut mv = mount_image_with_mode(path.to_owned(), 0, read_only).unwrap();
                select_folder(&mut mv, b"Project");
                start(&mut mv, false, || None).unwrap();
                assert!(mv.pending.is_none());
                start(&mut mv, false, || Some(host.clone())).unwrap();
                let output = wait_for_report(&mut mv);
                let labels: Vec<_> = output
                    .shapes
                    .iter()
                    .filter_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) => Some(text.galley.text()),
                        _ => None,
                    })
                    .collect();
                for expected in [
                    "/Project",
                    "4 differences",
                    "Different stored bytes",
                    "Changed",
                    "File/folder mismatch",
                    "Mismatch",
                    "Only on host",
                    "Extra",
                    "Only in image",
                    "Empty",
                ] {
                    assert!(
                        labels.contains(&expected),
                        "missing {expected} in {labels:?}"
                    );
                }
                assert_eq!(mv.selected_target().unwrap().entry.clus, folder);
                assert_eq!(fs::read(path).unwrap(), original);
                assert_eq!(fs::read(host.join("Changed")).unwrap(), b"new");
            }
            fs::remove_dir_all(host).unwrap();
        });
    }

    #[test]
    fn read_only_comparison_rechecks_the_selected_directory_after_the_picker() {
        with_test_image(|path| {
            let mut writer = mount_image(path.to_owned(), 0).unwrap();
            writer.img.mkdir(b"Original").unwrap();
            drop(writer);
            let mut mv = mount_image_with_mode(path.to_owned(), 0, true).unwrap();
            select_folder(&mut mv, b"Original");
            let host = path.with_extension("compare-renamed");
            fs::create_dir(&host).unwrap();
            start(&mut mv, false, || {
                let mut writer = mount_image(path.to_owned(), 0).unwrap();
                writer
                    .img
                    .rename_in(writer.current_dir_clus, b"Original", b"Renamed")
                    .unwrap();
                Some(host.clone())
            })
            .unwrap();
            wait_for_report(&mut mv);
            assert!(matches!(mv.pending,
                Some(PendingAction::Compare(CompareWindow { scan: Scan::Done(Err(ref e)), .. }))
                if e.contains("selected record changed")));
            fs::remove_dir(host).unwrap();
        });
    }

    #[test]
    fn result_paths_preserve_unicode_and_distinguish_raw_bytes() {
        assert_eq!(display_path("Docs/café".as_bytes()), "Docs/café");
        assert_eq!(display_path(b"Docs/\xff"), r"Docs/\xFF");
        assert_eq!(display_path(b"Docs/\\xFF"), r"Docs/\\xFF");
        assert_eq!(display_path(b"Docs/a\nb"), r"Docs/a\nb");
    }
}
