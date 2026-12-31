use eframe::egui::{self, PointerButton};

use super::{
    MenuAction, PaladinApp, apply_menu_action,
    clipboard_tests::{click, frame},
    drag_tests::with_mounted_volume,
    drag_ui_tests::entry_position,
};
use crate::state::{AppState, MountedVolume, PendingAction};

fn mounted(app: &mut PaladinApp) -> &mut MountedVolume {
    let AppState::Mounted(mv) = &mut app.state else {
        panic!("volume closed")
    };
    mv
}

pub(super) fn select(mv: &mut MountedVolume, name: &[u8]) {
    let entries = mv.img.read_dir(mv.current_dir_clus).unwrap();
    let (index, entry) = entries
        .iter()
        .enumerate()
        .find(|(_, e)| !e.attr.is_deleted() && e.name == name)
        .unwrap();
    mv.select_live(index, entry);
}

pub(super) fn click_control(app: &mut PaladinApp, ctx: &egui::Context, label: &str) {
    frame(app, ctx, vec![]);
    let output = frame(app, ctx, vec![]);
    let pos = output
        .shapes
        .iter()
        .rev()
        .find_map(|s| {
            let egui::Shape::Text(t) = &s.shape else {
                return None;
            };
            (t.galley.text() == label).then(|| t.visual_bounding_rect().center())
        })
        .unwrap_or_else(|| panic!("missing {label}"));
    click(app, ctx, pos, PointerButton::Primary);
}

#[test]
fn creation_dialogs_validate_names_as_entered() {
    with_mounted_volume(|mv| {
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        mounted(&mut app).pending = Some(PendingAction::NewFolder {
            name: " ~ ".into(),
            error: None,
        });
        click_control(&mut app, &ctx, "Create");
        assert!(mounted(&mut app).img.stat("/ ~ ").unwrap().attr.is_dir());

        super::drag_tests::with_test_image(|source| {
            std::fs::write(source, b"payload").unwrap();
            mounted(&mut app).pending = Some(PendingAction::NewFile {
                host_path: Some(source.to_owned()),
                host_size: Some(7),
                name: "A+B.HC".into(),
                compress: false,
                error: None,
            });
            click_control(&mut app, &ctx, "Create");
            let mv = mounted(&mut app);
            assert!(mv.img.stat("/A+B.HC").is_err());
            let Some(PendingAction::NewFile { name, error, .. }) = &mut mv.pending else {
                panic!("invalid filename should keep the import dialog open");
            };
            assert!(error.as_ref().unwrap().contains('+'));
            *name = " A~B.HC ".into();
            click_control(&mut app, &ctx, "Create");
            assert_eq!(mounted(&mut app).img.open("/ A~B.HC ").unwrap(), b"payload");
        });
    });
}

#[test]
fn delete_modal_blocks_navigation_and_checks_the_original_parent() {
    with_mounted_volume(|mut mv| {
        let root = mv.current_dir_clus;
        let other = mv.img.mkdir(b"Other").unwrap();
        mv.img.add_file(b"Report", b"one").unwrap();
        mv.img.add_file_in(other, b"Report", b"two").unwrap();
        select(&mut mv, b"Report");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, vec![]);
        let screen = frame(&mut app, &ctx, vec![]);
        let folder = entry_position(&screen, "Other", false);
        apply_menu_action(&mut app.state, MenuAction::Delete);
        click(&mut app, &ctx, folder, PointerButton::Primary);
        assert_eq!(mounted(&mut app).current_dir_clus, root);
        // The commit guard also protects against a programmatic navigation.
        mounted(&mut app).current_dir_clus = other;
        click_control(&mut app, &ctx, "Delete");
        let mv = mounted(&mut app);
        assert!(matches!(
            mv.pending,
            Some(PendingAction::DeleteConfirm { error: Some(_), .. })
        ));
        assert_eq!(mv.img.open("/Report").unwrap(), b"one");
        assert_eq!(mv.img.open("/Other/Report").unwrap(), b"two");
    });
}

#[test]
fn rename_refuses_a_replacement_record_and_preserves_raw_filename_bytes() {
    with_mounted_volume(|mut mv| {
        let original = b"\xffA ";
        mv.img.add_file(original, b"content").unwrap();
        select(&mut mv, original);
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        apply_menu_action(&mut app.state, MenuAction::Cut);
        apply_menu_action(&mut app.state, MenuAction::Rename);
        let mv = mounted(&mut app);
        let Some(PendingAction::Rename { new_name, .. }) = &mut mv.pending else {
            panic!()
        };
        assert_eq!(new_name, "FF 41 20");
        *new_name = "FF 42 20".into();
        click_control(&mut app, &ctx, "Rename");
        let mv = mounted(&mut app);
        assert!(mv.pending.is_none());
        assert_eq!(mv.clipboard.as_ref().unwrap().source.name, b"\xffB ");
        apply_menu_action(&mut app.state, MenuAction::Rename);
        let mv = mounted(&mut app);
        let Some(PendingAction::Rename { new_name, .. }) = &mut mv.pending else {
            panic!()
        };
        *new_name = "43".into();
        mv.img.delete(b"\xffB ").unwrap();
        mv.img.add_file(b"\xffB ", b"replacement").unwrap();
        click_control(&mut app, &ctx, "Rename");
        let mv = mounted(&mut app);
        assert!(matches!(
            mv.pending,
            Some(PendingAction::Rename { error: Some(_), .. })
        ));
        assert!(mv.clipboard.is_none());
        assert!(mv.img.stat("/C").is_err());
    });
}

