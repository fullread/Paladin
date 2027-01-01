use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{self, RawInput};

use super::{
    apply_paste,
    drag_tests::{with_mounted_volume, with_test_image, with_volume},
    preview_save_tests::confirm_save,
    process_dropped_files,
};
use crate::state::{AppState, BreadcrumbEntry, Clipboard, ClipboardMode, MountedVolume};
use crate::{dialogs::save_preview, panels::preview};

/// Model a native drag without reading the source into memory ahead of the import.
pub(super) fn host_drop(path: PathBuf) -> egui::DroppedFileHandle {
    #[derive(Debug)]
    struct HostDrop(PathBuf);

    impl egui::DroppedFile for HostDrop {
        fn path(&self) -> &Path {
            &self.0
        }

        fn bytes(&self) -> Result<Vec<u8>, String> {
            panic!("native imports must stream the file from its path")
        }
    }

    Arc::new(HostDrop(path))
}

fn open_full_destination(mv: &mut MountedVolume) -> i64 {
    let dst = mv.img.mkdir(b"dst").unwrap();
    for name in [b"a", b"b", b"c", b"d", b"e"] {
        mv.img.add_file_in(dst, name, b"existing").unwrap();
    }
    mv.current_dir_clus = dst;
    mv.breadcrumbs.push(BreadcrumbEntry {
        name: "dst".into(),
        clus: dst,
    });
    dst
}

#[test]
fn files_in_one_host_drop_follow_a_relocated_destination() {
    with_volume(|mv| {
        let dst = open_full_destination(mv);
        super::preview_save_tests::preview_file(mv, "/dst/a");
        preview::load_range(mv, 1, 3).unwrap();
        mv.clipboard = Some(Clipboard {
            mode: ClipboardMode::Copy,
            source: super::drag_tests::source(mv, dst, b"a"),
            source_display: "a".into(),
            is_dir: false,
        });

        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let paths = [
            manifest.join("Cargo.toml"),
            manifest.join("../rust-toolchain.toml"),
        ];
        let input = RawInput {
            dropped_files: paths.iter().cloned().map(host_drop).collect(),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let _ = super::test_frame(&ctx, input, |ui| process_dropped_files(ui.ctx(), mv));
        assert!(mv.pending.is_none());
        let new_parent = mv.img.stat("/dst").unwrap().clus;
        assert_ne!(new_parent, dst);
        assert_eq!(mv.current_dir_clus, new_parent);
        assert_eq!(mv.breadcrumbs.last().unwrap().clus, new_parent);
        assert_eq!(mv.clipboard.as_ref().unwrap().source.parent, new_parent);
        let _ = super::test_frame(&ctx, RawInput::default(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| crate::panels::listing::show(ui, mv));
        });
        let selected = mv
            .selected_target()
            .expect("import keeps the selected file");
        assert_eq!(selected.parent, new_parent);
        assert_eq!(selected.entry.name, b"a");
        let page = &mv
            .preview
            .as_ref()
            .expect("import keeps the preview")
            .stored;
        assert_eq!((page.offset, page.bytes.as_slice()), (1, &b"xis"[..]));
        for path in paths {
            let name = path.file_name().unwrap().to_str().unwrap();
            assert_eq!(
                mv.img.open(&format!("/dst/{name}")).unwrap(),
                std::fs::read(path).unwrap()
            );
        }
    });
}

