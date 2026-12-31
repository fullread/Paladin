use eframe::egui::{self, Event, FullOutput, Key, PointerButton, Pos2};

use super::{
    PaladinApp,
    clipboard_tests::{click, frame},
    drag_tests::with_mounted_volume,
    drag_ui_tests::entry_position,
};
use crate::state::{AppState, MountedVolume, PendingAction};

fn labels(output: &FullOutput) -> impl Iterator<Item = (&str, Pos2)> {
    output.shapes.iter().filter_map(|shape| {
        let egui::Shape::Text(text) = &shape.shape else {
            return None;
        };
        Some((text.galley.text(), text.visual_bounding_rect().center()))
    })
}

fn mounted(app: &PaladinApp) -> &MountedVolume {
    let AppState::Mounted(mv) = &app.state else {
        panic!("volume closed")
    };
    mv
}

fn toggle_deleted(app: &mut PaladinApp, ctx: &egui::Context) {
    for item in ["View", "Show deleted"] {
        let output = frame(app, ctx, vec![]);
        let (_, pos) = labels(&output)
            .find(|(label, _)| *label == item)
            .unwrap_or_else(|| panic!("missing menu item {item}"));
        click(app, ctx, pos, PointerButton::Primary);
    }
}

pub(super) fn press_key(app: &mut PaladinApp, ctx: &egui::Context, key: Key) {
    for pressed in [true, false] {
        frame(
            app,
            ctx,
            vec![Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
    }
}

#[test]
fn listing_and_previews_show_the_date_from_each_records_own_bytes() {
    // Timestamp fixtures from /Kernel and /StartOS.HC.Z on the 2017 TempleOS ISO.
    let deleted_bytes = [0x7f, 0xbc, 0xa3, 0xc8, 0xf9, 0x3e, 0x0b, 0x00];
    let live_bytes = [0x65, 0x7c, 0xe8, 0xe1, 0x5c, 0x3e, 0x0b, 0x00];
    let deleted_date = "2017-11-20 18:48:35";
    let live_date = "2017-06-16 21:10:44";

    with_mounted_volume(|mut mv| {
        mv.img.add_file(b"Report", b"old").unwrap();
        mv.img.delete(b"Report").unwrap();
        mv.img.add_file(b"Report", b"new").unwrap();
        let root = mv.current_dir_clus;
        let mut sector = mv.img.read_sectors(root, 1).unwrap();
        let (slots, _) = sector.as_chunks_mut::<{ paladin_core::DIR_ENTRY_SIZE }>();
        for slot in slots {
            let entry = paladin_core::DirEntry::parse(slot).unwrap();
            if entry.name == b"Report" {
                let date = if entry.attr.is_deleted() {
                    &deleted_bytes
                } else {
                    &live_bytes
                };
                slot[56..64].copy_from_slice(date);
            }
        }
        mv.img.write_sectors(root, &sector).unwrap();

        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        let count_date = |output: &FullOutput, date: &str| {
            labels(output)
                .filter(|(label, _)| label.contains(date))
                .count()
        };
        // Let the table size its columns before using painted row coordinates.
        frame(&mut app, &ctx, vec![]);
        let live_listing = frame(&mut app, &ctx, vec![]);
        assert_eq!(count_date(&live_listing, live_date), 1);
        assert_eq!(count_date(&live_listing, deleted_date), 0);

        let live = entry_position(&live_listing, "Report", true);
        click(&mut app, &ctx, live, PointerButton::Primary);
        click(&mut app, &ctx, live, PointerButton::Primary);
        let preview = frame(&mut app, &ctx, vec![]);
        assert_eq!(mounted(&app).preview.as_ref().unwrap().stored.bytes, b"new");
        assert_eq!(
            count_date(&preview, live_date),
            2,
            "listing and live preview"
        );
        assert_eq!(count_date(&preview, deleted_date), 0);

        toggle_deleted(&mut app, &ctx);
        let listing = frame(&mut app, &ctx, vec![]);
        assert_eq!(count_date(&listing, live_date), 2);
        assert_eq!(count_date(&listing, deleted_date), 1);
        let tombstone = entry_position(&listing, "Report [deleted]", true);
        click(&mut app, &ctx, tombstone, PointerButton::Primary);
        let inspected = frame(&mut app, &ctx, vec![]);
        assert_eq!(count_date(&inspected, live_date), 1);
        assert_eq!(
            count_date(&inspected, deleted_date),
            2,
            "listing and deleted metadata"
        );
        assert!(labels(&inspected).any(|(label, _)| label == "7f bc a3 c8 f9 3e 0b 00"));
    });
}

#[test]
fn read_only_listing_keeps_the_selected_record_when_an_earlier_file_is_deleted() {
    super::drag_tests::with_test_image(|path| {
        let mut editor = super::mount_image(path.to_owned(), 0).unwrap();
        for name in [b"A".as_slice(), b"Picked", b"Other"] {
            editor.img.add_file(name, name).unwrap();
        }
        let volume = super::mount_image_with_mode(path.to_owned(), 0, true).unwrap();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(volume)),
        };
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, vec![]);
        let listing = frame(&mut app, &ctx, vec![]);
        let picked = entry_position(&listing, "Picked", true);
        drop(editor); // A new read-only preview takes a shared inspection lock.
        click(&mut app, &ctx, picked, PointerButton::Primary);
        click(&mut app, &ctx, picked, PointerButton::Primary);
        assert_eq!(
            mounted(&app).preview.as_ref().unwrap().stored.bytes,
            b"Picked"
        );

        let mut editor = super::mount_image(path.to_owned(), 0).unwrap();
        editor.img.delete(b"A").unwrap();
        frame(&mut app, &ctx, vec![]);
        let mv = super::preview_save_tests::mounted(&mut app);
        assert_eq!(mv.selected_target().unwrap().entry.name, b"Picked");
        assert_eq!(mv.preview.as_ref().unwrap().stored.bytes, b"Picked");

        editor.img.delete(b"Picked").unwrap();
        editor.img.add_file(b"Picked", b"replacement").unwrap();
        frame(&mut app, &ctx, vec![]);
        assert!(mounted(&app).selected_entry.is_none());
        assert!(mounted(&app).preview.is_none());
    });
}

