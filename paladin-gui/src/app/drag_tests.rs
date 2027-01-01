use super::{
    apply_paste, apply_pending_drop, dispatch_drop, import_tests::import_bytes, try_mount,
};
use crate::state::{
    AppState, BreadcrumbEntry, Clipboard, ClipboardMode, EntrySource, MountForm, MountedVolume,
    PendingAction,
};
use paladin_core::{RedSeaFormatter, RedSeaImage, SECTOR_SIZE};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

// Use the same file-backed mount as the GUI. Exclusive creation keeps the tests
// independent of both user images and other tests running at the same time.
struct TempImage(PathBuf);

impl Drop for TempImage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) fn with_volume(test: impl FnOnce(&mut MountedVolume)) {
    with_mounted_volume(|mut volume| test(&mut volume));
}

pub(super) fn with_mounted_volume(test: impl FnOnce(MountedVolume)) {
    with_mounted_volume_of_size(64, test);
}

pub(super) fn with_mounted_volume_of_size(sectors: u32, test: impl FnOnce(MountedVolume)) {
    with_image_of_size(sectors, |path| test(mount_test_image(path)));
}

fn mount_test_image(path: &Path) -> MountedVolume {
    try_mount(&mut MountForm {
        path: Some(path.to_owned()),
        byte_offset_text: "0".into(),
        choice: crate::dialogs::mount::OffsetChoice::Manual,
        ..MountForm::default()
    })
    .unwrap()
}

pub(super) fn with_test_image(test: impl FnOnce(&Path)) {
    with_image_of_size(64, test);
}

fn with_image_of_size(sectors: u32, test: impl FnOnce(&Path)) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "paladin-drag-{}-{}.img",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = File::create_new(&path).expect("create test image");
    let image = TempImage(path);
    file.set_len(u64::from(sectors) * 512).unwrap();
    RedSeaFormatter::format(&mut file, i64::from(sectors), 0, 0).unwrap();
    drop(file);
    test(&image.0);
}

pub(super) fn source(mv: &mut MountedVolume, parent: i64, name: &[u8]) -> EntrySource {
    let (index, _) = crate::state::unique_live_record(&mut mv.img, parent, name).unwrap();
    EntrySource {
        parent,
        index,
        name: name.to_vec(),
    }
}

#[test]
fn drop_into_root_moves_once_and_preserves_clipboard() {
    with_volume(|mv| {
        let root = mv.img.boot().root_clus;
        let src = mv.img.mkdir(b"src").unwrap();
        mv.img.add_file_in(src, b"note", b"text").unwrap();
        mv.img.add_file(b"keep", b"clipboard source").unwrap();
        mv.clipboard = Some(Clipboard {
            source: source(mv, root, b"keep"),
            source_display: "keep".into(),
            is_dir: false,
            mode: ClipboardMode::Copy,
        });

        let source = source(mv, src, b"note");

        dispatch_drop(mv, source, root);
        assert!(
            mv.img.stat("/src/note").is_ok(),
            "rendering only queues the move"
        );
        apply_pending_drop(mv);
        apply_pending_drop(mv); // next frame must not retry a consumed move
        assert!(mv.pending.is_none());
        assert!(mv.img.stat("/src/note").is_err());
        assert_eq!(mv.img.open("/note").unwrap(), b"text");
        let clip = mv.clipboard.as_ref().expect("keep pending copy");
        assert_eq!(clip.source.name, b"keep");
        assert_eq!(clip.source.parent, root);
        assert!(clip.mode == ClipboardMode::Copy);
    });
}

#[test]
fn drop_into_current_parent_is_silent_and_byte_identical() {
    with_volume(|mv| {
        let root = mv.img.boot().root_clus;
        mv.img.add_file(b"note", b"text").unwrap();
        let before = fs::read(&mv.path).unwrap();
        let source = source(mv, root, b"note");
        dispatch_drop(mv, source, root);
        apply_pending_drop(mv);
        assert!(mv.pending.is_none());
        assert_eq!(fs::read(&mv.path).unwrap(), before);
    });
}

fn assert_drop_refused(mv: &mut MountedVolume, source: EntrySource, dst: i64) {
    let before = fs::read(&mv.path).unwrap();
    dispatch_drop(mv, source, dst);
    apply_pending_drop(mv);
    let Some(PendingAction::DropResult { results }) = &mv.pending else {
        panic!("expected a drop error modal");
    };
    assert!(matches!(results.as_slice(), [(_, Err(_))]));
    assert_eq!(fs::read(&mv.path).unwrap(), before);
}

