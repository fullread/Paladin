use std::io::{Cursor, Read, Seek};

use paladin_core::{DIR_ENTRY_SIZE, DirEntry, RedSeaFormatter, RedSeaImage, SECTOR_SIZE};

#[path = "support/limited_writes.rs"]
mod limited_writes;
mod support;
use limited_writes::LimitedWrites;
use support::TornWrite;

fn check_allocated_directory<R: Read + Seek>(
    image: &mut RedSeaImage<R>,
    bits: &[u8],
    cluster: i64,
) {
    let body = image.read_sectors(cluster, 1).unwrap();
    let entry = DirEntry::parse(&body).unwrap();
    assert!(entry.attr.is_dir());
    assert_eq!(entry.clus, cluster);
    let first =
        usize::try_from(cluster - image.boot().drv_offset - image.boot().bitmap_sects).unwrap();
    let count = usize::try_from(entry.size).unwrap().div_ceil(SECTOR_SIZE);
    for bit in first..first + count {
        assert_ne!(
            bits[bit / 8] & (1 << (bit % 8)),
            0,
            "reachable directory at {cluster} includes a free sector"
        );
    }
}

#[test]
fn every_published_directory_pointer_references_allocated_storage_during_relocation() {
    for move_root in [false, true] {
        let mut original = vec![0; 64 * SECTOR_SIZE];
        let mut backing = Cursor::new(original.as_mut_slice());
        // Absolute sectors differ from bitmap indices on embedded volumes.
        RedSeaFormatter::format(&mut backing, 64, 88, 0).unwrap();
        let mut image = RedSeaImage::mount(backing, 0).unwrap();
        let parent = if move_root {
            image.boot().root_clus
        } else {
            image.mkdir(b"dst").unwrap()
        };
        let child = image.mkdir_in(parent, b"child").unwrap();
        for i in 0..4 {
            image
                .add_file_in(parent, format!("f{i}").as_bytes(), b"payload")
                .unwrap();
        }

        let mut reached_success = false;
        for limit in 0..32 {
            let mut data = original.clone();
            let result = {
                let source = LimitedWrites {
                    bytes: Cursor::new(data.as_mut_slice()),
                    writes_left: limit,
                    final_bytes: 0,
                };
                let mut mounted = RedSeaImage::mount(source, 0).unwrap();
                // Copy-and-tombstone rename appends a new record to the full
                // directory. The child occupies the adjacent sector.
                mounted.rename_in_with_parent(parent, b"f0", b"renamed")
            };
            let mut image = RedSeaImage::mount(Cursor::new(data), 0).unwrap();
            let root = image.boot().root_clus;
            let current_parent = if move_root {
                root
            } else {
                image.stat("/dst").unwrap().clus
            };
            let up = image
                .read_dir(child)
                .unwrap()
                .into_iter()
                .find(|e| e.name == b"..")
                .unwrap();
            let bits = image.read_bitmap().unwrap();
            // During the cascade an upward and a downward link may refer to
            // different copies. Each must name an allocated, complete body.
            for cluster in [root, current_parent, child, up.clus] {
                check_allocated_directory(&mut image, &bits, cluster);
            }
            if let Ok(returned_parent) = result {
                assert_ne!(
                    parent, current_parent,
                    "fixture must relocate its directory"
                );
                assert_eq!(up.clus, current_parent);
                let old_bit =
                    usize::try_from(parent - image.boot().drv_offset - image.boot().bitmap_sects)
                        .unwrap();
                assert_eq!(bits[old_bit / 8] & (1 << (old_bit % 8)), 0);
                assert_eq!(returned_parent, current_parent);
                assert_eq!(
                    image
                        .rename_in_with_parent(returned_parent, b"renamed", b"renamed")
                        .unwrap(),
                    current_parent
                );
                image
                    .add_file_in(returned_parent, b"next", b"more")
                    .unwrap();
                assert_eq!(
                    image
                        .open(if move_root { "/next" } else { "/dst/next" })
                        .unwrap(),
                    b"more"
                );
                reached_success = true;
                break;
            }
        }
        assert!(reached_success, "operation never completed");
    }
}

