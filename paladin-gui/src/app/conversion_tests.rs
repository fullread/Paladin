use eframe::egui::{self, PointerButton};
use paladin_core::compression;

use super::{
    PaladinApp,
    clipboard_tests::{choose_entry_action, click, frame},
    dialog_tests::click_control,
    drag_tests::with_mounted_volume,
    drag_ui_tests::entry_position,
};
use crate::state::{AppState, MountedVolume, PendingAction};

fn mounted(app: &mut PaladinApp) -> &mut MountedVolume {
    let AppState::Mounted(mv) = &mut app.state else {
        panic!("expected a mounted image");
    };
    mv
}

#[test]
fn convert_selected_file_through_listing_and_tree_menus() {
    with_mounted_volume(|mut mv| {
        let bytes = b"Notes from TempleOS.\n".repeat(96);
        mv.img.add_file(b"Notes", &bytes).unwrap();
        mv.img.add_file(b"Other", b"unrelated contents").unwrap();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, vec![]);
        choose_entry_action(&mut app, &ctx, "Notes", true, "Copy");
        let output = frame(&mut app, &ctx, vec![]);
        let other = entry_position(&output, "Other", true);
        click(&mut app, &ctx, other, PointerButton::Primary);

        choose_entry_action(&mut app, &ctx, "Notes", false, "Compress");
        assert_eq!(mounted(&mut app).img.open("/Notes").unwrap(), bytes);
        click_control(&mut app, &ctx, "Compress");
        let mv = mounted(&mut app);
        assert!(mv.pending.is_none());
        assert!(mv.img.stat("/Notes").is_err());
        let selected = mv.selected_target().unwrap().entry;
        assert_eq!(selected.name, b"Notes..Z");
        assert!(selected.attr.is_compressed());
        assert_eq!(mv.clipboard.as_ref().unwrap().source.name, selected.name);
        let archive = mv.img.read_file(&selected).unwrap();
        assert_eq!(compression::decompress(&archive).unwrap(), bytes);

        // Start a fresh click sequence and open the archive's preview.
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, vec![]);
        let output = frame(&mut app, &ctx, vec![]);
        let archive_row = entry_position(&output, "Notes..Z", true);
        click(&mut app, &ctx, archive_row, PointerButton::Primary);
        click(&mut app, &ctx, archive_row, PointerButton::Primary);
        assert!(mounted(&mut app).preview.as_ref().unwrap().show_expanded);
        choose_entry_action(&mut app, &ctx, "Notes..Z", true, "Decompress");
        click_control(&mut app, &ctx, "Decompress");
        let mv = mounted(&mut app);
        assert!(mv.pending.is_none());
        let selected = mv.selected_target().unwrap().entry;
        assert_eq!(selected.name, b"Notes");
        assert!(!selected.attr.is_compressed());
        assert_eq!(mv.img.read_file(&selected).unwrap(), bytes);
        let preview = mv.preview.as_ref().unwrap();
        assert_eq!(preview.entry, selected);
        assert!(preview.expanded.is_none());
        assert_eq!(preview.stored.bytes, bytes);
        assert_eq!(mv.clipboard.as_ref().unwrap().source.name, selected.name);
        assert_eq!(mv.img.open("/Other").unwrap(), b"unrelated contents");
        assert!(mv.img.stat("/Notes..Z").is_err());
    });
}

#[test]
fn ranges_entered_in_the_dialog_select_stored_and_expanded_bytes() {
    let bytes = b"binary text\0\xff\n".repeat(100);
    let archive = compression::compress(&bytes).unwrap();
    for (source, action, listing, stored) in [
        ("Notes", "Compress", true, &bytes),
        ("Notes..Z", "Decompress", false, &archive),
    ] {
        for (skip, keep, expected) in [
            ("509", "200", &bytes[509..709]),
            (" 3 ", "", &bytes[3..]),
            ("", "8", &bytes[..8]),
            ("", "0", &bytes[..0]),
            ("18446744073709551615", "", &bytes[..0]),
        ] {
            with_mounted_volume(|mut mv| {
                mv.img.add_file(source.as_bytes(), stored).unwrap();
                let mut app = PaladinApp {
                    state: AppState::Mounted(Box::new(mv)),
                };
                let ctx = egui::Context::default();
                frame(&mut app, &ctx, vec![]);
                choose_entry_action(&mut app, &ctx, source, listing, action);
                for (hint, value) in [("0", skip), ("All remaining bytes", keep)] {
                    if !value.is_empty() {
                        click_control(&mut app, &ctx, hint);
                        frame(&mut app, &ctx, vec![egui::Event::Text(value.into())]);
                    }
                }
                let Some(PendingAction::Convert {
                    skip_bytes,
                    max_bytes,
                    ..
                }) = &mounted(&mut app).pending
                else {
                    panic!("expected the range dialog");
                };
                assert_eq!((skip_bytes.as_str(), max_bytes.as_str()), (skip, keep));
                click_control(&mut app, &ctx, action);
                let mv = mounted(&mut app);
                assert!(mv.pending.is_none());
                let selected = mv.selected_target().unwrap().entry;
                let stored = mv.img.read_file(&selected).unwrap();
                let result = if selected.is_archive() {
                    compression::decompress(&stored).unwrap()
                } else {
                    stored
                };
                assert_eq!(result, expected, "{action} skip={skip:?} keep={keep:?}");
            });
        }
    }
}

