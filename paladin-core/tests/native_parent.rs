use std::io::Cursor;

use paladin_core::{DIR_ENTRY_SIZE, DirEntry, RedSeaFormatter, RedSeaImage, SECTOR_SIZE, attr};

const OFFSET: u64 = 512;
const CLUSTER_FIELD: std::ops::Range<usize> = 40..48;

struct NativeChild {
    disk: Cursor<Vec<u8>>,
    parent: i64,
    child: i64,
}

// Model a native parent relocation whose old sector has since been allocated
// to a file. Both copies still contain a plausible incoming link to the child.
fn native_child(block_extension: bool, fill_child: bool) -> NativeChild {
    let mut disk = Cursor::new(vec![0; 65 * SECTOR_SIZE]);
    RedSeaFormatter::format(&mut disk, 64, 88, OFFSET).unwrap();
    let mut image = RedSeaImage::mount(&mut disk, OFFSET).unwrap();
    let mut parent = image.mkdir(b"parent").unwrap();
    image.add_file(b"old-body", &[0; 2 * SECTOR_SIZE]).unwrap();
    let detached = image.stat("/old-body").unwrap().clus;
    image.add_file_in(parent, b"seed", b"existing").unwrap();
    let child = image.mkdir_in(parent, b"initial").unwrap();
    // Leave a deleted directory record pointing to the very same cluster.
    image.rename_in(parent, b"initial", b"child").unwrap();
    if block_extension {
        image.add_file_in(parent, b"blocker", b"occupied").unwrap();
        assert_eq!(image.stat("/parent/blocker").unwrap().clus, child + 1);
    }
    image.move_in(parent, b"seed", child, b"a").unwrap();
    if fill_child {
        // Fill the child's first sector without allocating any more file data.
        for pair in b"abcde".windows(2) {
            image.rename_in(child, &pair[..1], &pair[1..]).unwrap();
        }
    }

    if block_extension {
        // Put the live incoming record in the parent's second sector, past
        // several tombstones that refer to the same child.
        for (from, to) in [
            (b"child", b"first"),
            (b"first", b"later"),
            (b"later", b"child"),
        ] {
            image.rename_in(parent, from, to).unwrap();
            parent = image.stat("/parent").unwrap().clus;
        }
        let second = image.read_sectors(parent + 1, 1).unwrap();
        assert_eq!(DirEntry::parse(&second).unwrap().name, b"child");
    }
    let sectors = if block_extension { 2 } else { 1 };
    let mut former_parent = image.read_sectors(parent, sectors).unwrap();
    former_parent[CLUSTER_FIELD].copy_from_slice(&detached.to_le_bytes());
    image.write_sectors(detached, &former_parent).unwrap();
    let mut body = image.read_sectors(child, 1).unwrap();
    let up = &mut body[DIR_ENTRY_SIZE..2 * DIR_ENTRY_SIZE];
    assert_eq!(DirEntry::parse(up).unwrap().name, b"..");
    up[CLUSTER_FIELD].copy_from_slice(&detached.to_le_bytes());
    image.write_sectors(child, &body).unwrap();
    NativeChild {
        disk,
        parent,
        child,
    }
}

#[test]
fn growing_a_native_child_publishes_to_its_live_parent() {
    for block_extension in [false, true] {
        for unreadable_link in [false, true] {
            let NativeChild {
                mut disk,
                parent,
                child,
            } = native_child(block_extension, true);
            let mut image = RedSeaImage::mount(&mut disk, OFFSET).unwrap();
            if unreadable_link {
                let mut body = image.read_sectors(child, 1).unwrap();
                let up = &mut body[DIR_ENTRY_SIZE..2 * DIR_ENTRY_SIZE];
                up[CLUSTER_FIELD].copy_from_slice(&i64::MAX.to_le_bytes());
                image.write_sectors(child, &body).unwrap();
            }
            if block_extension {
                // Legacy Paladin roots keep the first ordinary child in slot 1.
                let root = image.boot().root_clus;
                let mut body = image.read_sectors(root, 1).unwrap();
                body.copy_within(2 * DIR_ENTRY_SIZE.., DIR_ENTRY_SIZE);
                image.write_sectors(root, &body).unwrap();
            }
            let original = image.open("/old-body").unwrap();
            let tombstone = image.stat_including_deleted("/parent/initial").unwrap();
            let grown = image
                .add_file_in_with_parent(child, b"new", b"added")
                .unwrap();

            let mut image = RedSeaImage::mount(disk, OFFSET).unwrap();
            let live = image.stat("/parent/child").unwrap();
            assert_eq!(live.size, 1024);
            assert_eq!(live.clus, grown);
            assert_eq!(live.clus != child, block_extension);
            assert_eq!(image.open("/parent/child/new").unwrap(), b"added");
            assert_eq!(image.open("/parent/child/e").unwrap(), b"existing");
            assert_eq!(image.read_dir(grown).unwrap()[0].clus, parent);
            assert_eq!(
                image.stat_including_deleted("/parent/initial").unwrap(),
                tombstone
            );
            assert_eq!(image.open("/old-body").unwrap(), original);
        }
    }
}