#[test]
fn deleted_file_inspection_keeps_reused_names_distinct_from_live_selection() {
    with_mounted_volume(|mut mv| {
        mv.img.add_file(b"Report", b"old").unwrap();
        mv.img.delete(b"Report").unwrap();
        mv.img.add_file(b"Report", b"new contents").unwrap();
        let root = mv.current_dir_clus;
        let (slot, deleted) = mv
            .img
            .read_dir(root)
            .unwrap()
            .into_iter()
            .enumerate()
            .find(|(_, entry)| entry.name == b"Report" && entry.attr.is_deleted())
            .unwrap();
        let before = std::fs::read(&mv.path).unwrap();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        let hidden = frame(&mut app, &ctx, vec![]);
        assert!(!mounted(&app).show_deleted);
        assert!(!labels(&hidden).any(|(label, _)| label.contains("Report [deleted]")));

        toggle_deleted(&mut app, &ctx);
        let shown = frame(&mut app, &ctx, vec![]);
        assert_eq!(
            labels(&shown)
                .filter(|(label, _)| label.ends_with("  Report [deleted]"))
                .count(),
            2
        );
        let file = entry_position(&shown, "Report [deleted]", true);
        // Double-click would normally load a file's contents.
        click(&mut app, &ctx, file, PointerButton::Primary);
        click(&mut app, &ctx, file, PointerButton::Primary);
        let selected = mounted(&app).deleted_selection.as_ref().unwrap();
        assert_eq!(
            (selected.parent, selected.index, &selected.entry),
            (root, slot, &deleted)
        );
        assert!(mounted(&app).selected_entry.is_none());
        assert!(mounted(&app).preview.is_none());
        let metadata = frame(&mut app, &ctx, vec![]);
        for value in [
            "Deleted file",
            "3 bytes",
            "52 65 70 6f 72 74",
            &format!("{:#06x}", deleted.attr.raw()),
            "Not recorded",
            "00 00 00 00 00 00 00 00",
        ] {
            assert!(
                labels(&metadata).any(|(label, _)| label == value),
                "missing deleted metadata {value}"
            );
        }

        for key in [Key::F2, Key::Delete] {
            press_key(&mut app, &ctx, key);
            assert!(mounted(&app).pending.is_none());
        }
        toggle_deleted(&mut app, &ctx);
        assert!(mounted(&app).deleted_selection.is_none());
        let hidden = frame(&mut app, &ctx, vec![]);
        assert!(
            !labels(&hidden)
                .any(|(label, _)| label.contains("Report [deleted]") || label == "Deleted file")
        );
        assert_eq!(std::fs::read(&mounted(&app).path).unwrap(), before);

        // A tombstone before a live namesake in disk order must not shift
        // the live selection index used by the shared rename dispatcher.
        toggle_deleted(&mut app, &ctx);
        let shown = frame(&mut app, &ctx, vec![]);
        let live = entry_position(&shown, "Report", true);
        click(&mut app, &ctx, live, PointerButton::Primary);
        press_key(&mut app, &ctx, Key::F2);
        assert!(matches!(
            &mounted(&app).pending,
            Some(PendingAction::Rename { .. })
        ));
        assert!(mounted(&app).deleted_selection.is_none());
    });
}

