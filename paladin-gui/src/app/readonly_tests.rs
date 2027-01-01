use std::fs::{self, File};
use std::path::Path;
use std::time::{Duration, Instant};

use eframe::egui;
use paladin_core::{RedSeaFormatter, RedSeaImage, SECTOR_SIZE, compression, iso};

use super::{
    MenuAction, PaladinApp, apply_menu_action,
    clipboard_tests::{click, frame},
    dialog_tests::click_control,
    drag_tests::with_test_image,
    drag_ui_tests::entry_position,
    edit_copy::{edit_a_copy, poll},
    preview_save_tests::{confirm_save, mounted},
};
use crate::dialogs::mount::OffsetChoice;
use crate::state::{AppState, MountForm, MountedVolume, PendingAction};

fn mount_form(path: &Path, offset: u64) -> MountForm {
    MountForm {
        path: Some(path.to_owned()),
        choice: OffsetChoice::Manual,
        byte_offset_text: offset.to_string(),
        ..MountForm::default()
    }
}

fn open_read_only(path: &Path, offset: u64, ctx: &egui::Context) -> PaladinApp {
    let mut app = PaladinApp {
        state: AppState::MountDialog(mount_form(path, offset)),
    };
    click_control(&mut app, ctx, "Open read-only");
    click_control(&mut app, ctx, "Open");
    assert!(mounted(&mut app).read_only);
    app
}

fn click_listing(app: &mut PaladinApp, ctx: &egui::Context, name: &str, clicks: usize) {
    frame(app, ctx, vec![]);
    let output = frame(app, ctx, vec![]);
    let pos = entry_position(&output, name, true);
    for _ in 0..clicks {
        click(app, ctx, pos, egui::PointerButton::Primary);
    }
}

// On Windows a read-only temporary file needs its original attributes back for cleanup.
fn with_protected_file(path: &Path, test: impl FnOnce()) {
    struct RestorePermissions<'a>(&'a Path, fs::Permissions);
    impl Drop for RestorePermissions<'_> {
        fn drop(&mut self) {
            fs::set_permissions(self.0, self.1.clone()).unwrap();
        }
    }
    let original = RestorePermissions(path, fs::metadata(path).unwrap().permissions());
    let mut protected = original.1.clone();
    protected.set_readonly(true);
    fs::set_permissions(path, protected).unwrap();
    test();
}