#[test]
fn moving_a_directory_into_a_full_native_child_checks_ancestry_before_growth() {
    let NativeChild {
        mut disk,
        parent,
        child,
    } = native_child(true, true);
    let mut image = RedSeaImage::mount(&mut disk, OFFSET).unwrap();
    let root = image.boot().root_clus;
    let source = image.mkdir(b"source").unwrap();
    image.add_file_in(source, b"payload", b"original").unwrap();
    let before = disk.get_ref().clone();

    for (owner, name) in [(parent, b"child".as_slice()), (root, b"parent".as_slice())] {
        let mut image = RedSeaImage::mount(&mut disk, OFFSET).unwrap();
        let err = image
            .move_between_dirs(owner, name, child, b"loop")
            .unwrap_err();
        assert!(err.to_string().contains("would create cycle"), "{err}");
        assert_eq!(disk.get_ref(), &before);
    }

    let mut image = RedSeaImage::mount(&mut disk, OFFSET).unwrap();
    let grown = image
        .move_between_dirs(root, b"source", child, b"moved")
        .unwrap();
    let mut image = RedSeaImage::mount(disk, OFFSET).unwrap();
    assert_ne!(grown, child);
    assert_eq!(image.read_dir(grown).unwrap()[0].clus, parent);
    assert_eq!(image.read_dir(source).unwrap()[0].clus, grown);
    assert_eq!(
        image.open("/parent/child/moved/payload").unwrap(),
        b"original"
    );
}

#[test]
fn moving_a_directory_follows_live_ancestry_through_a_stale_parent_link() {
    let NativeChild {
        mut disk, child, ..
    } = native_child(false, false);
    let mut image = RedSeaImage::mount(&mut disk, OFFSET).unwrap();
    let root = image.boot().root_clus;
    let leaf = image.mkdir_in(child, b"leaf").unwrap();
    let source = image.mkdir(b"source").unwrap();
    image.add_file_in(source, b"payload", b"original").unwrap();
    let former_parent = image.open("/old-body").unwrap();
    assert_eq!(
        image.read_dir(child).unwrap()[0].clus,
        image.stat("/old-body").unwrap().clus
    );
    // A move from outside that subtree must work without growing the destination.
    assert_eq!(
        image
            .move_between_dirs(root, b"source", leaf, b"moved")
            .unwrap(),
        leaf
    );
    let mut image = RedSeaImage::mount(disk, OFFSET).unwrap();
    assert!(image.stat("/source").is_err());
    assert_eq!(
        image.open("/parent/child/leaf/moved/payload").unwrap(),
        b"original"
    );
    assert_eq!(image.read_dir(source).unwrap()[0].clus, leaf);
    assert_eq!(image.open("/old-body").unwrap(), former_parent);
}

#[test]
fn moving_a_directory_into_its_descendant_with_a_stale_parent_link_is_rejected() {
    let NativeChild {
        mut disk, child, ..
    } = native_child(false, false);
    let mut image = RedSeaImage::mount(&mut disk, OFFSET).unwrap();
    let root = image.boot().root_clus;
    let leaf = image.mkdir_in(child, b"leaf").unwrap();
    let before = disk.get_ref().clone();

    // The stored chain from leaf goes through old-body and skips the live parent.
    let mut image = RedSeaImage::mount(&mut disk, OFFSET).unwrap();
    let err = image
        .move_between_dirs(root, b"parent", leaf, b"loop")
        .unwrap_err();
    assert!(err.to_string().contains("would create cycle"), "{err}");
    assert_eq!(disk.get_ref(), &before);
}