#[test]
fn in_place_rename_restores_each_partial_write_and_flush_and_can_retry() {
    let mut before = vec![0xa5; 32 * SECTOR_SIZE];
    let mut backing = Cursor::new(before.as_mut_slice());
    RedSeaFormatter::format(&mut backing, 32, 88, 0).unwrap();
    let mut image = RedSeaImage::mount(backing, 0).unwrap();
    let parent = image.mkdir(b"parent").unwrap();
    let folder = image.mkdir_in(parent, b"folder").unwrap();
    image.add_file_in(folder, b"file", b"contents").unwrap();

    for (dir, old_name, path, calls) in [
        (parent, b"folder".as_slice(), "/parent/new/file", 3),
        (folder, b"file".as_slice(), "/parent/folder/new", 2),
    ] {
        let mut counter = TornWrite::new(&before, usize::MAX);
        let mut healthy = RedSeaImage::mount(&mut counter, 0).unwrap();
        healthy.rename_in_place(dir, old_name, b"new").unwrap();
        let after = healthy.read_sectors(88, 32).unwrap();
        assert_eq!(healthy.open(path).unwrap(), b"contents");
        assert_eq!(counter.calls(), calls);

        for fail_at in 0..calls {
            let mut image = RedSeaImage::mount(TornWrite::new(&before, fail_at), 0).unwrap();
            let error = image.rename_in_place(dir, old_name, b"new").unwrap_err();
            assert!(error.to_string().contains("injected"), "{error}");
            assert!(
                image.read_sectors(88, 32).unwrap() == before,
                "I/O call {fail_at}"
            );
            image.rename_in_place(dir, old_name, b"new").unwrap();
            assert!(image.read_sectors(88, 32).unwrap() == after);
            assert_eq!(image.open(path).unwrap(), b"contents");
        }
    }
}

#[test]
fn directory_rename_rejects_a_misdirected_self_record_without_writing() {
    let mut backing = Cursor::new(vec![0; 32 * SECTOR_SIZE]);
    RedSeaFormatter::format(&mut backing, 32, 0, 0).unwrap();
    let mut image = RedSeaImage::mount(&mut backing, 0).unwrap();
    let parent = image.mkdir(b"parent").unwrap();
    let child = image.mkdir_in(parent, b"child").unwrap();
    let mut body = image.read_sectors(child, 1).unwrap();
    body[40..48].copy_from_slice(&parent.to_le_bytes());
    image.write_sectors(child, &body).unwrap();
    let before = backing.into_inner();

    for in_place in [true, false] {
        let mut storage = TornWrite::new(&before, usize::MAX);
        let mut image = RedSeaImage::mount(&mut storage, 0).unwrap();
        let result = if in_place {
            image.rename_in_place(parent, b"child", b"renamed")
        } else {
            image.rename_in(parent, b"child", b"renamed")
        };
        let error = result.unwrap_err();
        assert!(error.to_string().contains("invalid self record"), "{error}");
        assert!(image.read_sectors(0, 32).unwrap() == before);
        assert_eq!(storage.calls(), 0);
    }
}