fn copy_to(mv: &mut MountedVolume, destination: &Path) {
    edit_a_copy(mv, |_| Some(destination.to_owned())).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        poll(mv);
        if !mv.read_only || matches!(mv.pending, Some(PendingAction::ConversionError { .. })) {
            return;
        }
        assert!(Instant::now() < deadline, "image copy did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn dismiss_copy_error(mv: &mut MountedVolume) {
    assert!(matches!(
        mv.pending.take(),
        Some(PendingAction::ConversionError {
            title: "Edit a copy failed",
            ..
        })
    ));
}

#[test]
fn read_only_iso_allows_navigation_preview_and_export() {
    with_test_image(|original| {
        fs::remove_file(original).unwrap();
        iso::create_data_iso(original, 1).unwrap();
        let file = paladin_core::open_image_for_edit(original).unwrap();
        let mut image = RedSeaImage::mount(file, iso::VOLUME_BYTE_OFFSET).unwrap();
        let docs = image.mkdir(b"Docs").unwrap();
        image
            .add_file_in(docs, b"Readme", b"original contents")
            .unwrap();
        drop(image);
        let before = fs::read(original).unwrap();

        with_protected_file(original, || {
            let ctx = egui::Context::default();
            let mut app = open_read_only(original, iso::VOLUME_BYTE_OFFSET, &ctx);
            click_listing(&mut app, &ctx, "Docs", 1);
            assert_eq!(mounted(&mut app).current_dir_clus, docs);
            // Start a separate click sequence for the file double-click.
            let ctx = egui::Context::default();
            click_listing(&mut app, &ctx, "Readme", 2);
            assert_eq!(
                mounted(&mut app).preview.as_ref().unwrap().stored.bytes,
                b"original contents"
            );
            click_control(&mut app, &ctx, "Save as…");
            with_test_image(|output| {
                confirm_save(mounted(&mut app), |_| Some(output.to_owned()));
                assert!(mounted(&mut app).pending.is_none());
                assert_eq!(fs::read(output).unwrap(), b"original contents");
            });
            assert_eq!(fs::read(original).unwrap(), before);
            assert!(fs::metadata(original).unwrap().permissions().readonly());
        });
    });
}

#[test]
fn read_only_preview_expands_an_unflagged_single_dot_archive_by_default() {
    with_test_image(|path| {
        let original = "RedSea RedSea RedSea RedSea RedSea RedSea";
        let archive = compression::compress(original.as_bytes()).unwrap();
        {
            let mut volume = super::mount_image(path.to_owned(), 0).unwrap();
            volume.img.add_file(b"host.Z", &archive).unwrap();
        }
        assert_read_only_expanded_preview(path, "host.Z", false, original);
    });
}

#[test]
fn read_only_preview_expands_a_flagged_archive_without_a_suffix_by_default() {
    with_test_image(|path| {
        let original = "Stored flag, stored flag, stored flag.";
        let archive = compression::compress(original.as_bytes()).unwrap();
        {
            let mut volume = super::mount_image(path.to_owned(), 0).unwrap();
            volume.img.add_file(b"flagged..Z", &archive).unwrap();
            // Renaming preserves the archive's stored compression flag.
            volume.img.rename_place(b"flagged..Z", b"flagged").unwrap();
        }
        assert_read_only_expanded_preview(path, "flagged", true, original);
    });
}

#[test]
fn read_only_preview_shows_only_stored_bytes_for_an_unflagged_lowercase_z_archive() {
    assert_read_only_stored_archive_preview("host.z");
}

#[test]
fn read_only_preview_shows_only_stored_bytes_for_an_unflagged_archive_without_a_suffix() {
    assert_read_only_stored_archive_preview("host");
}

fn assert_read_only_stored_archive_preview(name: &str) {
    with_test_image(|path| {
        // The 0xff in the expanded-size field makes the stored archive binary.
        let original = [b'x'; 255];
        let archive = compression::compress(&original).unwrap();
        assert_eq!(compression::decompress(&archive).unwrap(), original);
        {
            let mut volume = super::mount_image(path.to_owned(), 0).unwrap();
            volume.img.add_file(name.as_bytes(), &archive).unwrap();
        }

        let mut app = open_read_only(path, 0, &egui::Context::default());
        let ctx = egui::Context::default();
        click_listing(&mut app, &ctx, name, 2);
        let preview = mounted(&mut app).preview.as_ref().expect("file preview");
        assert_eq!(preview.entry.name, name.as_bytes());
        assert!(!preview.entry.attr.is_compressed());
        assert_eq!(preview.stored.bytes, archive);
        assert!(!preview.show_expanded);
        assert!(preview.expanded.is_none());

        let output = frame(&mut app, &ctx, vec![]);
        let hex_prefix = format!("00000000  {:02x} {:02x}", archive[0], archive[1]);
        assert!(output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.text().starts_with(&hex_prefix)
        )));
        assert!(!output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.text() == "Expanded"
        )));
    });
}

#[test]
fn read_only_preview_expands_a_flagged_lowercase_z_archive_by_default() {
    assert_flagged_archive_opens_expanded("host.z");
}

#[test]
fn read_only_preview_expands_a_flagged_single_dot_archive_by_default() {
    assert_flagged_archive_opens_expanded("host.Z");
}

#[test]
fn read_only_preview_expands_an_unflagged_hc_z_archive_by_default() {
    with_test_image(|path| {
        let original = "U0 Main() { Print(\"RedSea RedSea RedSea RedSea\"); }";
        let archive = compression::compress(original.as_bytes()).unwrap();
        {
            let mut volume = super::mount_image(path.to_owned(), 0).unwrap();
            // Import under a plain name so the rename carries a clear compression flag.
            volume.img.add_file(b"host.HC", &archive).unwrap();
            volume.img.rename_place(b"host.HC", b"host.HC.Z").unwrap();
        }
        assert_read_only_expanded_preview(path, "host.HC.Z", false, original);
    });
}