#[test]
fn a_live_alias_under_a_sibling_cannot_hide_a_move_into_a_descendant() {
    let mut disk = Cursor::new(vec![0; 32 * SECTOR_SIZE]);
    RedSeaFormatter::format(&mut disk, 32, 0, 0).unwrap();
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    let root = image.boot().root_clus;
    let parent = image.mkdir(b"parent").unwrap();
    let sibling = image.mkdir(b"sibling").unwrap();
    let leaf = image.mkdir_in(parent, b"leaf").unwrap();

    // Give the sibling a second live link to leaf, and have leaf's stored
    // parent link point back to the sibling. Both forward paths now exist.
    let parent_body = image.read_sectors(parent, 1).unwrap();
    let mut sibling_body = image.read_sectors(sibling, 1).unwrap();
    let first_child = 2 * DIR_ENTRY_SIZE..3 * DIR_ENTRY_SIZE;
    sibling_body[first_child.clone()].copy_from_slice(&parent_body[first_child]);
    image.write_sectors(sibling, &sibling_body).unwrap();
    let mut leaf_body = image.read_sectors(leaf, 1).unwrap();
    let up = &mut leaf_body[DIR_ENTRY_SIZE..2 * DIR_ENTRY_SIZE];
    up[CLUSTER_FIELD].copy_from_slice(&sibling.to_le_bytes());
    image.write_sectors(leaf, &leaf_body).unwrap();
    assert_eq!(image.stat("/parent/leaf").unwrap().clus, leaf);
    assert_eq!(image.stat("/sibling/leaf").unwrap().clus, leaf);
    let before = disk.get_ref().clone();

    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    let err = image
        .move_between_dirs(root, b"parent", leaf, b"loop")
        .unwrap_err();
    assert!(err.to_string().contains("no unique live path"), "{err}");
    assert_eq!(disk.into_inner(), before);
}

#[test]
fn growth_stops_when_a_partially_present_sibling_could_contain_another_parent_record() {
    let mut disk = Cursor::new(vec![0; 32 * SECTOR_SIZE]);
    RedSeaFormatter::format(&mut disk, 32, 0, 0).unwrap();
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    let child = image.mkdir(b"child").unwrap();
    image.add_file_in(child, b"a", b"data").unwrap();
    for names in b"abcde".windows(2) {
        image.rename_in(child, &names[..1], &names[1..]).unwrap();
    }
    let sibling = image.mkdir(b"sibling").unwrap();
    // The sibling's self record is present, but the rest of the sector
    // is missing. A scan cannot establish that the owner is unique.
    disk.get_mut()
        .truncate(usize::try_from(sibling).unwrap() * SECTOR_SIZE + DIR_ENTRY_SIZE);
    let before = disk.get_ref().clone();
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    let err = image.add_file_in(child, b"new", b"data").unwrap_err();
    assert!(
        matches!(err, paladin_core::RedSeaError::Io(e) if e.kind() == std::io::ErrorKind::UnexpectedEof)
    );
    assert_eq!(disk.into_inner(), before);
}

#[test]
fn growth_refuses_missing_or_duplicate_live_parent_records_before_writing() {
    for missing in [false, true] {
        let NativeChild {
            mut disk,
            parent,
            child,
        } = native_child(true, true);
        let mut image = RedSeaImage::mount(&mut disk, OFFSET).unwrap();
        let mut body = image.read_sectors(parent, 2).unwrap();
        let (records, _) = body.as_chunks_mut::<DIR_ENTRY_SIZE>();
        let index = records
            .iter()
            .position(|record| {
                let entry = DirEntry::parse(record).unwrap();
                entry.name == b"child" && !entry.attr.is_deleted()
            })
            .unwrap();
        if missing {
            let flags = u16::from_le_bytes(records[index][..2].try_into().unwrap());
            records[index][..2].copy_from_slice(&(flags | attr::raw::DELETED).to_le_bytes());
        } else {
            let end = records
                .iter()
                .position(|record| DirEntry::is_terminator(record))
                .unwrap();
            records[end] = records[index];
            records[end][2..7].copy_from_slice(b"alias");
        }
        image.write_sectors(parent, &body).unwrap();
        let before = disk.get_ref().clone();
        let mut image = RedSeaImage::mount(&mut disk, OFFSET).unwrap();
        assert!(image.add_file_in(child, b"new", b"added").is_err());
        assert_eq!(disk.into_inner(), before);
    }
}

