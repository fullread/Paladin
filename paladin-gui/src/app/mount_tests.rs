use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use eframe::egui::{self, FullOutput, PointerButton};
use paladin_core::{RedSeaFormatter, RedSeaImage};

use super::{
    PaladinApp,
    clipboard_tests::{choose_entry_action, click, frame},
    dialog_tests::click_control,
    drag_tests::{with_mounted_volume, with_test_image},
    drag_ui_tests::entry_position,
};
use crate::dialogs::mount::{Detection, OffsetChoice};
use crate::state::{AppState, MountForm};

fn select_image(ctx: &egui::Context, path: &Path) -> PaladinApp {
    let mut form = MountForm::default();
    form.select_image(path.to_owned(), ctx);
    PaladinApp {
        state: AppState::MountDialog(form),
    }
}

fn form(app: &mut PaladinApp) -> &mut MountForm {
    let AppState::MountDialog(form) = &mut app.state else {
        panic!("expected the mount dialog");
    };
    form
}

fn wait_for_scan(app: &mut PaladinApp, ctx: &egui::Context) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        frame(app, ctx, vec![]);
        match &form(app).detection {
            Detection::Ready(_) => return,
            Detection::Failed(error) => panic!("detection failed: {error}"),
            _ => assert!(Instant::now() < deadline, "scan never completed"),
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn click_label(app: &mut PaladinApp, ctx: &egui::Context, matches: impl Fn(&str) -> bool) {
    let FullOutput { shapes, .. } = frame(app, ctx, vec![]);
    let pos = shapes
        .iter()
        .find_map(|shape| {
            let egui::Shape::Text(text) = &shape.shape else {
                return None;
            };
            matches(text.galley.text()).then(|| text.visual_bounding_rect().center())
        })
        .expect("missing dialog control");
    click(app, ctx, pos, PointerButton::Primary);
}

fn open(app: &mut PaladinApp, ctx: &egui::Context) {
    click_label(app, ctx, |text| text == "Open");
}

fn assert_boot_label(output: &FullOutput, offset: u64, label: &str) -> f32 {
    let mut labels = output.shapes.iter().filter_map(|shape| match &shape.shape {
        egui::Shape::Text(text) => Some((text.galley.text(), text.visual_bounding_rect())),
        _ => None,
    });
    let prefix = format!("0x{offset:X} ");
    let (_, row) = labels
        .clone()
        .find(|(text, _)| text.starts_with(&prefix))
        .unwrap_or_else(|| panic!("missing volume at {offset:#x}"));
    let (_, indicator) = labels
        .find(|(text, rect)| {
            *text == label && rect.left() > row.right() && rect.y_range().contains(row.center().y)
        })
        .unwrap_or_else(|| panic!("missing {label} beside volume at {offset:#x}"));
    indicator.left()
}

fn append_second_volume(path: &Path) -> u64 {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    let offset = file.metadata().unwrap().len();
    file.set_len(offset + 8 * 512).unwrap();
    RedSeaFormatter::format(&mut file, 8, 173, offset).unwrap();
    RedSeaImage::mount(file, offset)
        .unwrap()
        .add_file(b"Marker", b"second volume")
        .unwrap();
    offset
}

#[test]
fn writable_mount_excludes_another_writer_until_it_closes() {
    with_test_image(|path| {
        let mut form = MountForm {
            path: Some(path.to_owned()),
            byte_offset_text: "0".into(),
            choice: OffsetChoice::Manual,
            ..MountForm::default()
        };
        let first = super::try_mount(&mut form).unwrap();
        let error = super::try_mount(&mut form)
            .err()
            .expect("second writable mount");
        assert!(error.contains("already in use"), "{error}");
        drop(first);
        assert!(super::try_mount(&mut form).is_ok());
    });
}

#[test]
fn canceling_file_open_preserves_the_current_folder_and_clipboard() {
    with_mounted_volume(|mut mv| {
        let original = mv.path.clone();
        let folder = mv.img.mkdir(b"Project").unwrap();
        mv.img.add_file(b"Note", b"clipboard contents").unwrap();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, vec![]);
        choose_entry_action(&mut app, &ctx, "Note", true, "Copy");
        let output = frame(&mut app, &ctx, vec![]);
        click(
            &mut app,
            &ctx,
            entry_position(&output, "Project", true),
            PointerButton::Primary,
        );

        click_control(&mut app, &ctx, "File");
        click_control(&mut app, &ctx, "Open ISO...");
        with_test_image(|replacement| {
            form(&mut app).select_image(replacement.to_owned(), &ctx);
            wait_for_scan(&mut app, &ctx);
            click_control(&mut app, &ctx, "Enter offset manually");
            form(&mut app).byte_offset_text = "1".into();
            open(&mut app, &ctx);
            assert!(form(&mut app).error.is_some(), "invalid offset should fail");
        });
        let lock_during_open = paladin_core::open_image_for_edit(&original).err();
        click_control(&mut app, &ctx, "Cancel");

        let AppState::Mounted(mv) = &app.state else {
            panic!("canceling Open lost the mounted image");
        };
        assert_eq!(mv.path, original);
        assert_eq!(mv.current_dir_clus, folder);
        assert_eq!(mv.breadcrumbs.last().unwrap().name, b"Project");
        assert_eq!(
            lock_during_open
                .expect("original mount lost its lock")
                .kind(),
            std::io::ErrorKind::WouldBlock
        );
        click_control(&mut app, &ctx, "Edit");
        click_control(&mut app, &ctx, "Paste");
        let AppState::Mounted(mv) = &mut app.state else {
            panic!("expected the original mount after Paste");
        };
        assert_eq!(mv.img.open("/Project/Note").unwrap(), b"clipboard contents");
        assert_eq!(mv.img.open("/Note").unwrap(), b"clipboard contents");
    });
}