#[test]
fn dropped_host_folder_populates_the_highlighted_directory_after_relocation() {
    with_volume(|mv| {
        let target = open_full_destination(mv);
        let temp = mv.path.with_extension("host-folders");
        std::fs::create_dir(&temp).unwrap();
        let folder = temp.join("Project");
        std::fs::create_dir_all(folder.join("Sources")).unwrap();
        std::fs::write(folder.join("Sources/Main.HC"), b"U0 Main() {}").unwrap();
        mv.current_dir_clus = mv.img.boot().root_clus;
        mv.breadcrumbs.truncate(1);
        let ctx = egui::Context::default();
        let input = RawInput {
            dropped_files: vec![host_drop(folder)],
            events: vec![egui::Event::PointerMoved(egui::pos2(20.0, 20.0))],
            ..Default::default()
        };
        let _ = super::test_frame(&ctx, input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let response = ui.allocate_response(egui::vec2(100.0, 100.0), egui::Sense::click());
                super::transfer::host_target(&response, target, "/dst");
            });
            process_dropped_files(ui.ctx(), mv);
        });
        assert!(mv.pending.is_none());
        assert!(mv.img.stat("/Project").is_err());
        assert_eq!(
            mv.img.open("/dst/Project/Sources/Main.HC").unwrap(),
            b"U0 Main() {}"
        );
        assert_ne!(mv.img.stat("/dst").unwrap().clus, target);
        std::fs::remove_dir_all(temp).unwrap();
    });
}

#[test]
fn pasting_a_file_follows_the_destination_after_growth() {
    with_mounted_volume(|mut mv| {
        let root = mv.current_dir_clus;
        let dst = open_full_destination(&mut mv);
        mv.img.add_file(b"copy", b"source bytes").unwrap();
        mv.clipboard = Some(Clipboard {
            mode: ClipboardMode::Copy,
            source: super::drag_tests::source(&mut mv, root, b"copy"),
            source_display: "copy".into(),
            is_dir: false,
        });
        let mut state = AppState::Mounted(Box::new(mv));
        apply_paste(&mut state);
        let AppState::Mounted(mv) = &mut state else {
            panic!("volume closed")
        };
        assert!(mv.pending.is_none());
        let parent = mv.img.stat("/dst").unwrap().clus;
        assert_ne!(parent, dst);
        assert_eq!(mv.current_dir_clus, parent);
        assert_eq!(mv.breadcrumbs.last().unwrap().clus, parent);
        assert_eq!(mv.img.open("/dst/copy").unwrap(), b"source bytes");
    });
}

#[test]
fn compressed_import_previews_a_prefix_and_saves_both_complete_representations() {
    with_volume(|mv| {
        let dst = open_full_destination(mv);
        let original = vec![b'X'; preview::PREVIEW_BYTE_CAP + 100];
        import_bytes(mv, b"Notes", &original, true);
        let entry = mv.img.stat("/dst/Notes..Z").unwrap();
        assert!(entry.attr.is_compressed());
        assert_ne!(mv.current_dir_clus, dst);
        assert_eq!(mv.current_dir_clus, mv.img.stat("/dst").unwrap().clus);

        let index = mv
            .img
            .read_dir(mv.current_dir_clus)
            .unwrap()
            .into_iter()
            .position(|record| record == entry)
            .unwrap();
        mv.select_live(index, &entry);
        preview::load(mv, &entry);
        let loaded = mv.preview.as_ref().unwrap();
        assert!(loaded.show_expanded);
        let expanded = loaded.expanded.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(expanded.bytes, original[..preview::PREVIEW_BYTE_CAP]);
        assert_eq!(expanded.total_size, original.len() as u64);

        with_test_image(|destination| {
            save_preview::open(mv);
            confirm_save(mv, |_| Some(destination.into()));
            assert_eq!(std::fs::read(destination).unwrap(), original);
            mv.preview.as_mut().unwrap().show_expanded = false;
            save_preview::open(mv);
            confirm_save(mv, |_| Some(destination.into()));
            assert_eq!(
                std::fs::read(destination).unwrap(),
                mv.img.read_file(&entry).unwrap()
            );
        });
    });
}

#[test]
fn raw_import_of_a_damaged_archive_keeps_its_stored_bytes_inspectable() {
    with_volume(|mv| {
        let damaged = b"not a TempleOS archive";
        import_bytes(mv, b"Bad.Z", damaged, false);
        let entry = mv.img.stat("/Bad.Z").unwrap();
        assert!(!entry.attr.is_compressed());
        preview::load(mv, &entry);
        let loaded = mv.preview.as_ref().unwrap();
        assert!(!loaded.show_expanded);
        assert!(matches!(&loaded.expanded, Some(Err(_))));
        assert_eq!(loaded.stored.bytes, damaged);
    });
}