#[test]
fn read_only_preview_expands_a_flagged_hc_z_archive_by_default() {
    with_test_image(|path| {
        let original = "U0 Main() { Print(\"RedSea RedSea RedSea RedSea\"); }";
        let archive = compression::compress(original.as_bytes()).unwrap();
        {
            let mut volume = super::mount_image(path.to_owned(), 0).unwrap();
            volume.img.add_file(b"host.HC.Z", &archive).unwrap();
        }
        assert_read_only_expanded_preview(path, "host.HC.Z", true, original);
    });
}

#[test]
fn read_only_preview_shows_only_stored_bytes_for_an_unflagged_hc_lowercase_z_archive() {
    assert_read_only_stored_archive_preview("host.HC.z");
}

#[test]
fn read_only_preview_expands_a_flagged_hc_lowercase_z_archive_by_default() {
    assert_flagged_archive_opens_expanded("host.HC.z");
}

#[test]
fn read_only_preview_expands_an_unflagged_double_dot_z_archive_by_default() {
    with_test_image(|path| {
        let original = "RedSea RedSea RedSea RedSea RedSea RedSea";
        let archive = compression::compress(original.as_bytes()).unwrap();
        {
            let mut volume = super::mount_image(path.to_owned(), 0).unwrap();
            // Renaming preserves the clear flag from the extensionless entry.
            volume.img.add_file(b"host", &archive).unwrap();
            volume.img.rename_place(b"host", b"host..Z").unwrap();
        }
        assert_read_only_expanded_preview(path, "host..Z", false, original);
    });
}

#[test]
fn read_only_preview_expands_a_flagged_double_dot_z_archive_by_default() {
    with_test_image(|path| {
        let original = "RedSea RedSea RedSea RedSea RedSea RedSea";
        let archive = compression::compress(original.as_bytes()).unwrap();
        {
            let mut volume = super::mount_image(path.to_owned(), 0).unwrap();
            volume.img.add_file(b"host..Z", &archive).unwrap();
        }
        assert_read_only_expanded_preview(path, "host..Z", true, original);
    });
}

#[test]
fn read_only_preview_shows_only_stored_bytes_for_an_unflagged_double_dot_lowercase_z_archive() {
    assert_read_only_stored_archive_preview("host..z");
}

#[test]
fn read_only_preview_expands_a_flagged_double_dot_lowercase_z_archive_by_default() {
    assert_flagged_archive_opens_expanded("host..z");
}

#[test]
fn read_only_preview_shows_only_stored_bytes_for_an_unflagged_hc_archive() {
    assert_read_only_stored_archive_preview("host.HC");
}

#[test]
fn read_only_preview_expands_a_flagged_hc_archive_by_default() {
    assert_flagged_archive_opens_expanded("host.HC");
}

#[test]
fn read_only_preview_shows_stored_bytes_and_error_for_a_damaged_flagged_hc_archive() {
    assert_damaged_archive_preview("host.HC", true, true);
}

#[test]
fn read_only_preview_shows_only_stored_bytes_for_a_damaged_unflagged_hc_archive() {
    assert_damaged_archive_preview("host.HC", false, false);
}

#[test]
fn read_only_preview_shows_stored_bytes_and_error_for_a_damaged_unflagged_single_dot_z_archive() {
    assert_damaged_archive_preview("host.Z", false, true);
}

#[test]
fn read_only_preview_shows_stored_bytes_and_error_for_a_damaged_flagged_single_dot_z_archive() {
    assert_damaged_archive_preview("host.Z", true, true);
}

#[test]
fn read_only_preview_shows_only_stored_bytes_for_a_damaged_unflagged_lowercase_z_archive() {
    assert_damaged_archive_preview("host.z", false, false);
}

#[test]
fn read_only_preview_shows_stored_bytes_and_error_for_a_damaged_flagged_lowercase_z_archive() {
    assert_damaged_archive_preview("host.z", true, true);
}

#[test]
fn read_only_preview_shows_stored_bytes_and_error_for_a_damaged_unflagged_hc_z_archive() {
    assert_damaged_archive_preview("host.HC.Z", false, true);
}

#[test]
fn read_only_preview_shows_stored_bytes_and_error_for_a_damaged_flagged_hc_z_archive() {
    assert_damaged_archive_preview("host.HC.Z", true, true);
}

#[test]
fn read_only_preview_shows_only_stored_bytes_for_a_damaged_unflagged_hc_lowercase_z_archive() {
    assert_damaged_archive_preview("host.HC.z", false, false);
}