#[test]
fn invalid_and_cancelled_ranges_leave_the_image_intact_and_reopening_resets_fields() {
    with_mounted_volume(|mut mv| {
        mv.img.add_file(b"Notes", b"keep all of this file").unwrap();
        let before = std::fs::read(&mv.path).unwrap();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, vec![]);
        choose_entry_action(&mut app, &ctx, "Notes", true, "Compress");
        for (skip, keep, invalid_field) in [
            ("-1", "", "Skip bytes"),
            ("", "18446744073709551616", "Keep bytes"),
        ] {
            let Some(PendingAction::Convert {
                skip_bytes,
                max_bytes,
                ..
            }) = &mut mounted(&mut app).pending
            else {
                panic!("expected the range dialog");
            };
            *skip_bytes = skip.into();
            *max_bytes = keep.into();
            frame(&mut app, &ctx, vec![]);
            let output = frame(&mut app, &ctx, vec![]);
            assert!(output.shapes.iter().any(|s| {
                matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().starts_with(&format!("{invalid_field} must")))
            }));
            click_control(&mut app, &ctx, "Compress");
            let mv = mounted(&mut app);
            assert!(matches!(mv.pending, Some(PendingAction::Convert { .. })));
            assert_eq!(std::fs::read(&mv.path).unwrap(), before);
        }
        let Some(PendingAction::Convert { max_bytes, .. }) = &mut mounted(&mut app).pending else {
            panic!("expected the range dialog");
        };
        *max_bytes = "3".into();
        click_control(&mut app, &ctx, "Cancel");
        assert!(mounted(&mut app).pending.is_none());
        choose_entry_action(&mut app, &ctx, "Notes", true, "Compress");
        let mv = mounted(&mut app);
        let Some(PendingAction::Convert {
            skip_bytes,
            max_bytes,
            ..
        }) = &mv.pending
        else {
            panic!("expected the reopened range dialog");
        };
        assert!(skip_bytes.is_empty() && max_bytes.is_empty());
        assert_eq!(std::fs::read(&mv.path).unwrap(), before);
    });
}

#[test]
fn confirming_a_range_rejects_a_replacement_with_the_same_name() {
    with_mounted_volume(|mut mv| {
        mv.img.add_file(b"Notes", b"original").unwrap();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, vec![]);
        choose_entry_action(&mut app, &ctx, "Notes", true, "Compress");
        let mv = mounted(&mut app);
        mv.img.delete(b"Notes").unwrap();
        mv.img.add_file(b"Notes", b"replacement").unwrap();
        let before = std::fs::read(&mv.path).unwrap();
        click_control(&mut app, &ctx, "Compress");
        let mv = mounted(&mut app);
        assert!(matches!(
            mv.pending,
            Some(PendingAction::Convert { error: Some(_), .. })
        ));
        assert_eq!(std::fs::read(&mv.path).unwrap(), before);
    });
}

#[test]
fn conversion_errors_from_both_menus_preserve_the_image() {
    with_mounted_volume(|mut mv| {
        mv.img.add_file(b"Note.TXT", b"keep this file").unwrap();
        mv.img.add_file(b"Note.TXT.Z", b"damaged archive").unwrap();
        mv.img.add_file(b"Bad.Z", b"also damaged").unwrap();
        let before = std::fs::read(&mv.path).unwrap();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        for (filename, listing, action) in [
            ("Note.TXT", false, "Compress"),
            ("Bad.Z", true, "Decompress"),
        ] {
            let ctx = egui::Context::default();
            frame(&mut app, &ctx, vec![]);
            choose_entry_action(&mut app, &ctx, filename, listing, action);
            click_control(&mut app, &ctx, action);
            let mv = mounted(&mut app);
            let Some(PendingAction::Convert {
                error: Some(message),
                ..
            }) = mv.pending.take()
            else {
                panic!("expected a conversion error");
            };
            assert!(message.contains(filename));
            assert_eq!(
                mv.selected_target().unwrap().entry.name,
                filename.as_bytes()
            );
            assert_eq!(std::fs::read(&mv.path).unwrap(), before);
        }
    });
}

#[test]
fn folders_and_deleted_records_offer_no_conversion_action() {
    with_mounted_volume(|mut mv| {
        mv.img.mkdir(b"Folder").unwrap();
        mv.img.add_file(b"Old.HC.Z", b"old").unwrap();
        mv.img.delete(b"Old.HC.Z").unwrap();
        mv.show_deleted = true;
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        for listing in [true, false] {
            for name in ["Folder", "Old.HC.Z [deleted]"] {
                let ctx = egui::Context::default();
                frame(&mut app, &ctx, vec![]);
                let output = frame(&mut app, &ctx, vec![]);
                let row = entry_position(&output, name, listing);
                click(&mut app, &ctx, row, PointerButton::Secondary);
                let output = frame(&mut app, &ctx, vec![]);
                assert!(!output.shapes.iter().any(|shape| {
                    matches!(&shape.shape, egui::Shape::Text(t) if matches!(t.galley.text(), "Compress" | "Decompress"))
                }));
            }
        }
    });
}