/// Feed an ordinary host file through the shared GUI import path.
pub(super) fn import_bytes(mv: &mut MountedVolume, name: &[u8], bytes: &[u8], compress: bool) {
    let host = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(host.path(), bytes).unwrap();
    super::import_host_file(mv, mv.current_dir_clus, name, host.path(), compress).unwrap();
}

#[test]
fn host_import_refuses_oversized_sources_in_the_dialog_and_drop_before_growth_commits() {
    use crate::state::PendingAction;

    with_mounted_volume(|mut mv| {
        let dst = open_full_destination(&mut mv);
        let before = std::fs::read(&mv.path).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("Large");
        let file = std::fs::File::create_new(&source).unwrap();
        file.set_len(8 * 1024 * 1024).unwrap();
        drop(file);
        let ctx = egui::Context::default();
        mv.pending = Some(PendingAction::NewFile {
            host_path: Some(source.clone()),
            host_size: Some(1),
            name: "Large".into(),
            compress: false,
            error: None,
        });
        let mut app = super::PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        super::dialog_tests::click_control(&mut app, &ctx, "Create");
        let AppState::Mounted(mv) = &mut app.state else {
            panic!("volume closed")
        };
        assert!(
            matches!(mv.pending.take(), Some(PendingAction::NewFile { error: Some(e), .. }) if e.contains("volume full"))
        );
        assert_eq!(std::fs::read(&mv.path).unwrap(), before);
        let input = RawInput {
            dropped_files: vec![host_drop(source)],
            ..Default::default()
        };
        let _ = super::test_frame(&ctx, input, |ui| process_dropped_files(ui.ctx(), mv));
        let Some(PendingAction::DropResult { results }) = mv.pending.take() else {
            panic!("expected failed drop")
        };
        assert!(
            matches!(results.as_slice(), [(name, Err(e))] if name == "Large" && e.contains("volume full"))
        );
        assert_eq!(std::fs::read(&mv.path).unwrap(), before);
        assert_eq!(mv.current_dir_clus, dst);
    });
}

#[test]
fn picked_files_follow_a_relocated_folder_and_continue_after_a_name_conflict() {
    with_volume(|mv| {
        let old = open_full_destination(mv);
        let host = tempfile::tempdir().unwrap();
        let paths = ["First", "a", "Last.Z"].map(|name| host.path().join(name));
        for (path, bytes) in paths
            .iter()
            .zip([&b"one"[..], b"replacement", b"\xff\0\x03"])
        {
            std::fs::write(path, bytes).unwrap();
        }
        super::import_host_paths(mv, mv.current_dir_clus, &paths);
        let Some(crate::state::PendingAction::DropResult { results }) = mv.pending.take() else {
            panic!("expected a transfer summary");
        };
        assert!(
            matches!(results.as_slice(), [(_, Ok(())), (name, Err(_)), (_, Ok(()))] if name == "a")
        );
        assert_ne!(mv.current_dir_clus, old);
        assert_eq!(mv.current_dir_clus, mv.img.stat("/dst").unwrap().clus);
        assert_eq!(mv.img.open("/dst/First").unwrap(), b"one");
        assert_eq!(mv.img.open("/dst/a").unwrap(), b"existing");
        assert_eq!(mv.img.open("/dst/Last.Z").unwrap(), b"\xff\0\x03");
    });
}