#[test]
fn single_volume_is_preselected_and_opens() {
    with_test_image(|path| {
        let ctx = egui::Context::default();
        let mut app = select_image(&ctx, path);
        wait_for_scan(&mut app, &ctx);
        assert_eq!(form(&mut app).selected_offset().unwrap(), 0);
        open(&mut app, &ctx);
        assert!(matches!(app.state, AppState::Mounted(ref mv) if mv.volume_byte_offset == 0));
    });
}

#[test]
fn boot_status_is_unknown_during_an_edit_and_rescan_releases_the_read_lock() {
    with_test_image(|path| {
        let editor = paladin_core::open_image_for_edit(path).unwrap();
        let ctx = egui::Context::default();
        let mut app = select_image(&ctx, path);
        wait_for_scan(&mut app, &ctx);
        assert_boot_label(&frame(&mut app, &ctx, vec![]), 0, "Boot status unknown");
        assert!(form(&mut app).can_open());

        drop(editor);
        click_control(&mut app, &ctx, "Rescan");
        wait_for_scan(&mut app, &ctx);
        assert_boot_label(&frame(&mut app, &ctx, vec![]), 0, "Not bootable");
        open(&mut app, &ctx);
        assert!(matches!(app.state, AppState::Mounted(ref mv) if !mv.read_only));
    });
}