fn disk_with_deleted_directory() -> (Cursor<Vec<u8>>, i64) {
    let mut disk = Cursor::new(vec![0; 32 * SECTOR_SIZE]);
    RedSeaFormatter::format(&mut disk, 32, 0, 0).unwrap();
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    image.add_file(b"Notes", b"original contents").unwrap();
    let folder = image.mkdir(b"Folder").unwrap();
    image
        .add_file_in(folder, b"Child", b"child contents")
        .unwrap();
    let gone = image.mkdir(b"Gone").unwrap();
    image.rmdir(b"Gone").unwrap();
    (disk, gone)
}

#[test]
fn moving_into_a_deleted_directory_preserves_the_source_and_every_image_byte() {
    let (original, gone) = disk_with_deleted_directory();
    for name in [b"Notes".as_slice(), b"Folder".as_slice()] {
        let mut disk = original.clone();
        let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
        let root = image.boot().root_clus;
        assert!(image.move_in(root, name, gone, name).is_err());
        assert_eq!(disk.get_ref(), original.get_ref());

        let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
        assert_eq!(image.open("/Notes").unwrap(), b"original contents");
        assert_eq!(image.open("/Folder/Child").unwrap(), b"child contents");
        assert!(image.stat("/Gone").is_err());
        assert!(
            image
                .stat_including_deleted("/Gone")
                .unwrap()
                .attr
                .is_deleted()
        );
    }
}

#[test]
fn inserting_into_a_deleted_directory_leaves_every_image_byte_unchanged() {
    let (mut disk, gone) = disk_with_deleted_directory();
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    let replacement = image.mkdir(b"Gone").unwrap();
    assert_ne!(replacement, gone);
    let root = image.boot().root_clus;
    let before = disk.get_ref().clone();

    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    assert!(image.add_file_in(gone, b"New", b"new contents").is_err());
    assert_eq!(*disk.get_ref(), before);

    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    assert!(image.mkdir_in(gone, b"NewDir").is_err());
    assert_eq!(*disk.get_ref(), before);

    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    assert!(image.copy_file_in(root, b"Notes", gone, b"Notes").is_err());
    assert_eq!(*disk.get_ref(), before);

    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    assert!(image.copy_dir_in(root, b"Folder", gone, b"Folder").is_err());
    assert_eq!(*disk.get_ref(), before);

    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    image
        .copy_dir_in(root, b"Folder", replacement, b"Folder")
        .unwrap();
    assert_eq!(image.open("/Gone/Folder/Child").unwrap(), b"child contents");
}

fn volume_with_relocated_source() -> (Cursor<Vec<u8>>, i64, i64) {
    let mut disk = Cursor::new(vec![0; 64 * SECTOR_SIZE]);
    RedSeaFormatter::format(&mut disk, 64, 0, 0).unwrap();
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    let stale = image.mkdir(b"src").unwrap();
    image.mkdir(b"dst").unwrap();
    image.add_file_in(stale, b"note", b"original").unwrap();
    image.mkdir_in(stale, b"child").unwrap();
    for name in [b"b", b"c", b"d"] {
        image.add_file_in(stale, name, name).unwrap();
    }
    let live = image.rename_in_with_parent(stale, b"d", b"e").unwrap();
    assert_ne!(stale, live);
    assert!(paladin_core::verify::verify_volume(&mut image).ok);
    (disk, stale, live)
}