#[test]
fn read_only_preview_shows_stored_bytes_and_error_for_a_damaged_flagged_hc_lowercase_z_archive() {
    assert_damaged_archive_preview("host.HC.z", true, true);
}

#[test]
fn read_only_preview_shows_stored_bytes_and_error_for_a_damaged_unflagged_double_dot_z_archive() {
    assert_damaged_archive_preview("host..Z", false, true);
}

#[test]
fn read_only_preview_shows_stored_bytes_and_error_for_a_damaged_flagged_double_dot_z_archive() {
    assert_damaged_archive_preview("host..Z", true, true);
}

#[test]
fn read_only_preview_shows_only_stored_bytes_for_a_damaged_unflagged_double_dot_lowercase_z() {
    assert_damaged_archive_preview("host..z", false, false);
}

#[test]
fn read_only_preview_shows_stored_bytes_and_error_for_a_damaged_flagged_double_dot_lowercase_z() {
    assert_damaged_archive_preview("host..z", true, true);
}

#[test]
fn read_only_preview_shows_only_stored_bytes_for_a_damaged_unflagged_extensionless_archive() {
    assert_damaged_archive_preview("host", false, false);
}

#[test]
fn read_only_preview_shows_stored_bytes_and_error_for_a_damaged_flagged_extensionless_archive() {
    assert_damaged_archive_preview("host", true, true);
}

fn assert_damaged_archive_preview(name: &str, compressed_flag: bool, expect_decode_error: bool) {
    with_test_image(|path| {
        let mut damaged = compression::compress(&[b'x'; 255]).unwrap();
        // Keep the header consistent so expansion reaches the truncated payload.
        damaged.pop();
        let packed_size = i64::try_from(damaged.len()).unwrap();
        damaged[..8].copy_from_slice(&packed_size.to_le_bytes());
        let decode_error = compression::decompress(&damaged).unwrap_err();
        {
            let mut volume = super::mount_image(path.to_owned(), 0).unwrap();
            // Import sets the flag from the initial name. Renaming preserves it.
            let initial_name: &[u8] = if compressed_flag {
                b"fixture..Z"
            } else {
                b"fixture"
            };
            volume.img.add_file(initial_name, &damaged).unwrap();
            volume
                .img
                .rename_place(initial_name, name.as_bytes())
                .unwrap();
        }

        let mut app = open_read_only(path, 0, &egui::Context::default());
        let ctx = egui::Context::default();
        click_listing(&mut app, &ctx, name, 2);
        let preview = mounted(&mut app).preview.as_ref().expect("file preview");
        assert_eq!(preview.entry.name, name.as_bytes());
        assert_eq!(preview.entry.attr.is_compressed(), compressed_flag);
        assert_eq!(preview.expanded.is_some(), expect_decode_error);
        assert!(!preview.show_expanded);
        assert_eq!(preview.stored.bytes, damaged);

        let output = frame(&mut app, &ctx, vec![]);
        let hex_prefix = format!("00000000  {:02x} {:02x}", damaged[0], damaged[1]);
        assert!(output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.text().starts_with(&hex_prefix)
        )));
        if expect_decode_error {
            let expected_message = format!("Cannot expand .Z archive: {decode_error}");
            assert!(output.shapes.iter().any(|shape| matches!(
                &shape.shape, egui::Shape::Text(text) if text.galley.text() == expected_message
            )));
        } else {
            assert!(!output.shapes.iter().any(|shape| matches!(
                &shape.shape, egui::Shape::Text(text) if text.galley.text() == "Expanded"
                    || text.galley.text().contains("Cannot expand .Z archive")
            )));
        }
    });
}

fn assert_flagged_archive_opens_expanded(name: &str) {
    with_test_image(|path| {
        let original = "RedSea RedSea RedSea RedSea RedSea RedSea";
        let archive = compression::compress(original.as_bytes()).unwrap();
        {
            let mut volume = super::mount_image(path.to_owned(), 0).unwrap();
            volume.img.add_file(b"host..Z", &archive).unwrap();
            // The native two-dot name sets the flag. Renaming preserves it.
            volume
                .img
                .rename_place(b"host..Z", name.as_bytes())
                .unwrap();
        }
        assert_read_only_expanded_preview(path, name, true, original);
    });
}