#[test]
fn deleted_directory_sharing_a_live_cluster_stays_a_leaf_in_tree_and_listing() {
    with_mounted_volume(|mut mv| {
        let folder = mv.img.mkdir(b"Xold").unwrap();
        mv.img
            .add_file_in(folder, b"OwnedByCurrent", b"data")
            .unwrap();
        mv.img.rename(b"Xold", b"Xconfig").unwrap();
        mv.img.add_file(b"KeepAtRoot", b"root").unwrap();
        let root = mv.current_dir_clus;
        // Simulate an existing image containing a live .config and a
        // tombstoned .old referring to the same directory body.
        for clus in [root, folder] {
            let mut sector = mv.img.read_sectors(clus, 1).unwrap();
            let (slots, _) = sector.as_chunks_mut::<{ paladin_core::DIR_ENTRY_SIZE }>();
            for slot in slots {
                let entry = paladin_core::DirEntry::parse(slot).unwrap();
                if matches!(entry.name.as_slice(), b"Xold" | b"Xconfig") {
                    slot[2] = b'.';
                }
            }
            mv.img.write_sectors(clus, &sector).unwrap();
        }
        let before = std::fs::read(&mv.path).unwrap();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        toggle_deleted(&mut app, &ctx);
        for listing in [false, true] {
            let output = frame(&mut app, &ctx, vec![]);
            let deleted = entry_position(&output, ".old [deleted]", listing);
            click(&mut app, &ctx, deleted, PointerButton::Primary);
            click(&mut app, &ctx, deleted, PointerButton::Primary);
            let output = frame(&mut app, &ctx, vec![]);
            let mv = mounted(&app);
            assert_eq!(mv.current_dir_clus, root);
            let record = &mv.deleted_selection.as_ref().unwrap().entry;
            assert!(record.attr.is_dir() && record.attr.is_deleted());
            assert_eq!(record.clus, folder);
            assert!(labels(&output).any(|(label, _)| label == "Deleted directory"));
            assert!(!labels(&output).any(|(label, _)| label.contains("OwnedByCurrent")));

            // Accepting this drop would move the root file into .config,
            // which owns the deleted folder's former cluster.
            let source = entry_position(&output, "KeepAtRoot", true);
            let button = |pos, pressed| Event::PointerButton {
                pos,
                pressed,
                button: PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            };
            frame(
                &mut app,
                &ctx,
                vec![Event::PointerMoved(source), button(source, true)],
            );
            frame(
                &mut app,
                &ctx,
                vec![Event::PointerMoved(source + egui::vec2(14.0, 0.0))],
            );
            assert!(egui::DragAndDrop::has_any_payload(&ctx));
            frame(&mut app, &ctx, vec![Event::PointerMoved(deleted)]);
            frame(&mut app, &ctx, vec![button(deleted, false)]);
            assert_eq!(std::fs::read(&mounted(&app).path).unwrap(), before);
        }

        let output = frame(&mut app, &ctx, vec![]);
        assert_eq!(
            labels(&output)
                .filter(|(label, _)| label.ends_with("  .config"))
                .count(),
            2
        );
        let live = entry_position(&output, ".config", true);
        click(&mut app, &ctx, live, PointerButton::Primary);
        assert_eq!(mounted(&app).current_dir_clus, folder);
        assert!(mounted(&app).deleted_selection.is_none());
        let output = frame(&mut app, &ctx, vec![]);
        assert!(labels(&output).any(|(label, _)| label.ends_with("  OwnedByCurrent")));
    });
}