#[test]
fn boot_labels_follow_their_volumes_before_selection_and_after_rescan() {
    let Some(stock) = crate::stock_iso() else {
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("mixed.img");
    let mut bytes = fs::read(stock).unwrap();
    // Add a separate data volume in the unused ISO system area.
    RedSeaFormatter::format(&mut std::io::Cursor::new(&mut bytes[..]), 16, 0, 0).unwrap();
    fs::write(&path, &bytes).unwrap();
    let ctx = egui::Context::default();
    let mut app = select_image(&ctx, &path);
    let optical = paladin_core::iso::VOLUME_BYTE_OFFSET;
    for (pass, expected) in ["Bootable", "Not bootable", "Bootable"]
        .into_iter()
        .enumerate()
    {
        if pass != 0 {
            // Damage and then restore the stock El Torito catalog checksum.
            bytes[20 * 2048 + 28] ^= 1;
            fs::write(&path, &bytes).unwrap();
            click_control(&mut app, &ctx, "Rescan");
        }
        wait_for_scan(&mut app, &ctx);
        assert_eq!(form(&mut app).choice, OffsetChoice::Unselected);
        let output = frame(&mut app, &ctx, vec![]);
        let data_x = assert_boot_label(&output, 0, "Not bootable");
        let optical_x = assert_boot_label(&output, optical, expected);
        assert!((data_x - optical_x).abs() < 2.0, "{data_x} vs {optical_x}");
    }

    click_control(&mut app, &ctx, "Open read-only");
    click_label(&mut app, &ctx, |text| text == "Bootable");
    open(&mut app, &ctx);
    assert!(
        matches!(app.state, AppState::Mounted(ref mv) if mv.read_only && mv.volume_byte_offset == optical)
    );
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn replaced_image_with_identical_bytes_requires_a_new_scan_in_either_mode() {
    for read_only in [true, false] {
        with_test_image(|path| {
            with_test_image(|replacement| {
                let ctx = egui::Context::default();
                let mut app = select_image(&ctx, path);
                form(&mut app).read_only = read_only;
                wait_for_scan(&mut app, &ctx);
                let bytes = fs::read(path).unwrap();
                fs::write(replacement, &bytes).unwrap();
                fs::rename(replacement, path).unwrap();

                open(&mut app, &ctx);
                assert!(
                    form(&mut app)
                        .error
                        .as_deref()
                        .unwrap()
                        .contains("file has changed")
                );
                assert_eq!(fs::read(path).unwrap(), bytes);
                click_control(&mut app, &ctx, "Rescan");
                wait_for_scan(&mut app, &ctx);
                open(&mut app, &ctx);
                assert!(
                    matches!(app.state, AppState::Mounted(ref mv) if mv.read_only == read_only)
                );
            });
        });
    }
}

#[test]
fn changed_volume_id_geometry_or_extent_rejects_the_detected_choice() {
    for change in ["volume ID", "sector count", "extent", "root"] {
        with_test_image(|path| {
            let ctx = egui::Context::default();
            let mut app = select_image(&ctx, path);
            wait_for_scan(&mut app, &ctx);
            let mut bytes = fs::read(path).unwrap();
            match change {
                "volume ID" => bytes[40] ^= 1,
                "sector count" => bytes[16..24].copy_from_slice(&63_i64.to_le_bytes()),
                "extent" => bytes.truncate(bytes.len() - 512),
                "root" => {
                    let root = i64::from_le_bytes(bytes[24..32].try_into().unwrap());
                    bytes[usize::try_from(root).unwrap() * 512 + 2] = b'X';
                }
                _ => unreachable!(),
            }
            fs::write(path, &bytes).unwrap();

            open(&mut app, &ctx);
            let error = form(&mut app).error.as_deref().unwrap();
            assert!(error.contains("volume has changed"), "{change}: {error}");
            assert_eq!(fs::read(path).unwrap(), bytes);
            if change == "volume ID" {
                click_control(&mut app, &ctx, "Enter offset manually");
                open(&mut app, &ctx);
                assert!(matches!(app.state, AppState::Mounted(_)));
            }
        });
    }
}

#[test]
fn stale_second_volume_preserves_the_first_mount_and_its_writer_lock() {
    with_test_image(|path| {
        let offset = append_second_volume(path);
        let ctx = egui::Context::default();
        let mut app = select_image(&ctx, path);
        wait_for_scan(&mut app, &ctx);
        let mut bytes = fs::read(path).unwrap();
        bytes[usize::try_from(offset).unwrap() + 40] ^= 1;
        fs::write(path, &bytes).unwrap();
        let first = super::mount_image(path.to_owned(), 0).unwrap();
        let first_boot = *first.img.boot();
        form(&mut app).previous = Some(Box::new(first));
        let label = format!("0x{offset:X} ");
        click_label(&mut app, &ctx, |text| text.starts_with(&label));

        open(&mut app, &ctx);
        assert!(
            form(&mut app)
                .error
                .as_deref()
                .unwrap()
                .contains("volume has changed")
        );
        click_control(&mut app, &ctx, "Cancel");
        let AppState::Mounted(mv) = &app.state else {
            panic!("first volume was lost");
        };
        assert_eq!(mv.volume_byte_offset, 0);
        assert_eq!(mv.img.boot(), &first_boot);
        assert_eq!(
            paladin_core::open_image_for_edit(path).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(fs::read(path).unwrap(), bytes);
    });
}

#[test]
fn picker_requires_a_choice_and_mounts_the_selected_volume() {
    with_test_image(|path| {
        let offset = append_second_volume(path);
        let before = fs::read(path).unwrap();

        let ctx = egui::Context::default();
        let mut app = select_image(&ctx, path);
        wait_for_scan(&mut app, &ctx);
        open(&mut app, &ctx);
        assert!(form(&mut app).selected_offset().is_err());
        let label = format!("0x{offset:X} ");
        click_label(&mut app, &ctx, |text| text.starts_with(&label));
        open(&mut app, &ctx);
        let AppState::Mounted(mv) = &mut app.state else {
            panic!("failed to mount second volume")
        };
        assert_eq!(mv.volume_byte_offset, offset);
        assert_eq!(mv.img.open("/Marker").unwrap(), b"second volume");
        assert_eq!(fs::read(path).unwrap(), before);
    });
}

#[test]
fn manual_offset_opens_an_unaligned_volume_after_an_empty_scan() {
    with_test_image(|path| {
        let mut image = vec![0; 37];
        image.extend(fs::read(path).unwrap());
        fs::write(path, &image).unwrap();

        let ctx = egui::Context::default();
        let mut app = select_image(&ctx, path);
        wait_for_scan(&mut app, &ctx);
        assert!(
            matches!(&form(&mut app).detection, Detection::Ready(scan) if scan.volumes.is_empty())
        );
        click_label(&mut app, &ctx, |text| text == "Enter offset manually");
        form(&mut app).byte_offset_text = "0x25".to_owned();
        open(&mut app, &ctx);
        assert!(matches!(app.state, AppState::Mounted(ref mv) if mv.volume_byte_offset == 37));
    });
}

#[test]
fn changing_images_discards_the_first_scan_and_preserves_a_later_manual_choice() {
    with_test_image(|first| {
        with_test_image(|second| {
            let mut image = vec![0; 512];
            image.extend(fs::read(second).unwrap());
            fs::write(second, image).unwrap();

            let ctx = egui::Context::default();
            let mut app = select_image(&ctx, first);
            let form = form(&mut app);
            form.select_image(second.to_owned(), &ctx);
            form.choice = OffsetChoice::Manual;
            form.byte_offset_text = "123".to_owned();
            wait_for_scan(&mut app, &ctx);
            let AppState::MountDialog(form) = &app.state else {
                unreachable!()
            };
            assert!(
                matches!(&form.detection, Detection::Ready(scan) if scan.volumes.len() == 1 && scan.volumes[0].volume.byte_offset == 512)
            );
            assert_eq!(form.selected_offset().unwrap(), 123);
        })
    });
}

#[test]
fn file_open_can_retry_another_volume_in_the_current_image() {
    with_test_image(|path| {
        let offset = append_second_volume(path);
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(super::mount_image(path.to_owned(), 0).unwrap())),
        };
        let ctx = egui::Context::default();
        click_control(&mut app, &ctx, "File");
        click_control(&mut app, &ctx, "Open ISO...");
        let mount = form(&mut app);
        mount.select_image(path.to_owned(), &ctx);
        mount.choice = OffsetChoice::Manual;
        mount.byte_offset_text = fs::metadata(path).unwrap().len().to_string();
        wait_for_scan(&mut app, &ctx);
        open(&mut app, &ctx);
        assert!(form(&mut app).error.is_some());
        assert_eq!(
            paladin_core::open_image_for_edit(path).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );

        form(&mut app).byte_offset_text = offset.to_string();
        open(&mut app, &ctx);
        let AppState::Mounted(mv) = &mut app.state else {
            panic!("retry failed to open the second volume");
        };
        assert_eq!(mv.volume_byte_offset, offset);
        assert_eq!(mv.img.open("/Marker").unwrap(), b"second volume");
        assert_eq!(
            paladin_core::open_image_for_edit(path).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    });
}
