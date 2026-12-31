use std::fs;
use std::path::PathBuf;

use eframe::egui;
use paladin_core::compression;

use super::{
    PaladinApp,
    clipboard_tests::frame,
    dialog_tests::click_control,
    drag_tests::{with_mounted_volume, with_mounted_volume_of_size, with_test_image},
};
use crate::{
    dialogs::save_preview,
    panels::preview,
    state::{AppState, MountedVolume, PendingAction},
};

pub(super) fn preview_file(mv: &mut MountedVolume, path: &str) {
    let entry = mv.img.stat(path).unwrap();
    let index = mv
        .img
        .read_dir(mv.current_dir_clus)
        .unwrap()
        .into_iter()
        .position(|record| record == entry)
        .unwrap();
    mv.select_live(index, &entry);
    preview::load(mv, &entry);
}

pub(super) fn mounted(app: &mut PaladinApp) -> &mut MountedVolume {
    let AppState::Mounted(mv) = &mut app.state else {
        panic!("expected a mounted image")
    };
    mv
}

// Drive the real confirmation button, substituting only the native host file picker.
pub(super) fn confirm_save(
    mv: &mut MountedVolume,
    mut choose_path: impl FnMut(&str) -> Option<PathBuf>,
) {
    let ctx = egui::Context::default();
    let mut draw = |events| {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 720.0),
            )),
            events,
            ..Default::default()
        };
        super::test_frame(&ctx, input, |ui| {
            save_preview::show(ui.ctx(), mv, &mut choose_path)
        })
    };
    draw(vec![]);
    let output = draw(vec![]);
    let pos = output
        .shapes
        .iter()
        .rev()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "Save as…" => {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        })
        .expect("Save as button");
    for pressed in [true, false] {
        draw(vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
    }
}

#[test]
fn preview_save_reads_ranges_past_the_displayed_prefix_without_changing_the_image() {
    with_mounted_volume_of_size(2304, |mut mv| {
        let cap = preview::PREVIEW_BYTE_CAP;
        let mut bytes = vec![b'x'; cap + 100];
        bytes[cap + 3..cap + 12].copy_from_slice(b"from disk");
        mv.img.add_file(b"Plain", &bytes).unwrap();
        let archive = compression::compress(&bytes).unwrap();
        mv.img.add_file(b"Packed..Z", &archive).unwrap();
        let before = fs::read(&mv.path).unwrap();
        with_test_image(|destination| {
            for name in ["/Plain", "/Packed..Z"] {
                preview_file(&mut mv, name);
                let preview = mv.preview.as_ref().unwrap();
                let displayed = if preview.show_expanded {
                    preview.expanded.as_ref().unwrap().as_ref().unwrap()
                } else {
                    &preview.stored
                };
                assert_eq!(displayed.bytes.len(), cap);
                for (skip, keep, expected) in [
                    ((cap + 3) as u64, 9, &bytes[cap + 3..cap + 12]),
                    ((cap + 8) as u64, u64::MAX, &bytes[cap + 8..]),
                    (0, 0, &bytes[..0]),
                    (u64::MAX, u64::MAX, &bytes[..0]),
                ] {
                    save_preview::open(&mut mv);
                    let count = save_preview::save_to(&mut mv, destination, skip, keep).unwrap();
                    assert_eq!(count, expected.len() as u64);
                    assert_eq!(fs::read(destination).unwrap(), expected);
                }
            }
        });
        assert_eq!(fs::read(&mv.path).unwrap(), before);
    });
}