#[cfg(unix)]
#[test]
fn picked_and_dropped_files_round_trip_distinct_non_utf8_names() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let host = tempfile::tempdir().unwrap();
    let names = [b"X\xfe.TXT", b"X\xff.TXT"];
    let paths = names.map(|name| host.path().join(OsStr::from_bytes(name)));
    for (path, name) in paths.iter().zip(names) {
        std::fs::write(path, [name[1]]).unwrap();
    }

    for dropped in [false, true] {
        with_volume(|mv| {
            if dropped {
                let input = RawInput {
                    dropped_files: paths.iter().cloned().map(host_drop).collect(),
                    ..Default::default()
                };
                let ctx = egui::Context::default();
                let _ = super::test_frame(&ctx, input, |ui| process_dropped_files(ui.ctx(), mv));
            } else {
                super::import_host_paths(mv, mv.current_dir_clus, &paths);
            }
            assert!(mv.pending.is_none());
            let output = host.path().join(if dropped { "drop" } else { "picker" });
            paladin_core::transfer::export_folder(&mut mv.img, "/", &output).unwrap();
            for name in names {
                let entry = mv.img.stat_bytes(name).unwrap();
                assert_eq!(entry.name, name);
                assert_eq!(
                    std::fs::read(output.join(OsStr::from_bytes(name))).unwrap(),
                    [name[1]]
                );
            }

            // A real collision must identify the conflicting names separately.
            super::import_host_paths(mv, mv.current_dir_clus, &paths);
            let Some(crate::state::PendingAction::DropResult { results }) = mv.pending.take()
            else {
                panic!("expected duplicate names");
            };
            assert!(matches!(results.as_slice(), [(a, Err(_)), (b, Err(_))]
                if a == r"X\xFE.TXT" && b == r"X\xFF.TXT"));
        });
    }
}

#[cfg(unix)]
#[test]
fn add_file_preserves_raw_default_names_and_accepts_an_explicit_override() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    with_mounted_volume(|mv| {
        let host = tempfile::tempdir().unwrap();
        let source = host.path().join(OsStr::from_bytes(b"X\xff.HC"));
        std::fs::write(&source, b"source").unwrap();
        let ctx = egui::Context::default();
        let mut app = super::PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        for (override_name, compress, stored) in [
            ("", false, b"X\xff.HC".as_slice()),
            ("", true, b"X\xff.HC.Z"),
            ("New.HC", false, b"New.HC"),
        ] {
            let AppState::Mounted(mv) = &mut app.state else {
                panic!("volume closed")
            };
            mv.pending = Some(crate::state::PendingAction::NewFile {
                host_path: Some(source.clone()),
                host_size: Some(6),
                name: override_name.into(),
                compress,
                error: None,
            });
            super::dialog_tests::click_control(&mut app, &ctx, "Create");
            let AppState::Mounted(mv) = &mut app.state else {
                panic!("volume closed")
            };
            assert!(mv.pending.is_none());
            let entry = mv.img.stat_bytes(stored).unwrap();
            let mut bytes = mv.img.read_file(&entry).unwrap();
            if compress {
                bytes = paladin_core::compression::decompress(&bytes).unwrap();
            }
            assert_eq!(bytes, b"source");
        }
    });
}

#[test]
fn escaped_labels_in_tree_and_listing_keep_raw_file_targets() {
    use super::clipboard_tests::{click, frame};
    use super::drag_ui_tests::entry_position;
    use super::{MenuAction, apply_menu_action};

    with_mounted_volume(|mut mv| {
        mv.img.add_file(b"X\xfe.TXT", b"one").unwrap();
        mv.img.add_file(b"X\xff.TXT", b"two").unwrap();
        let mut app = super::PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, vec![]);
        for (label, raw, listing) in [
            (r"X\xFE.TXT", b"X\xfe.TXT", true),
            (r"X\xFF.TXT", b"X\xff.TXT", false),
        ] {
            let output = frame(&mut app, &ctx, vec![]);
            let tree = entry_position(&output, label, false);
            let row = entry_position(&output, label, true);
            assert!(tree.x < row.x);
            click(
                &mut app,
                &ctx,
                if listing { row } else { tree },
                egui::PointerButton::Primary,
            );
            apply_menu_action(&mut app.state, MenuAction::Copy);
            let AppState::Mounted(mv) = &mut app.state else {
                panic!("volume closed")
            };
            assert_eq!(mv.selected_target().unwrap().entry.name, raw);
            assert_eq!(mv.clipboard.as_ref().unwrap().source.name, raw);
        }
    });
}