#[test]
fn drop_directory_into_descendant_reports_error_and_preserves_image() {
    with_volume(|mv| {
        let root = mv.img.boot().root_clus;
        let src = mv.img.mkdir(b"src").unwrap();
        let child = mv.img.mkdir_in(src, b"child").unwrap();
        let source = source(mv, root, b"src");
        assert_drop_refused(mv, source, child);
    });
}

#[test]
fn drop_over_existing_name_reports_error_and_preserves_image() {
    with_volume(|mv| {
        let root = mv.img.boot().root_clus;
        let dst = mv.img.mkdir(b"dst").unwrap();
        mv.img.add_file(b"note", b"source").unwrap();
        mv.img.add_file_in(dst, b"note", b"destination").unwrap();
        let source = source(mv, root, b"note");
        assert_drop_refused(mv, source, dst);
    });
}

#[test]
fn drop_into_full_folder_keeps_view_and_clipboard_on_relocated_directory() {
    with_volume(|mv| {
        let root = mv.img.boot().root_clus;
        let dst = mv.img.mkdir(b"dst").unwrap();
        // The first child occupies the sector after dst, forcing relocation
        // when the five available child slots are exhausted.
        for name in [b"a", b"b", b"c", b"d", b"e"] {
            mv.img.add_file_in(dst, name, b"x").unwrap();
        }
        mv.img.add_file(b"note", b"text").unwrap();
        mv.current_dir_clus = dst;
        mv.breadcrumbs.push(BreadcrumbEntry {
            name: "dst".into(),
            clus: dst,
        });
        mv.clipboard = Some(Clipboard {
            source: source(mv, dst, b"a"),
            source_display: "a".into(),
            is_dir: false,
            mode: ClipboardMode::Copy,
        });

        let source = source(mv, root, b"note");

        dispatch_drop(mv, source, dst);
        apply_pending_drop(mv);
        assert!(mv.pending.is_none());
        let new_dst = mv.img.stat("/dst").unwrap().clus;
        assert_ne!(new_dst, dst, "test requires actual directory relocation");
        assert_eq!(mv.img.open("/dst/note").unwrap(), b"text");
        assert_eq!(mv.current_dir_clus, new_dst);
        assert_eq!(mv.breadcrumbs.last().unwrap().clus, new_dst);
        assert_eq!(mv.clipboard.as_ref().unwrap().source.parent, new_dst);
    });
}

// Build the layout using normal writer operations. Growing source from two
// sectors to three frees space below it for dst to relocate. Truncating at
// source's new location makes the subsequent read of its '..' record fail.
fn prepare_incomplete_source(path: &Path) -> i64 {
    let mut file = File::options().read(true).write(true).open(path).unwrap();
    let mut img = RedSeaImage::mount(&mut file, 0).unwrap();
    let dst = img.mkdir(b"dst").unwrap();
    for name in [b"a", b"b", b"c", b"d", b"e"] {
        img.add_file_in(dst, name, b"x").unwrap();
    }
    let mut source = img.mkdir(b"source").unwrap();
    for n in 0..13 {
        source = img
            .add_file_in_with_parent(source, format!("f{n}").as_bytes(), b"x")
            .unwrap();
    }
    let available = source;
    img.rename_in(source, b"f0", b"renamed").unwrap();
    let source = img.stat("/source").unwrap().clus;
    assert!(source >= available + 2);
    file.set_len(u64::try_from(source).unwrap() * SECTOR_SIZE as u64)
        .unwrap();
    dst
}

#[test]
fn failed_move_into_open_full_folder_keeps_the_next_edit_on_its_live_path() {
    for cut_paste in [true, false] {
        with_test_image(|path| {
            let dst = prepare_incomplete_source(path);
            let before = fs::read(path).unwrap();
            let mut mv = mount_test_image(path);
            let root = mv.current_dir_clus;
            mv.current_dir_clus = dst;
            mv.breadcrumbs.push(BreadcrumbEntry {
                name: "dst".into(),
                clus: dst,
            });
            mv.clipboard = Some(if cut_paste {
                Clipboard {
                    mode: ClipboardMode::Cut,
                    source: source(&mut mv, root, b"source"),
                    source_display: "source".into(),
                    is_dir: true,
                }
            } else {
                Clipboard {
                    mode: ClipboardMode::Copy,
                    source: source(&mut mv, dst, b"a"),
                    source_display: "a".into(),
                    is_dir: false,
                }
            });
            let mut state = AppState::Mounted(Box::new(mv));
            if cut_paste {
                apply_paste(&mut state);
            } else if let AppState::Mounted(mv) = &mut state {
                let source = source(mv, root, b"source");
                dispatch_drop(mv, source, dst);
                apply_pending_drop(mv);
            }
            let AppState::Mounted(mv) = &mut state else {
                panic!("volume closed")
            };
            let Some(PendingAction::DropResult { results }) = mv.pending.take() else {
                panic!("expected a move error")
            };
            assert!(
                matches!(results.as_slice(), [(name, Err(err))]
                if name == "source" && err.contains("I/O error")),
                "{results:?}"
            );
            assert!(
                fs::read(path).unwrap() == before,
                "failed move changed the image"
            );
            assert_eq!(mv.img.stat("/dst").unwrap().clus, dst);
            assert_eq!(mv.current_dir_clus, dst);
            assert_eq!(mv.breadcrumbs.last().unwrap().clus, dst);
            let clip = mv.clipboard.as_ref().unwrap();
            assert_eq!(clip.source.parent, if cut_paste { root } else { dst });

            import_bytes(mv, b"after", b"next edit", false);
            assert_eq!(mv.img.open("/dst/after").unwrap(), b"next edit");
            let new_dst = mv.img.stat("/dst").unwrap().clus;
            assert_ne!(new_dst, dst, "the full destination must relocate");
            assert_eq!(mv.current_dir_clus, new_dst);
            assert_eq!(mv.breadcrumbs.last().unwrap().clus, new_dst);
            assert_eq!(
                mv.clipboard.as_ref().unwrap().source.parent,
                if cut_paste { root } else { new_dst }
            );
        });
    }
}