fn assert_read_only_expanded_preview(
    path: &Path,
    name: &str,
    compressed_flag: bool,
    original: &str,
) {
    let mut app = open_read_only(path, 0, &egui::Context::default());
    // Start the listing double-click independently of the mount dialog clicks.
    let ctx = egui::Context::default();
    click_listing(&mut app, &ctx, name, 2);
    let preview = mounted(&mut app).preview.as_ref().expect("archive preview");
    assert_eq!(preview.entry.name, name.as_bytes());
    assert_eq!(preview.entry.attr.is_compressed(), compressed_flag);
    assert!(preview.show_expanded);

    let output = frame(&mut app, &ctx, vec![]);
    assert!(
        output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.text() == original
        )),
        "the preview should display the complete original text"
    );
}

#[test]
fn read_only_preview_export_rejects_same_cluster_rename_of_non_utf8_ancestor() {
    with_test_image(|path| {
        let mut writer = super::mount_image(path.to_owned(), 0).unwrap();
        let parent = writer.img.mkdir(b"X\xFE").unwrap();
        let docs = writer.img.mkdir_in(parent, b"Docs").unwrap();
        writer
            .img
            .add_file_in(docs, b"Readme", b"contents")
            .unwrap();
        drop(writer);

        let ctx = egui::Context::default();
        let mut app = open_read_only(path, 0, &ctx);
        click_listing(&mut app, &ctx, &super::compare::display_path(b"X\xFE"), 1);
        click_listing(&mut app, &ctx, "Docs", 1);
        let ctx = egui::Context::default();
        click_listing(&mut app, &ctx, "Readme", 2);
        click_control(&mut app, &ctx, "Save as…");

        let host = tempfile::tempdir().unwrap();
        let destination = host.path().join("Readme");
        let mv = mounted(&mut app);
        confirm_save(mv, |_| {
            // Both names decode to the same lossy UTF-8 string.
            let mut writer = super::mount_image(path.to_owned(), 0).unwrap();
            writer.img.rename_place(b"X\xFE", b"X\xFF").unwrap();
            assert_eq!(writer.img.stat_bytes(b"/X\xFF").unwrap().clus, parent);
            Some(destination.clone())
        });
        let Some(PendingAction::SavePreview {
            error: Some(reason),
            ..
        }) = &mv.pending
        else {
            panic!("expected the stale folder to block export")
        };
        assert!(reason.contains("folder changed"), "{reason}");
        assert!(!destination.exists());
    });
}

#[test]
fn read_only_mode_releases_the_writer_lock_and_blocks_edit_commands_and_drops() {
    with_test_image(|path| {
        let mut volume = super::mount_image(path.to_owned(), 0).unwrap();
        let root = volume.current_dir_clus;
        let docs = volume.img.mkdir(b"Docs").unwrap();
        volume.img.add_file(b"Readme", b"contents").unwrap();
        let before = fs::read(path).unwrap();
        let mut form = mount_form(path, 0);
        form.previous = Some(Box::new(volume));
        form.read_only = true;
        let mut app = PaladinApp {
            state: AppState::MountDialog(form),
        };
        let ctx = egui::Context::default();
        click_control(&mut app, &ctx, "Open");
        let mv = mounted(&mut app);
        assert!(mv.read_only);
        let _other_writer = paladin_core::open_image_for_edit(path).unwrap();
        let sector = mv.img.read_sectors(root, 1).unwrap();
        assert!(
            mv.img.write_sectors(root, &sector).is_err(),
            "reader retained write access"
        );
        super::preview_save_tests::preview_file(mv, "/Readme");
        for action in [
            MenuAction::Cut,
            MenuAction::Delete,
            MenuAction::Rename,
            MenuAction::NewFolder,
            MenuAction::NewFile,
            MenuAction::ImportFiles,
            MenuAction::ImportFolder,
            MenuAction::Compress,
        ] {
            apply_menu_action(&mut app.state, action);
            let mv = mounted(&mut app);
            assert!(mv.pending.is_none());
            assert!(mv.clipboard.is_none());
        }
        let mv = mounted(&mut app);
        let payload = super::drag_tests::source(mv, root, b"Readme");
        super::dispatch_drop(mv, payload, docs);
        assert!(mv.pending_drop.is_none());
        let host = tempfile::tempdir().unwrap();
        let source = host.path().join("FromHost");
        fs::write(&source, b"new").unwrap();
        let input = egui::RawInput {
            dropped_files: vec![super::import_tests::host_drop(source)],
            ..Default::default()
        };
        let _ = super::test_frame(&ctx, input, |ui| super::process_dropped_files(ui.ctx(), mv));
        assert!(mv.pending.is_none());

        // Reopening the same file for editing must acquire a fresh exclusive handle.
        apply_menu_action(&mut app.state, MenuAction::OpenDialog);
        let AppState::MountDialog(form) = &mut app.state else {
            panic!("expected mount dialog")
        };
        form.path = Some(path.to_owned());
        form.choice = OffsetChoice::Manual;
        form.byte_offset_text = "0".into();
        form.read_only = false;
        click_control(&mut app, &ctx, "Open");
        assert!(matches!(&app.state, AppState::MountDialog(form) if form.error.is_some()));
        click_control(&mut app, &ctx, "Cancel");
        assert!(mounted(&mut app).read_only);
        assert_eq!(fs::read(path).unwrap(), before);
    });
}