#[test]
fn preview_save_buttons_export_the_active_representation_using_typed_range() {
    with_mounted_volume(|mut mv| {
        let bytes = b"export this binary range\0\xff".repeat(15);
        let archive = compression::compress(&bytes).unwrap();
        mv.img.add_file(b"Report.TXT.Z", &archive).unwrap();
        preview_file(&mut mv, "/Report.TXT.Z");
        let before = fs::read(&mv.path).unwrap();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        with_test_image(|destination| {
            for (expanded, button, suggested, source) in [
                (true, "Save expanded…", "Report.TXT", &bytes),
                (false, "Save archive…", "Report.TXT.Z", &archive),
            ] {
                let ctx = egui::Context::default();
                if !expanded {
                    click_control(&mut app, &ctx, "Stored archive");
                }
                click_control(&mut app, &ctx, button);
                for (hint, value) in [("0", "3"), ("All remaining bytes", "8")] {
                    click_control(&mut app, &ctx, hint);
                    frame(&mut app, &ctx, vec![egui::Event::Text(value.into())]);
                }
                let mv = mounted(&mut app);
                let original_destination = fs::read(destination).unwrap();
                confirm_save(mv, |_| None);
                assert_eq!(fs::read(destination).unwrap(), original_destination);
                let Some(PendingAction::SavePreview {
                    expanded: selected,
                    skip_bytes,
                    max_bytes,
                    ..
                }) = &mv.pending
                else {
                    panic!("cancelling the picker should retain the form")
                };
                assert_eq!(
                    (*selected, skip_bytes.as_str(), max_bytes.as_str()),
                    (expanded, "3", "8")
                );
                confirm_save(mv, |filename| {
                    assert_eq!(filename, suggested);
                    Some(destination.into())
                });
                assert!(mv.pending.is_none());
                assert_eq!(fs::read(destination).unwrap(), &source[3..11]);
                assert_eq!(fs::read(&mv.path).unwrap(), before);
            }
        });
    });
}

#[test]
fn preview_save_rejects_invalid_counts_stale_records_and_the_image_as_destination() {
    with_mounted_volume(|mut mv| {
        mv.img.add_file(b"Record", b"original").unwrap();
        preview_file(&mut mv, "/Record");
        let before = fs::read(&mv.path).unwrap();
        let image_path = mv.path.clone();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        click_control(&mut app, &ctx, "Save as…");
        click_control(&mut app, &ctx, "All remaining bytes");
        frame(&mut app, &ctx, vec![egui::Event::Text("-1".into())]);
        confirm_save(mounted(&mut app), |_| {
            panic!("invalid count opened the file picker")
        });
        click_control(&mut app, &ctx, "Cancel");
        assert!(mounted(&mut app).pending.is_none());

        click_control(&mut app, &ctx, "Save as…");
        let mv = mounted(&mut app);
        let Some(PendingAction::SavePreview {
            skip_bytes,
            max_bytes,
            ..
        }) = &mv.pending
        else {
            panic!("expected a new export form")
        };
        assert!(skip_bytes.is_empty() && max_bytes.is_empty());
        confirm_save(mv, |_| Some(image_path.clone()));
        assert!(matches!(
            mv.pending,
            Some(PendingAction::SavePreview { error: Some(_), .. })
        ));
        assert_eq!(fs::read(&image_path).unwrap(), before);

        mv.img.delete(b"Record").unwrap();
        mv.img.add_file(b"Record", b"replacement").unwrap();
        let replaced = fs::read(&image_path).unwrap();
        with_test_image(|destination| {
            let previous = fs::read(destination).unwrap();
            confirm_save(mv, |_| Some(destination.into()));
            assert!(matches!(
                mv.pending,
                Some(PendingAction::SavePreview { error: Some(_), .. })
            ));
            assert_eq!(fs::read(destination).unwrap(), previous);
        });
        assert_eq!(fs::read(&image_path).unwrap(), replaced);
    });
}