#[test]
fn parent_relocation_requires_a_live_dotdot_in_each_child() {
    use paladin_core::{RedSeaError, attr::raw};

    for relocate_root in [false, true] {
        let mut disk = Cursor::new(vec![0; 32 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut disk, 32, 0, 0).unwrap();
        let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
        let parent = if relocate_root {
            image.boot().root_clus
        } else {
            image.mkdir(b"parent").unwrap()
        };
        // The first child blocks in-place growth. Its parent link must stay
        // unchanged even though the malformed child comes later in disk order.
        let first = image.mkdir_in(parent, b"first").unwrap();
        assert_eq!(first, parent + 1);
        let child = image.mkdir_in(parent, b"second").unwrap();
        for name in [b"a", b"b", b"c"] {
            image.add_file_in(parent, name, name).unwrap();
        }
        image.add_file_in(child, b"note", b"contents").unwrap();
        let original_child = image.read_sectors(child, 1).unwrap();
        let up = &original_child[DIR_ENTRY_SIZE..2 * DIR_ENTRY_SIZE];
        let flags = DirEntry::parse(up).unwrap().attr.raw();
        let note = &original_child[2 * DIR_ENTRY_SIZE..3 * DIR_ENTRY_SIZE];

        let mut deleted = up.to_vec();
        deleted[..2].copy_from_slice(&(flags | raw::DELETED).to_le_bytes());
        let mut non_directory = up.to_vec();
        non_directory[..2].copy_from_slice(&(flags & !raw::DIR).to_le_bytes());
        let mut dot = up.to_vec();
        dot[3] = 0; // "." is a directory record, but cannot identify the parent.
        let mut terminator = up.to_vec();
        terminator[2] = 0;
        let mut assert_rejected = |body: &[u8]| {
            let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
            image.write_sectors(child, body).unwrap();
            let before = disk.get_ref().clone();

            let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
            let error = image.add_file_in(parent, b"new", b"payload").unwrap_err();
            assert!(
                matches!(error, RedSeaError::InvariantViolation { .. }),
                "{error}"
            );
            assert_eq!(disk.get_ref(), &before);
        };
        for slot in [note, &deleted, &non_directory, &dot, &terminator] {
            let mut body = original_child.clone();
            body[DIR_ENTRY_SIZE..2 * DIR_ENTRY_SIZE].copy_from_slice(slot);
            if slot == note {
                body[2 * DIR_ENTRY_SIZE..3 * DIR_ENTRY_SIZE].fill(0);
            }
            assert_rejected(&body);
        }

        // The physical sector still contains a plausible parent record in
        // both cases, even though slot zero cannot establish that it owns it.
        let mut short_child = original_child.clone();
        short_child[48..56].copy_from_slice(&i64::try_from(DIR_ENTRY_SIZE).unwrap().to_le_bytes());
        assert_rejected(&short_child);
        let mut file_as_self = original_child.clone();
        file_as_self[..DIR_ENTRY_SIZE].copy_from_slice(note);
        assert_rejected(&file_as_self);

        // A genuine parent record may still reference a former parent sector.
        let mut valid_child = original_child;
        let cluster = DIR_ENTRY_SIZE + 40;
        valid_child[cluster..cluster + 8].copy_from_slice(&i64::MAX.to_le_bytes());
        let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
        image.write_sectors(child, &valid_child).unwrap();
        let moved = image
            .add_file_in_with_parent(parent, b"new", b"payload")
            .unwrap();
        assert_ne!(moved, parent);
        assert_eq!(image.read_dir(child).unwrap()[0].clus, moved);
    }
}

#[test]
fn interrupted_cross_sector_append_keeps_stale_tail_hidden() {
    let mut original = vec![0; 64 * SECTOR_SIZE];
    let mut backing = Cursor::new(original.as_mut_slice());
    RedSeaFormatter::format(&mut backing, 64, 0, 0).unwrap();
    let mut image = RedSeaImage::mount(backing, 0).unwrap();
    let mut dir = image.mkdir(b"dst").unwrap();
    for name in [b"a", b"b", b"c", b"d", b"e", b"f"] {
        dir = image.add_file_in_with_parent(dir, name, name).unwrap();
    }
    // An unused tail of a preallocated directory contains an old record.
    image.delete_in(dir, b"f").unwrap();
    let last = SECTOR_SIZE - DIR_ENTRY_SIZE;
    let mut body = image.read_sectors(dir, 2).unwrap();
    body.copy_within(last..SECTOR_SIZE, SECTOR_SIZE);
    body[last..SECTOR_SIZE].fill(0);
    image.write_sectors(dir, &body).unwrap();

    let mut saw_prepared_marker = false;
    // Clear the successor, prepare the entry, publish its name, then tombstone the source.
    for writes_left in 0..=4 {
        let mut data = original.clone();
        let source = LimitedWrites {
            bytes: Cursor::new(data.as_mut_slice()),
            writes_left,
            final_bytes: 0,
        };
        let mut mounted = RedSeaImage::mount(source, 0).unwrap();
        let result = mounted.rename_in(dir, b"a", b"renamed");
        let mut image = RedSeaImage::mount(Cursor::new(data), 0).unwrap();
        let body = image.read_sectors(dir, 2).unwrap();
        let published = !DirEntry::is_terminator(&body[last..]);
        let terminated = DirEntry::is_terminator(&body[SECTOR_SIZE..]);
        assert!(!published || terminated);
        assert!(!image.read_dir(dir).unwrap().iter().any(|e| e.name == b"f"));
        saw_prepared_marker |= !published && terminated;
        if result.is_ok() {
            assert!(saw_prepared_marker);
            assert_eq!(image.open("/dst/renamed").unwrap(), b"a");
            return;
        }
    }
    panic!("rename never completed");
}

#[test]
fn interrupted_same_sector_append_only_exposes_complete_entries() {
    for stale_successor in [false, true] {
        check_append_prefixes(1, stale_successor);
    }
}

#[test]
fn interrupted_cross_sector_append_only_exposes_complete_entries() {
    for stale_successor in [false, true] {
        check_append_prefixes(2, stale_successor);
    }
}

fn check_append_prefixes(directory_sectors: usize, stale_successor: bool) {
    let mut original = vec![0; 32 * SECTOR_SIZE];
    let mut disk = Cursor::new(original.as_mut_slice());
    RedSeaFormatter::format(&mut disk, 32, 0, 0).unwrap();
    let mut image = RedSeaImage::mount(disk, 0).unwrap();
    image
        .add_file(b"previous-file", b"previous contents")
        .unwrap();
    let marker = if directory_sectors == 2 {
        // Grow the root before fault injection so the tested append writes
        // directly into its last slot in sector one, without staged growth.
        for name in [b"b", b"c", b"d", b"e", b"f"] {
            image.add_file(name, name).unwrap();
        }
        SECTOR_SIZE - DIR_ENTRY_SIZE
    } else {
        (image.root_dir().unwrap().len() + 1) * DIR_ENTRY_SIZE
    };
    let root = image.boot().root_clus;
    let root_size = usize::try_from(image.stat("/").unwrap().size).unwrap();
    assert_eq!(root_size, directory_sectors * SECTOR_SIZE);
    // Keep a real end marker with leftover name and metadata behind its zero
    // first name byte. Later slots contain old bytes from the same directory.
    let next = marker + DIR_ENTRY_SIZE;
    let canary = next + DIR_ENTRY_SIZE;
    let mut original_body = image.read_sectors(root, directory_sectors).unwrap();
    for offset in [marker, next, canary] {
        original_body.copy_within(marker - DIR_ENTRY_SIZE..marker, offset);
    }
    original_body[marker + 2] = 0;
    if !stale_successor {
        original_body[next..canary].fill(0);
    }
    image.write_sectors(root, &original_body).unwrap();
    let before = image.root_dir().unwrap();
    assert_eq!((before.len() + 1) * DIR_ENTRY_SIZE, marker);

    let mut complete = original.clone();
    let mut control = LimitedWrites {
        bytes: Cursor::new(complete.as_mut_slice()),
        writes_left: usize::MAX,
        final_bytes: 0,
    };
    let mut image = RedSeaImage::mount(&mut control, 0).unwrap();
    image.add_file(b"added", b"new data").unwrap();
    let after = image.root_dir().unwrap();
    let complete_body = image.read_sectors(root, directory_sectors).unwrap();
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(&complete_body[next..canary], &[0; DIR_ENTRY_SIZE]);
    let mut prepared = complete_body.clone();
    prepared[marker + 2] = 0;
    let writes = usize::MAX - control.writes_left;
    let mut saw_prepared_entry = false;

    for writes_left in 0..writes {
        for prefix in 0..SECTOR_SIZE {
            let mut bytes = original.clone();
            let source = LimitedWrites {
                bytes: Cursor::new(bytes.as_mut_slice()),
                writes_left,
                final_bytes: prefix,
            };
            let mut image = RedSeaImage::mount(source, 0).unwrap();
            assert!(image.add_file(b"added", b"new data").is_err());

            let mut recovered = RedSeaImage::mount(Cursor::new(bytes), 0).unwrap();
            let visible = recovered.root_dir().unwrap();
            assert!(
                visible == before || visible == after,
                "unexpected listing after {writes_left} writes and {prefix} bytes: {visible:?}"
            );
            let body = recovered.read_sectors(root, directory_sectors).unwrap();
            assert_eq!(&body[..marker], &original_body[..marker]);
            assert_eq!(&body[canary..], &original_body[canary..]);
            if visible == before {
                saw_prepared_entry |= body == prepared;
                recovered.add_file(b"added", b"new data").unwrap();
            } else {
                assert_eq!(&body[marker..canary], &complete_body[marker..canary]);
            }
            assert_eq!(recovered.open("/added").unwrap(), b"new data");
            assert_eq!(
                recovered.open("/previous-file").unwrap(),
                b"previous contents"
            );
        }
    }
    assert!(
        saw_prepared_entry,
        "no complete entry behind a closed marker"
    );
}

#[test]
fn failed_move_into_a_full_directory_preserves_cached_handles_for_the_next_edit() {
    for move_to_root in [false, true] {
        // Nonzero free space makes incomplete restoration of new extents visible.
        let mut before = vec![0xa5; 64 * SECTOR_SIZE];
        let mut backing = Cursor::new(before.as_mut_slice());
        RedSeaFormatter::format(&mut backing, 64, 88, 0).unwrap();
        let mut image = RedSeaImage::mount(backing, 0).unwrap();
        let root = image.boot().root_clus;
        let src = image.mkdir(b"src").unwrap();
        let (dst, path, fillers) = if move_to_root {
            (root, "/", 4) // src already occupies a root slot and blocks in-place growth.
        } else {
            (image.mkdir(b"dst").unwrap(), "/dst", 5)
        };
        for index in 0..fillers {
            image
                .add_file_in(dst, format!("f{index}").as_bytes(), b"existing")
                .unwrap();
        }
        let dest_prefix = path.trim_end_matches('/');
        let moved_path = format!("{dest_prefix}/moved");
        let payload_path = if move_to_root {
            let folder = image.mkdir_in(src, b"item").unwrap();
            image.add_file_in(folder, b"leaf", b"payload").unwrap();
            format!("{moved_path}/leaf")
        } else {
            image.add_file_in(src, b"item", b"payload").unwrap();
            moved_path.clone()
        };

        let mut storage = TornWrite::new(&before, usize::MAX);
        let mut healthy = RedSeaImage::mount(&mut storage, 0).unwrap();
        let new_dst = healthy
            .move_between_dirs(src, b"item", dst, b"moved")
            .unwrap();
        assert_ne!(new_dst, dst, "move must relocate the destination");
        assert_eq!(healthy.open(&payload_path).unwrap(), b"payload");

        let calls = storage.calls();
        assert!(calls > 0);
        for failure_at in 0..calls {
            let mut image = RedSeaImage::mount(TornWrite::new(&before, failure_at), 0).unwrap();
            let err = image
                .move_between_dirs(src, b"item", dst, b"moved")
                .unwrap_err();
            if failure_at == calls - 1 {
                // The source tombstone is already on disk when commit flushes.
                assert!(err.to_string().contains("injected flush failure"), "{err}");
            }
            assert_eq!(image.boot().root_clus, root);
            assert_eq!(image.stat(path).unwrap().clus, dst);
            assert!(
                image.read_sectors(88, 64).unwrap() == before,
                "move failed to restore disk bytes at I/O call {failure_at}, destination {path}"
            );

            // This is a caller's cached destination from before the error.
            // Continue on the same mount, then retry using the new handle.
            let current = image
                .add_file_in_with_parent(dst, b"after", b"next edit")
                .unwrap();
            assert_ne!(current, dst);
            image
                .move_between_dirs(src, b"item", current, b"moved")
                .unwrap();
            assert_eq!(
                image.open(&format!("{dest_prefix}/after")).unwrap(),
                b"next edit"
            );
            assert_eq!(image.open(&payload_path).unwrap(), b"payload");
            assert!(image.stat("/src/item").is_err());
            if move_to_root {
                let folder = image.stat(&moved_path).unwrap();
                let up = image
                    .read_dir(folder.clus)
                    .unwrap()
                    .into_iter()
                    .find(|entry| entry.name == b"..")
                    .unwrap();
                assert_eq!(up.clus, current);
            }
        }
    }
}

#[test]
fn same_parent_move_restores_a_short_backing_after_commit_failure() {
    let mut backing = Cursor::new(Vec::new());
    RedSeaFormatter::format(&mut backing, 32, 0, 0).unwrap();
    let mut image = RedSeaImage::mount(&mut backing, 0).unwrap();
    let root = image.boot().root_clus;
    for name in [b"a", b"b", b"c", b"d", b"e"] {
        image.add_file(name, name).unwrap();
    }
    let before = backing.into_inner();
    assert!(before.len() < 32 * SECTOR_SIZE);

    let mut storage = TornWrite::new(&before, usize::MAX);
    let mut healthy = RedSeaImage::mount(&mut storage, 0).unwrap();
    healthy.move_in(root, b"a", root, b"renamed").unwrap();
    assert_ne!(healthy.boot().root_clus, root);
    let mut image = RedSeaImage::mount(TornWrite::new(&before, storage.calls() - 1), 0).unwrap();
    let err = image.move_in(root, b"a", root, b"renamed").unwrap_err();
    assert!(err.to_string().contains("injected flush failure"), "{err}");
    assert_eq!(image.boot().root_clus, root);
    // The generic writer can leave newly extended, unreferenced tail bytes.
    assert!(image.read_sectors(0, before.len() / SECTOR_SIZE).unwrap() == before);
    image.move_in(root, b"a", root, b"renamed").unwrap();
    assert_eq!(image.open("/renamed").unwrap(), b"a");
    assert!(image.stat("/a").is_err());
}