#[test]
fn edit_a_copy_preserves_the_container_volume_and_open_folder() {
    with_test_image(|original| {
        let mut file = File::options()
            .read(true)
            .write(true)
            .open(original)
            .unwrap();
        let offset = file.metadata().unwrap().len();
        file.set_len(offset + 64 * SECTOR_SIZE as u64).unwrap();
        RedSeaFormatter::format(&mut file, 64, 173, offset).unwrap();
        let mut second = RedSeaImage::mount(file, offset).unwrap();
        let home = second.mkdir(b"Home").unwrap();
        let project = second.mkdir_in(home, b"Project").unwrap();
        second
            .add_file_in(project, b"Readme", b"second volume")
            .unwrap();
        drop(second);
        let original_bytes = fs::read(original).unwrap();

        with_protected_file(original, || {
            let ctx = egui::Context::default();
            let mut app = open_read_only(original, offset, &ctx);
            click_listing(&mut app, &ctx, "Home", 1);
            click_listing(&mut app, &ctx, "Project", 1);
            let mv = mounted(&mut app);
            assert_eq!(mv.current_dir_clus, project);
            edit_a_copy(mv, |_| None).unwrap();
            assert!(mv.pending.is_none());
            copy_to(mv, original);
            dismiss_copy_error(mv);
            with_test_image(|dest| {
                let mv = mounted(&mut app);
                let old_bytes = fs::read(dest).unwrap();
                copy_to(mv, dest);
                dismiss_copy_error(mv);
                assert_eq!(fs::read(dest).unwrap(), old_bytes);
                assert_eq!(mv.path, original);
                assert!(mv.read_only);
                assert_eq!(mv.current_dir_clus, project);

                fs::remove_file(dest).unwrap();
                copy_to(mv, dest);
                assert_eq!(fs::read(dest).unwrap(), original_bytes);
                assert_eq!(mv.path, dest);
                assert!(!mv.read_only);
                assert_eq!(mv.volume_byte_offset, offset);
                assert_eq!(mv.current_dir_clus, project);
                assert_eq!(
                    mv.breadcrumbs
                        .iter()
                        .map(|c| c.name.as_slice())
                        .collect::<Vec<_>>(),
                    [b"/".as_slice(), b"Home", b"Project"]
                );
                assert_eq!(
                    paladin_core::open_image_for_edit(dest).unwrap_err().kind(),
                    std::io::ErrorKind::WouldBlock
                );
                apply_menu_action(&mut app.state, MenuAction::NewFolder);
                let Some(PendingAction::NewFolder { name, .. }) = &mut mounted(&mut app).pending
                else {
                    panic!("copy must be editable")
                };
                *name = "New".into();
                click_control(&mut app, &ctx, "Create");
                assert!(
                    mounted(&mut app)
                        .img
                        .stat("/Home/Project/New")
                        .unwrap()
                        .attr
                        .is_dir()
                );
                assert_eq!(fs::read(original).unwrap(), original_bytes);
                drop(app); // Release the destination's writer lock before fixture cleanup.
            });
        });
    });
}