#[test]
fn archive_rename_warns_before_confirmation_and_keeps_the_stored_file() {
    with_mounted_volume(|mut mv| {
        let bytes = paladin_core::compression::compress(b"read me").unwrap();
        let original = b"\xff.HC.Z";
        mv.img.add_file(original, &bytes).unwrap();
        let record = mv.img.stat_bytes(original).unwrap();
        assert!(record.attr.is_compressed());
        select(&mut mv, original);
        let before = std::fs::read(&mv.path).unwrap();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        let propose_rename = |app: &mut PaladinApp| {
            apply_menu_action(&mut app.state, MenuAction::Rename);
            let Some(PendingAction::Rename { new_name, .. }) = &mut mounted(app).pending else {
                panic!("expected the rename dialog");
            };
            // Rename the final uppercase Z to lowercase z, using the raw name editor.
            *new_name = "FF 2E 48 43 2E 7A".into();
        };
        propose_rename(&mut app);
        frame(&mut app, &ctx, vec![]);
        let output = frame(&mut app, &ctx, vec![]);
        assert!(output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(t)
                if t.galley.text().contains("TempleOS disk reads will return the stored bytes.")
                    && t.galley.text().contains("Paladin will try to expand")
        )));
        assert_eq!(std::fs::read(&mounted(&mut app).path).unwrap(), before);
        click_control(&mut app, &ctx, "Cancel");
        assert_eq!(std::fs::read(&mounted(&mut app).path).unwrap(), before);

        propose_rename(&mut app);
        click_control(&mut app, &ctx, "Rename without converting");
        let mv = mounted(&mut app);
        assert!(mv.pending.is_none());
        assert!(mv.img.stat_bytes(original).is_err());
        let mut expected = record;
        expected.name = b"\xff.HC.z".to_vec();
        assert_eq!(mv.img.stat_bytes(&expected.name).unwrap(), expected);
        assert_eq!(mv.img.read_file(&expected).unwrap(), bytes);
    });
}

#[test]
fn deleting_an_empty_folder_rejects_a_shared_parent_without_writing() {
    with_mounted_volume(|mut mv| {
        let root = mv.current_dir_clus;
        let original = mv.img.mkdir(b"Original").unwrap();
        mv.img.mkdir(b"Alias").unwrap();
        let empty = mv.img.mkdir_in(original, b"Empty").unwrap();

        let mut body = mv.img.read_sectors(root, 1).unwrap();
        let (slots, _) = body.as_chunks_mut::<{ paladin_core::DIR_ENTRY_SIZE }>();
        let alias = slots
            .iter_mut()
            .find(|slot| paladin_core::DirEntry::parse(slot.as_slice()).unwrap().name == b"Alias")
            .unwrap();
        alias[40..48].copy_from_slice(&original.to_le_bytes());
        mv.img.write_sectors(root, &body).unwrap();
        let before = std::fs::read(&mv.path).unwrap();
        mv.current_dir_clus = original;
        select(&mut mv, b"Empty");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        apply_menu_action(&mut app.state, MenuAction::Delete);
        click_control(&mut app, &egui::Context::default(), "Delete");
        let mv = mounted(&mut app);
        assert!(matches!(
            &mv.pending,
            Some(PendingAction::DeleteConfirm { error: Some(message), .. })
                if message.contains("repeated live links")
        ));
        assert_eq!(mv.img.stat("/Alias/Empty").unwrap().clus, empty);
        assert_eq!(std::fs::read(&mv.path).unwrap(), before);
    });
}

#[test]
fn recursive_delete_rechecks_the_count_and_invalidates_a_removed_clipboard_source() {
    with_mounted_volume(|mut mv| {
        let root = mv.current_dir_clus;
        let dir = mv.img.mkdir(b"Folder").unwrap();
        mv.img.add_file_in(dir, b"note", b"content").unwrap();
        mv.current_dir_clus = dir;
        select(&mut mv, b"note");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        apply_menu_action(&mut app.state, MenuAction::Cut);
        let mv = mounted(&mut app);
        mv.current_dir_clus = root;
        select(mv, b"Folder");
        apply_menu_action(&mut app.state, MenuAction::Delete);
        mounted(&mut app)
            .img
            .add_file_in(dir, b"another", b"new")
            .unwrap();
        click_control(&mut app, &ctx, "Delete all");
        let mv = mounted(&mut app);
        assert!(matches!(
            mv.pending,
            Some(PendingAction::DeleteConfirm { error: Some(_), .. })
        ));
        assert_eq!(mv.img.open("/Folder/another").unwrap(), b"new");
        click_control(&mut app, &ctx, "Cancel");
        apply_menu_action(&mut app.state, MenuAction::Delete);
        click_control(&mut app, &ctx, "Delete all");
        let mv = mounted(&mut app);
        assert!(mv.pending.is_none());
        assert!(mv.clipboard.is_none());
        assert!(mv.img.stat("/Folder").is_err());
    });
}
