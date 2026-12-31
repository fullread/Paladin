use eframe::App;
use eframe::egui::{self, Event, FullOutput, PointerButton, Pos2};

use super::{PaladinApp, drag_tests::with_mounted_volume, drag_ui_tests::entry_position};
use crate::state::{AppState, PendingAction};

pub(super) fn frame(app: &mut PaladinApp, ctx: &egui::Context, events: Vec<Event>) -> FullOutput {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            Pos2::ZERO,
            egui::vec2(1200.0, 720.0),
        )),
        events,
        ..Default::default()
    };
    super::test_frame(ctx, input, |ui| {
        app.ui(ui, &mut eframe::Frame::_new_kittest())
    })
}

pub(super) fn click(app: &mut PaladinApp, ctx: &egui::Context, pos: Pos2, button: PointerButton) {
    for pressed in [true, false] {
        frame(
            app,
            ctx,
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
}

pub(super) fn choose_entry_action(
    app: &mut PaladinApp,
    ctx: &egui::Context,
    name: &str,
    listing: bool,
    action: &str,
) {
    let output = frame(app, ctx, vec![]);
    let target = entry_position(&output, name, listing);
    click(app, ctx, target, PointerButton::Secondary);
    let output = frame(app, ctx, vec![]);
    let item = output
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == action => {
                Some(text.visual_bounding_rect().center())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing {action} in {name} menu"));
    click(app, ctx, item, PointerButton::Primary);
}

#[test]
fn folder_copy_from_listing_and_tree_can_paste_into_a_full_destination() {
    for copy_from_listing in [true, false] {
        super::drag_tests::with_mounted_volume_of_size(4096, |mut mv| {
            let src = mv.img.mkdir(b"Source").unwrap();
            let child = mv.img.mkdir_in(src, b"Nested").unwrap();
            // The member and its rollback bytes together exceed the in-memory journal.
            let payload = (0..(768 * 1024 + 17))
                .map(|i| u8::try_from((i / 37) % 251).unwrap())
                .collect::<Vec<_>>();
            mv.img.add_file_in(child, b"File", &payload).unwrap();
            let dst = mv.img.mkdir(b"Dest").unwrap();
            // Fill the slots and occupy the next sector to force a relocation.
            for name in [b"a", b"b", b"c", b"d", b"e"] {
                mv.img.add_file_in(dst, name, b"x").unwrap();
            }
            let ctx = egui::Context::default();
            let mut app = PaladinApp {
                state: AppState::Mounted(Box::new(mv)),
            };
            frame(&mut app, &ctx, vec![]);
            choose_entry_action(&mut app, &ctx, "Source", copy_from_listing, "Copy");
            choose_entry_action(&mut app, &ctx, "Dest", false, "Paste here");
            let AppState::Mounted(mv) = &mut app.state else {
                panic!("volume closed")
            };
            assert!(mv.pending.is_none());
            assert!(mv.clipboard.is_none());
            assert_eq!(mv.img.open("/Source/Nested/File").unwrap(), payload);
            assert_eq!(mv.img.open("/Dest/Source/Nested/File").unwrap(), payload);
            let final_dst = mv.img.stat("/Dest").unwrap().clus;
            assert_ne!(final_dst, dst);
            assert_eq!(mv.current_dir_clus, final_dst);
            assert_eq!(mv.breadcrumbs.last().unwrap().clus, final_dst);
        });
    }
}

#[test]
fn copying_an_archive_preserves_its_flag_and_both_preview_views() {
    with_mounted_volume(|mut mv| {
        mv.img.mkdir(b"Dest").unwrap();
        super::import_tests::import_bytes(&mut mv, b"Note.TXT", b"a plain note", true);
        let stored = mv.img.open("/Note.TXT.Z").unwrap();
        let ctx = egui::Context::default();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        frame(&mut app, &ctx, vec![]);
        choose_entry_action(&mut app, &ctx, "Note.TXT.Z", true, "Copy");
        choose_entry_action(&mut app, &ctx, "Dest", false, "Paste here");
        let AppState::Mounted(mv) = &mut app.state else {
            panic!("volume closed")
        };
        assert!(
            mv.img
                .stat("/Dest/Note.TXT.Z")
                .unwrap()
                .attr
                .is_compressed()
        );
        assert_eq!(mv.img.open("/Dest/Note.TXT.Z").unwrap(), stored);

        // Begin a fresh input sequence so the preceding Paste click isn't
        // counted towards this file's simulated double click.
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, vec![]);
        let output = frame(&mut app, &ctx, vec![]);
        let file = entry_position(&output, "Note.TXT.Z", true);
        click(&mut app, &ctx, file, PointerButton::Primary);
        click(&mut app, &ctx, file, PointerButton::Primary);
        let output = frame(&mut app, &ctx, vec![]);
        let AppState::Mounted(mv) = &app.state else {
            panic!("volume closed")
        };
        assert!(mv.preview.as_ref().unwrap().show_expanded);
        let archive_tab = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == "Stored archive" => {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("stored archive tab");
        click(&mut app, &ctx, archive_tab, PointerButton::Primary);
        let AppState::Mounted(mv) = &app.state else {
            panic!("volume closed")
        };
        let preview = mv.preview.as_ref().unwrap();
        assert!(!preview.show_expanded);
        assert!(matches!(preview.view, crate::state::PreviewView::Hex));
    });
}

#[test]
fn tree_root_accepts_paste_here_from_a_nested_listing() {
    with_mounted_volume(|mut mv| {
        let parent = mv.img.mkdir(b"Parent").unwrap();
        let src = mv.img.mkdir_in(parent, b"Source").unwrap();
        mv.img.add_file_in(src, b"Note", b"contents").unwrap();
        let ctx = egui::Context::default();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        frame(&mut app, &ctx, vec![]);
        let output = frame(&mut app, &ctx, vec![]);
        let parent_row = entry_position(&output, "Parent", true);
        click(&mut app, &ctx, parent_row, PointerButton::Primary);
        choose_entry_action(&mut app, &ctx, "Source", true, "Copy");
        choose_entry_action(&mut app, &ctx, "/", false, "Paste here");
        let AppState::Mounted(mv) = &mut app.state else {
            unreachable!()
        };
        assert!(mv.pending.is_none());
        assert_eq!(mv.current_dir_clus, mv.img.boot().root_clus);
        assert_eq!(mv.img.open("/Source/Note").unwrap(), b"contents");
        assert_eq!(mv.img.open("/Parent/Source/Note").unwrap(), b"contents");
    });
}

#[test]
fn refused_folder_paste_preserves_clipboard_for_retry() {
    with_mounted_volume(|mut mv| {
        let src = mv.img.mkdir(b"Source").unwrap();
        mv.img.mkdir(b"Dest").unwrap();
        let root = mv.current_dir_clus;
        super::dialog_tests::select(&mut mv, b"Source");
        let mut state = AppState::Mounted(Box::new(mv));
        super::apply_menu_action(&mut state, super::MenuAction::Copy);
        // Pasting into the source's parent collides with the live source name.
        super::apply_menu_action(&mut state, super::MenuAction::Paste);
        let AppState::Mounted(mv) = &mut state else {
            unreachable!()
        };
        assert!(
            matches!(mv.pending.take(), Some(PendingAction::DropResult { results })
            if matches!(results.as_slice(), [(_, Err(_))]))
        );
        let clip = mv.clipboard.as_ref().unwrap();
        assert!(clip.is_dir);
        assert_eq!(
            (clip.source.parent, clip.source.name.as_slice()),
            (root, b"Source".as_slice())
        );
        assert_eq!(mv.img.stat("/Source").unwrap().clus, src);
        mv.current_dir_clus = mv.img.stat("/Dest").unwrap().clus;
        super::apply_menu_action(&mut state, super::MenuAction::Paste);
        let AppState::Mounted(mv) = &mut state else {
            unreachable!()
        };
        assert!(mv.pending.is_none());
        assert!(mv.clipboard.is_none());
        assert!(mv.img.stat("/Dest/Source").unwrap().attr.is_dir());
    });
}

#[test]
fn paste_rechecks_a_captured_slot_and_ignores_deleted_names() {
    use super::{
        MenuAction, apply_menu_action, drag_ui_tests::duplicate_note, preview_save_tests::mounted,
    };

    for action in [MenuAction::Cut, MenuAction::Copy] {
        with_mounted_volume(|mut mv| {
            let root = mv.current_dir_clus;
            let dst = mv.img.mkdir(b"Dest").unwrap();
            mv.img.add_file(b"Old", b"tombstone").unwrap();
            mv.img.delete(b"Old").unwrap();
            mv.img.add_file(b"Else", b"first record").unwrap();
            mv.img.add_file(b"Note", b"selected record").unwrap();
            let mut app = PaladinApp {
                state: AppState::Mounted(Box::new(mv)),
            };
            let ctx = egui::Context::default();
            frame(&mut app, &ctx, vec![]);
            let label = if matches!(action, MenuAction::Cut) {
                "Cut"
            } else {
                "Copy"
            };
            choose_entry_action(&mut app, &ctx, "Note", true, label);
            let mv = mounted(&mut app);
            let expected = super::drag_tests::source(mv, root, b"Note");
            assert!(mv.clipboard.as_ref().unwrap().source == expected);

            duplicate_note(mv);
            let before = std::fs::read(&mv.path).unwrap();
            mv.paste_target_override = Some(dst);
            apply_menu_action(&mut app.state, MenuAction::Paste);
            let mv = mounted(&mut app);
            assert!(
                matches!(mv.pending.take(), Some(PendingAction::DropResult { results })
                if matches!(results.as_slice(), [(_, Err(error))] if error.contains("ambiguous")))
            );
            assert_eq!(std::fs::read(&mv.path).unwrap(), before);

            // Retire the earlier match. The selected slot still names the
            // second record, and only the second record's bytes may transfer.
            mv.img.delete(b"Note").unwrap();
            mv.paste_target_override = Some(dst);
            apply_menu_action(&mut app.state, MenuAction::Paste);
            let mv = mounted(&mut app);
            assert!(mv.pending.is_none());
            assert_eq!(mv.img.open("/Dest/Note").unwrap(), b"selected record");
            assert_eq!(
                mv.img.stat("/Note").is_ok(),
                matches!(action, MenuAction::Copy)
            );
        });
    }
}

#[test]
fn paste_refuses_a_new_live_record_that_reused_the_captured_name() {
    use super::{MenuAction, apply_menu_action, preview_save_tests::mounted};

    with_mounted_volume(|mut mv| {
        let dst = mv.img.mkdir(b"Dest").unwrap();
        mv.img.add_file(b"Note", b"original").unwrap();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, vec![]);
        choose_entry_action(&mut app, &ctx, "Note", false, "Cut");
        let mv = mounted(&mut app);
        mv.img.delete(b"Note").unwrap();
        mv.img.add_file(b"Note", b"replacement").unwrap();
        let before = std::fs::read(&mv.path).unwrap();
        mv.paste_target_override = Some(dst);
        apply_menu_action(&mut app.state, MenuAction::Paste);
        let mv = mounted(&mut app);
        assert!(
            matches!(&mv.pending, Some(PendingAction::DropResult { results })
            if matches!(results.as_slice(), [(_, Err(error))] if error.contains("record changed")))
        );
        assert_eq!(std::fs::read(&mv.path).unwrap(), before);
    });
}

#[test]
fn a_copied_file_follows_its_new_slot_after_a_drag() {
    use super::{
        MenuAction, apply_menu_action, apply_pending_drop, dispatch_drop,
        preview_save_tests::mounted,
    };

    with_mounted_volume(|mut mv| {
        let root = mv.current_dir_clus;
        let dst = mv.img.mkdir(b"Dest").unwrap();
        mv.img.add_file(b"Other", b"earlier slot").unwrap();
        mv.img.add_file(b"Note", b"selected record").unwrap();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, vec![]);
        choose_entry_action(&mut app, &ctx, "Note", true, "Copy");
        let mv = mounted(&mut app);
        let source = mv.clipboard.as_ref().unwrap().source.clone();
        let old_index = source.index;
        dispatch_drop(mv, source, dst);
        apply_pending_drop(mv);
        let moved = &mv.clipboard.as_ref().unwrap().source;
        assert_eq!(moved.parent, dst);
        assert_ne!(moved.index, old_index);
        assert!(mv.img.stat("/Note").is_err());
        mv.paste_target_override = Some(root);
        apply_menu_action(&mut app.state, MenuAction::Paste);
        let mv = mounted(&mut app);
        assert_eq!(mv.img.open("/Dest/Note").unwrap(), b"selected record");
        assert_eq!(mv.img.open("/Note").unwrap(), b"selected record");
    });
}