#[test]
fn folder_export_and_comparison_require_the_current_directory_cluster() {
    use paladin_core::compare::compare_folder;
    use paladin_core::transfer::export_folder_at;

    let (mut disk, stale, live) = volume_with_relocated_source();
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let destination = temp.path().join("export");
    assert!(export_folder_at(&mut image, stale, &destination).is_err());
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    export_folder_at(&mut image, live, &destination).unwrap();
    assert_eq!(std::fs::read(destination.join("e")).unwrap(), b"d");
    assert!(!destination.join("d").exists());
    assert!(compare_folder(&mut image, stale, &destination, || true).is_err());
    assert!(
        compare_folder(&mut image, live, &destination, || true)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn moving_from_a_relocated_directory_preserves_the_image_until_retried_with_its_live_cluster() {
    let (mut disk, stale, live) = volume_with_relocated_source();
    let before = disk.get_ref().clone();
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    let dst = image.stat("/dst").unwrap().clus;
    let error = image.move_in(stale, b"note", dst, b"moved").unwrap_err();
    assert!(error.to_string().contains("reachable"), "{error}");
    assert_eq!(*disk.get_ref(), before);

    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    assert_eq!(image.open("/src/note").unwrap(), b"original");
    assert!(image.stat("/dst/moved").is_err());
    image.move_in(live, b"note", dst, b"moved").unwrap();
    assert!(image.stat("/src/note").is_err());
    assert_eq!(image.open("/dst/moved").unwrap(), b"original");
    assert!(paladin_core::verify::verify_volume(&mut image).ok);
}

#[test]
fn in_place_rename_rejects_a_relocated_parent_then_updates_the_live_records() {
    let (original, stale, live) = volume_with_relocated_source();
    for name in ["note", "child"] {
        let mut disk = original.clone();
        let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
        let old_path = format!("/src/{name}");
        let entry = image.stat(&old_path).unwrap();
        assert!(
            image
                .rename_in_place(stale, name.as_bytes(), name.as_bytes())
                .is_err()
        );
        assert_eq!(disk.get_ref(), original.get_ref());
        let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
        let revision = image.revision();
        image
            .rename_in_place(live, name.as_bytes(), name.as_bytes())
            .unwrap();
        assert_eq!(image.revision(), revision);
        assert_eq!(disk.get_ref(), original.get_ref());

        let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
        let error = image
            .rename_in_place(stale, name.as_bytes(), b"new")
            .unwrap_err();
        assert!(error.to_string().contains("reachable"), "{error}");
        assert_eq!(disk.get_ref(), original.get_ref());

        let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
        image
            .rename_in_place(live, name.as_bytes(), b"new")
            .unwrap();
        assert!(image.stat(&old_path).is_err());
        assert_eq!(image.stat("/src/new").unwrap().clus, entry.clus);
        if entry.attr.is_dir() {
            let first = image.read_sectors(entry.clus, 1).unwrap();
            assert_eq!(DirEntry::parse(&first).unwrap().name, b"new");
            assert_eq!(image.open("/src/note").unwrap(), b"original");
        } else {
            assert_eq!(image.open("/src/new").unwrap(), b"original");
        }
        assert!(paladin_core::verify::verify_volume(&mut image).ok);
    }
}

#[test]
fn delete_rejects_a_relocated_parent_then_tombstones_the_live_file() {
    let (mut disk, stale, live) = volume_with_relocated_source();
    let before = disk.get_ref().clone();
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    let error = image.delete_in(stale, b"note").unwrap_err();
    assert!(error.to_string().contains("reachable"), "{error}");
    assert_eq!(*disk.get_ref(), before);

    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    assert_eq!(image.open("/src/note").unwrap(), b"original");
    image.delete_in(live, b"note").unwrap();
    assert!(image.stat("/src/note").is_err());
    assert!(
        image
            .stat_including_deleted("/src/note")
            .unwrap()
            .attr
            .is_deleted()
    );
    assert!(paladin_core::verify::verify_volume(&mut image).ok);
}

#[test]
fn rmdir_rejects_a_relocated_parent_then_tombstones_the_live_folder() {
    let (mut disk, stale, live) = volume_with_relocated_source();
    let before = disk.get_ref().clone();
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    let error = image.rmdir_in(stale, b"child").unwrap_err();
    assert!(error.to_string().contains("reachable"), "{error}");
    assert_eq!(*disk.get_ref(), before);

    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    assert!(image.stat("/src/child").unwrap().attr.is_dir());
    image.rmdir_in(live, b"child").unwrap();
    assert!(image.stat("/src/child").is_err());
    let record = image.stat_including_deleted("/src/child").unwrap();
    assert!(record.attr.is_dir() && record.attr.is_deleted());
    assert_eq!(image.open("/src/note").unwrap(), b"original");
    assert!(paladin_core::verify::verify_volume(&mut image).ok);
}