#[test]
fn read_only_preview_rechecks_the_folder_and_file_after_the_save_picker() {
    use super::{mount_image, mount_image_with_mode};
    use crate::state::BreadcrumbEntry;

    with_test_image(|path| {
        let mut editor = mount_image(path.to_owned(), 0).unwrap();
        let folder = editor.img.mkdir(b"Docs").unwrap();
        let plain = [b'x'; 256];
        editor.img.add_file_in(folder, b"Notes", &plain).unwrap();
        for name in [b"a", b"b", b"c", b"d"] {
            editor.img.add_file_in(folder, name, name).unwrap();
        }
        drop(editor);
        let mut mv = mount_image_with_mode(path.to_owned(), 0, true).unwrap();
        mv.current_dir_clus = folder;
        mv.breadcrumbs.push(BreadcrumbEntry {
            name: "Docs".into(),
            clus: folder,
        });
        preview_file(&mut mv, "/Docs/Notes");
        assert_eq!(mv.preview.as_ref().unwrap().stored.bytes, plain);
        save_preview::open(&mut mv);

        let host = tempfile::tempdir().unwrap();
        let existing = host.path().join("existing");
        let new = host.path().join("new");
        fs::write(&existing, b"keep me").unwrap();
        confirm_save(&mut mv, |_| {
            let mut editor = mount_image(path.to_owned(), 0).unwrap();
            let moved = editor
                .img
                .add_file_in_with_parent(folder, b"e", b"e")
                .unwrap();
            assert_ne!(moved, folder);
            editor.img.compress_file_in(moved, b"Notes").unwrap();
            Some(existing.clone())
        });
        assert!(
            matches!(&mv.pending, Some(PendingAction::SavePreview { error: Some(reason), .. }) if reason.contains("changed"))
        );
        assert_eq!(fs::read(&existing).unwrap(), b"keep me");
        confirm_save(&mut mv, |_| Some(new.clone()));
        assert!(!new.exists());
        assert!(preview::load_range(&mut mv, 16, 8).is_err());
        assert_eq!(mv.preview.as_ref().unwrap().stored.bytes, plain);

        mv.clear_selection();
        let moved = mv.img.stat("/Docs").unwrap().clus;
        mv.current_dir_clus = moved;
        mv.breadcrumbs.last_mut().unwrap().clus = moved;
        preview_file(&mut mv, "/Docs/Notes..Z");
        save_preview::open(&mut mv);
        let editor = mount_image(path.to_owned(), 0).unwrap();
        confirm_save(&mut mv, |_| Some(new.clone()));
        assert!(!new.exists());
        drop(editor);
        confirm_save(&mut mv, |_| Some(new.clone()));
        assert!(mv.pending.is_none());
        assert_eq!(fs::read(new).unwrap(), plain);
    });
}

#[test]
fn opening_a_read_only_preview_rechecks_the_captured_row_and_its_folder() {
    use super::{mount_image, mount_image_with_mode};
    use crate::state::BreadcrumbEntry;

    with_test_image(|path| {
        let mut editor = mount_image(path.to_owned(), 0).unwrap();
        let folder = editor.img.mkdir(b"Docs").unwrap();
        let plain = [b'x'; 256];
        editor.img.add_file_in(folder, b"Notes", &plain).unwrap();
        for name in [b"a", b"b", b"c", b"d"] {
            editor.img.add_file_in(folder, name, name).unwrap();
        }
        drop(editor);
        let mut mv = mount_image_with_mode(path.to_owned(), 0, true).unwrap();
        mv.current_dir_clus = folder;
        mv.breadcrumbs.push(BreadcrumbEntry {
            name: "Docs".into(),
            clus: folder,
        });
        super::dialog_tests::select(&mut mv, b"Notes");
        let row = mv.selected_target().unwrap().entry;

        let mut editor = mount_image(path.to_owned(), 0).unwrap();
        preview::load(&mut mv, &row);
        assert!(mv.preview.is_none());
        assert!(mv.preview_error.as_ref().unwrap().contains("Notes"));
        let moved = editor
            .img
            .add_file_in_with_parent(folder, b"e", b"e")
            .unwrap();
        assert_ne!(moved, folder);
        editor.img.compress_file_in(moved, b"Notes").unwrap();
        drop(editor);

        preview::load(&mut mv, &row);
        assert!(mv.preview.is_none());
        assert!(mv.preview_error.as_ref().unwrap().contains("changed"));
        mv.current_dir_clus = moved;
        mv.breadcrumbs.last_mut().unwrap().clus = moved;
        preview_file(&mut mv, "/Docs/Notes..Z");
        let preview = mv.preview.as_ref().unwrap();
        assert!(preview.show_expanded);
        assert_eq!(
            preview.expanded.as_ref().unwrap().as_ref().unwrap().bytes,
            plain
        );
        assert!(mv.preview_error.is_none());
    });
}
