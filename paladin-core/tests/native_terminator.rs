use std::io::Cursor;

use paladin_core::{DIR_ENTRY_SIZE, DirEntry, RedSeaFormatter, RedSeaImage, SECTOR_SIZE};

type Image = RedSeaImage<Cursor<Vec<u8>>>;

fn five_children() -> (Image, i64) {
    let mut storage = Cursor::new(vec![0; 64 * SECTOR_SIZE]);
    RedSeaFormatter::format(&mut storage, 64, 0, 0).unwrap();
    let mut image = RedSeaImage::mount(storage, 0).unwrap();
    let dir = image.mkdir(b"dst").unwrap();
    for name in [b"a", b"b", b"c", b"d", b"e"] {
        image.add_file_in(dir, name, name).unwrap();
    }
    (image, dir)
}

// Inspect the bytes a native enumerator walks, including the end marker
// inside the size recorded in both the self-entry and the parent entry.
fn assert_last_entry(image: &mut Image, path: &str, slot: usize, name: &[u8]) {
    let dir = image.stat(path).unwrap();
    let size = usize::try_from(dir.size).unwrap();
    let body = image
        .read_sectors(dir.clus, size.div_ceil(SECTOR_SIZE))
        .unwrap();
    assert_eq!(DirEntry::parse(&body).unwrap().size, dir.size);
    let (records, _) = body[..size].as_chunks::<DIR_ENTRY_SIZE>();
    assert_eq!(DirEntry::parse(&records[slot]).unwrap().name, name);
    assert_eq!(records[slot + 1], [0; DIR_ENTRY_SIZE]);
}

#[test]
fn every_append_grows_before_consuming_the_final_marker() {
    for op in ["file", "folder", "rename", "move", "copy"] {
        let (mut image, original) = five_children();
        let root = image.boot().root_clus;
        let parent = match op {
            "file" => image
                .add_file_in_with_parent(original, b"new", b"data")
                .unwrap(),
            "folder" => image.mkdir_in_with_parent(original, b"new").unwrap().0,
            "rename" => {
                image.rename_in(original, b"a", b"new").unwrap();
                image.stat("/dst").unwrap().clus
            }
            "move" => {
                image.add_file(b"source", b"data").unwrap();
                image
                    .move_between_dirs(root, b"source", original, b"new")
                    .unwrap()
            }
            "copy" => {
                image.mkdir(b"source").unwrap();
                image
                    .copy_dir_in(root, b"source", original, b"new")
                    .unwrap()
            }
            _ => unreachable!(),
        };
        assert_ne!(parent, original, "{op}");
        assert_eq!(image.stat("/dst").unwrap().clus, parent, "{op}");
        assert_last_entry(&mut image, "/dst", 7, b"new");
    }
}

#[test]
fn copy_reserves_an_end_marker_in_each_directory_body() {
    let (mut image, original) = five_children();
    let (src, nested) = image.mkdir_in_with_parent(original, b"nested").unwrap();
    let mut sub = nested;
    for name in [b"a", b"b", b"c", b"d", b"e", b"f"] {
        sub = image.add_file_in_with_parent(sub, name, name).unwrap();
    }
    assert_eq!(image.stat("/dst").unwrap().clus, src);
    let root = image.boot().root_clus;
    image.copy_dir_in(root, b"dst", root, b"copy").unwrap();
    assert_last_entry(&mut image, "/copy", 7, b"nested");
    assert_last_entry(&mut image, "/copy/nested", 7, b"f");
    assert_eq!(image.open("/copy/nested/f").unwrap(), b"f");
}

#[test]
fn append_replaces_stale_successor_only_in_either_sector() {
    for slot in [6, 7] {
        let (mut image, dir) = five_children();
        let dir = image.add_file_in_with_parent(dir, b"f", b"f").unwrap();
        let mut body = image.read_sectors(dir, 2).unwrap();
        // A preallocated directory can contain arbitrary old bytes after its
        // current marker. Keep the following record as a byte-level canary.
        let marker = slot * DIR_ENTRY_SIZE;
        body[marker..marker + DIR_ENTRY_SIZE].fill(0);
        body[marker + DIR_ENTRY_SIZE..marker + 2 * DIR_ENTRY_SIZE].fill(0x55);
        body[marker + 2 * DIR_ENTRY_SIZE..marker + 3 * DIR_ENTRY_SIZE].fill(0x77);
        image.write_sectors(dir, &body).unwrap();
        image.add_file_in(dir, b"next", b"next").unwrap();
        assert_last_entry(&mut image, "/dst", slot, b"next");
        let after = image.read_sectors(dir, 2).unwrap();
        assert_eq!(
            &after[marker + 2 * DIR_ENTRY_SIZE..],
            &body[marker + 2 * DIR_ENTRY_SIZE..]
        );
        assert_eq!(image.read_dir(dir).unwrap().len(), slot);
    }
}

#[test]
fn append_preserves_the_last_record_of_a_legacy_full_directory() {
    let (mut image, dir) = five_children();
    let mut body = image.read_sectors(dir, 1).unwrap();
    image.delete_in(dir, b"e").unwrap();
    let deleted = image.read_sectors(dir, 1).unwrap();
    body[7 * DIR_ENTRY_SIZE..].copy_from_slice(&deleted[6 * DIR_ENTRY_SIZE..7 * DIR_ENTRY_SIZE]);
    image.write_sectors(dir, &body).unwrap();

    let parent = image.add_file_in_with_parent(dir, b"new", b"data").unwrap();
    let after = image.read_sectors(parent, 1).unwrap();
    assert_eq!(&after[DIR_ENTRY_SIZE..], &body[DIR_ENTRY_SIZE..]);
    assert_last_entry(&mut image, "/dst", 8, b"new");
    assert_eq!(image.open("/dst/e").unwrap(), b"e");
}