#[test]
fn moving_an_open_folders_ancestor_rebuilds_its_live_breadcrumb_trail() {
    with_volume(|mv| {
        let root = mv.img.boot().root_clus;
        let src = mv.img.mkdir(b"src").unwrap();
        let open = mv.img.mkdir_in(src, b"open").unwrap();
        let dst = mv.img.mkdir(b"dst").unwrap();
        // A native relocation can leave open/.. pointing to a sector now owned by a file.
        mv.img.add_file(b"former-parent", b"repurposed").unwrap();
        let former = mv.img.stat("/former-parent").unwrap().clus;
        let mut body = mv.img.read_sectors(open, 1).unwrap();
        let dotdot = &mut body[paladin_core::DIR_ENTRY_SIZE..2 * paladin_core::DIR_ENTRY_SIZE];
        assert_eq!(paladin_core::DirEntry::parse(dotdot).unwrap().name, b"..");
        dotdot[40..48].copy_from_slice(&former.to_le_bytes());
        mv.img.write_sectors(open, &body).unwrap();
        mv.current_dir_clus = open;
        for (name, clus) in [("src", src), ("open", open)] {
            mv.breadcrumbs.push(BreadcrumbEntry {
                name: name.into(),
                clus,
            });
        }

        let source = source(mv, root, b"src");

        dispatch_drop(mv, source, dst);
        apply_pending_drop(mv);
        assert!(mv.pending.is_none());
        assert_eq!(mv.img.stat("/dst/src/open").unwrap().clus, open);
        assert_eq!(mv.current_dir_clus, open);
        let trail: Vec<_> = mv
            .breadcrumbs
            .iter()
            .map(|b| (b.name.as_slice(), b.clus))
            .collect();
        assert_eq!(
            trail,
            [
                (b"/".as_slice(), root),
                (b"dst", dst),
                (b"src", src),
                (b"open", open)
            ]
        );
        import_bytes(mv, b"after", b"next edit", false);
        assert_eq!(mv.img.open("/dst/src/open/after").unwrap(), b"next edit");
        assert_eq!(mv.img.open("/former-parent").unwrap(), b"repurposed");
    });
}

#[test]
fn a_modal_discards_both_new_and_already_queued_drops() {
    with_volume(|mv| {
        let root = mv.img.boot().root_clus;
        let dst = mv.img.mkdir(b"dst").unwrap();
        mv.img.add_file(b"note", b"text").unwrap();
        let before = fs::read(&mv.path).unwrap();
        for modal_first in [true, false] {
            // Both orders are possible within a frame when a panel queues a
            // drop and another input handler opens a dialog.
            let dialog = Some(PendingAction::NewFolder {
                name: "draft".into(),
                error: None,
            });
            if modal_first {
                mv.pending = dialog;
                let source = source(mv, root, b"note");
                dispatch_drop(mv, source, dst);
                mv.pending = None; // closed between capture and drain
            } else {
                let source = source(mv, root, b"note");
                dispatch_drop(mv, source, dst);
                mv.pending = dialog;
            }
            apply_pending_drop(mv);
            if !modal_first {
                assert!(
                    matches!(&mv.pending, Some(PendingAction::NewFolder { name, .. }) if name == "draft")
                );
            }
            mv.pending = None;
            apply_pending_drop(mv); // closing the modal must not replay the drop
            assert_eq!(fs::read(&mv.path).unwrap(), before);
        }
    });
}
