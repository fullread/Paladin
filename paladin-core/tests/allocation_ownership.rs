use std::io::Cursor;
use std::ops::Range;

use paladin_core::{
    DIR_ENTRY_SIZE, DirEntry, RedSeaError, RedSeaFormatter, RedSeaImage, SECTOR_SIZE,
};

const OFFSET: u64 = 512;
type Image<'a> = RedSeaImage<Cursor<&'a mut [u8]>>;

fn mount(bytes: &mut [u8]) -> Image<'_> {
    RedSeaImage::mount(Cursor::new(bytes), OFFSET).unwrap()
}

// Put a three-sector live file immediately after a sibling directory. The caller
// can clear a single interior bit or make a complete relocation run look free.
fn fixture() -> (Vec<u8>, i64, i64) {
    let mut bytes = vec![0xa5; 34 * SECTOR_SIZE];
    RedSeaFormatter::format(&mut Cursor::new(bytes.as_mut_slice()), 32, 88, OFFSET).unwrap();
    let mut image = mount(&mut bytes);
    let owners = image.mkdir(b"owners").unwrap();
    let nested = image.mkdir_in(owners, b"nested").unwrap();
    let dst = image.mkdir(b"dst").unwrap();
    image
        .add_file_in(nested, b"live", &[0x37; 2 * SECTOR_SIZE + 1])
        .unwrap();
    let live = image.stat("/owners/nested/live").unwrap().clus;
    assert_eq!(live, dst + 1);
    (bytes, dst, live)
}

fn mark_free(bytes: &mut [u8], sectors: Range<i64>) {
    let mut image = mount(bytes);
    let boot = *image.boot();
    let mut bitmap = image.read_bitmap().unwrap();
    for sector in sectors {
        let bit = usize::try_from(sector - (boot.data_area() - 1)).unwrap();
        let mask = 1 << (bit % 8);
        assert_ne!(bitmap[bit / 8] & mask, 0);
        bitmap[bit / 8] &= !mask;
    }
    image.write_sectors(boot.drv_offset + 1, &bitmap).unwrap();
}

fn assert_refused(
    before: &[u8],
    operation: impl FnOnce(&mut Image<'_>) -> paladin_core::Result<()>,
) {
    let mut after = before.to_vec();
    let error = operation(&mut mount(&mut after)).unwrap_err();
    assert!(
        error.to_string().contains("live file"),
        "unexpected error: {error}"
    );
    assert_eq!(
        after, before,
        "the rejected write changed the backing image"
    );
}

#[test]
fn creating_or_copying_into_a_live_files_sector_preserves_the_image() {
    let (mut bytes, dst, live) = fixture();
    let mut image = mount(&mut bytes);
    let root = image.boot().root_clus;
    image.add_file(b"source", b"copy contents").unwrap();
    image.mkdir(b"folder").unwrap();
    // The source entries, owner directory, and destination all have healthy bits.
    // Only the final, partially occupied sector of the unrelated file looks free.
    mark_free(&mut bytes, live + 2..live + 3);
    assert_refused(&bytes, |img| img.add_file_in(dst, b"new", b"new data"));
    assert_refused(&bytes, |img| img.mkdir_in(dst, b"new").map(|_| ()));
    assert_refused(&bytes, |img| {
        img.copy_file_in(root, b"source", dst, b"new").map(|_| ())
    });
    assert_refused(&bytes, |img| {
        img.copy_dir_in(root, b"folder", dst, b"new").map(|_| ())
    });
}

#[test]
fn allocation_checks_past_the_first_sector_of_a_free_run() {
    let (mut bytes, dst, _) = fixture();
    let mut image = mount(&mut bytes);
    let nested = image.stat("/owners/nested").unwrap().clus;
    image.add_file_in(dst, b"gap", b"old").unwrap();
    let gap = image.stat("/dst/gap").unwrap().clus;
    image.add_file_in(nested, b"next", b"live data").unwrap();
    let live = image.stat("/owners/nested/next").unwrap().clus;
    assert_eq!(live, gap + 1);
    let root = image.boot().root_clus;
    let source = image.mkdir(b"source").unwrap();
    assert_eq!(source, live + 1);
    image
        .add_file_in(source, b"large", &[1; 2 * SECTOR_SIZE])
        .unwrap();
    image.add_file_in(source, b"small", b"x").unwrap();
    image.delete_in(dst, b"gap").unwrap();
    // The first sector is free. A live file still owns the second.
    mark_free(&mut bytes, gap..live + 1);
    assert_refused(&bytes, |img| {
        img.add_file_in(dst, b"new", &[0; SECTOR_SIZE + 1])
    });
    // The copied directory fits in the gap. Its large file must go beyond
    // the source, then its small file would take the earlier live sector.
    assert_refused(&bytes, |img| {
        img.copy_dir_in(root, b"source", dst, b"copy").map(|_| ())
    });
}

#[test]
fn growing_into_a_live_files_sectors_preserves_the_image() {
    let (mut bytes, dst, live) = fixture();
    let mut image = mount(&mut bytes);
    for name in [b"a", b"b", b"c", b"d", b"e"] {
        image.add_file_in(dst, name, name).unwrap();
    }
    // Clearing the adjacent bit invites in-place growth. Leaving it set
    // forces relocation, with the next two bits offered as the new extent.
    for sectors in [live..live + 1, live + 1..live + 3] {
        let mut damaged = bytes.clone();
        mark_free(&mut damaged, sectors);
        assert_refused(&damaged, |img| img.add_file_in(dst, b"sixth", b"data"));
    }
}

// Fill a two-sector directory up to its end marker. The file allocations
// block extension into the adjacent sector, so the next append must relocate.
fn full_directory(path: &str) -> (Vec<u8>, i64) {
    let (mut bytes, _, _) = fixture();
    let mut img = mount(&mut bytes);
    let mut dir = img.stat(path).unwrap().clus;
    let entries = img.read_dir(dir).unwrap().len(); // excludes the self record
    for index in entries..2 * SECTOR_SIZE / DIR_ENTRY_SIZE - 2 {
        let name = format!("file{index}");
        dir = img
            .add_file_in_with_parent(dir, name.as_bytes(), b"x")
            .unwrap();
    }
    assert_eq!(img.stat(path).unwrap().size, 1024);
    (bytes, dir)
}

// Change the extent claimed by one live record without touching its data.
fn set_extent(img: &mut Image<'_>, parent: i64, name: &[u8], cluster: i64, size: i64) {
    let mut sector = img.read_sectors(parent, 1).unwrap();
    let (slots, _) = sector.as_chunks_mut::<DIR_ENTRY_SIZE>();
    let record = slots
        .iter_mut()
        .find(|slot| DirEntry::parse(slot.as_slice()).unwrap().name == name)
        .unwrap();
    record[40..48].copy_from_slice(&cluster.to_le_bytes());
    record[48..56].copy_from_slice(&size.to_le_bytes());
    img.write_sectors(parent, &sector).unwrap();
}

fn check_relocation_with_shared_tail(path: &str) {
    let (mut bytes, dir) = full_directory(path);
    let mut healthy = bytes.clone();
    let mut img = mount(&mut healthy);
    let moved = img
        .rename_in_with_parent(dir, b"file10", b"renamed")
        .unwrap();
    assert_ne!(moved, dir, "expected relocation of {path}");
    assert_eq!(img.stat(path).unwrap().clus, moved);
    assert_eq!(
        img.open("/owners/nested/live").unwrap(),
        vec![0x37; 2 * SECTOR_SIZE + 1]
    );

    let mut img = mount(&mut bytes);
    let nested = img.stat("/owners/nested").unwrap().clus;
    let original = img.stat("/owners/nested/live").unwrap().clus;
    let payload = img.read_sectors(dir + 1, 1).unwrap();
    set_extent(&mut img, nested, b"live", dir + 1, 512);
    mark_free(&mut bytes, original..original + 3);

    let before = bytes.clone();
    let error = mount(&mut bytes)
        .rename_in(dir, b"file10", b"renamed")
        .unwrap_err();
    assert!(error.to_string().contains("live file"), "{path}: {error}");
    assert_eq!(
        bytes, before,
        "rejected relocation of {path} changed the image"
    );
    let mut img = mount(&mut bytes);
    assert_eq!(img.open("/owners/nested/live").unwrap(), payload);

    // A tombstone with the same extent has no live claim on the old run.
    img.delete_in(nested, b"live").unwrap();
    let moved = img
        .rename_in_with_parent(dir, b"file10", b"renamed")
        .unwrap();
    assert_ne!(moved, dir);
    assert_eq!(img.stat(path).unwrap().clus, moved);
}

#[test]
fn root_relocation_rejects_a_live_file_overlapping_the_old_directory_tail() {
    check_relocation_with_shared_tail("/");
}

#[test]
fn subdirectory_relocation_rejects_a_live_file_overlapping_the_old_directory_tail() {
    check_relocation_with_shared_tail("/dst");
}

#[test]
fn root_relocation_rejects_an_ordinary_directory_link_back_to_the_root() {
    let (mut bytes, root) = full_directory("/");
    let mut img = mount(&mut bytes);
    let nested = img.stat("/owners/nested").unwrap().clus;
    let former = img.mkdir_in(nested, b"alias").unwrap();
    set_extent(&mut img, nested, b"alias", root, 1024);
    mark_free(&mut bytes, former..former + 1);

    let before = bytes.clone();
    let error = mount(&mut bytes)
        .rename_in(root, b"file10", b"renamed")
        .unwrap_err();
    assert!(
        matches!(&error, RedSeaError::InvariantViolation { message } if message.contains("live directory link")),
        "{error}"
    );
    assert_eq!(bytes, before);
    assert_eq!(
        mount(&mut bytes).stat("/owners/nested/alias").unwrap().clus,
        root
    );
}

#[test]
fn reclaimed_tombstone_sectors_remain_available_for_creation() {
    let (mut bytes, dst, original) = fixture();
    let mut image = mount(&mut bytes);
    let nested = image.stat("/owners/nested").unwrap().clus;
    image.add_file_in(nested, b"keep", b"still live").unwrap();
    // Model native deletion: the directory record survives after its extent
    // has been released. It must not claim the extent during a later write.
    image.delete_in(nested, b"live").unwrap();
    mark_free(&mut bytes, original..original + 3);

    let mut image = mount(&mut bytes);
    image.add_file_in(dst, b"new", b"reused").unwrap();
    assert_eq!(image.stat("/dst/new").unwrap().clus, original);
    assert_eq!(image.open("/dst/new").unwrap(), b"reused");
    assert_eq!(image.open("/owners/nested/keep").unwrap(), b"still live");
    let old = image.stat_including_deleted("/owners/nested/live").unwrap();
    assert!(old.attr.is_deleted());
    assert_eq!(old.clus, original);
}

#[test]
fn append_checks_the_entry_and_successor_sectors_before_writing() {
    let (bytes, dst) = full_directory("/dst");
    // Slot six has a same-sector successor. Slot seven's successor is the
    // first record of the next sector. Both contain old names past the marker.
    for (slot, shared_sector) in [(6, dst), (7, dst + 1)] {
        let mut before = bytes.clone();
        let mut img = mount(&mut before);
        let mut body = img.read_sectors(dst, 2).unwrap();
        body[slot * DIR_ENTRY_SIZE..(slot + 1) * DIR_ENTRY_SIZE].fill(0);
        let next = DirEntry::parse(&body[(slot + 1) * DIR_ENTRY_SIZE..]).unwrap();
        assert!(!next.name.is_empty());
        img.write_sectors(dst, &body).unwrap();
        let nested = img.stat("/owners/nested").unwrap().clus;
        let owners = img.stat("/owners").unwrap().clus;
        set_extent(&mut img, nested, b"live", shared_sector, SECTOR_SIZE as i64);

        assert_refused(&before, |img| img.add_file_in(dst, b"new", b"new data"));
        assert_refused(&before, |img| img.mkdir_in(dst, b"new").map(|_| ()));
        assert_refused(&before, |img| {
            img.copy_file_in(nested, b"live", dst, b"new").map(|_| ())
        });
        assert_refused(&before, |img| {
            img.copy_dir_in(owners, b"nested", dst, b"new").map(|_| ())
        });
        assert_refused(&before, |img| img.rename_in(dst, b"file1", b"new"));
        assert_refused(&before, |img| img.move_in(nested, b"live", dst, b"new"));
    }
}

#[test]
fn append_checks_only_the_directory_sectors_it_uses() {
    let (mut bytes, dst) = full_directory("/dst");
    let mut img = mount(&mut bytes);
    let mut sector = img.read_sectors(dst, 1).unwrap();
    sector[6 * DIR_ENTRY_SIZE..7 * DIR_ENTRY_SIZE].fill(0);
    img.write_sectors(dst, &sector).unwrap();
    let nested = img.stat("/owners/nested").unwrap().clus;
    set_extent(&mut img, nested, b"live", dst + 1, SECTOR_SIZE as i64);
    let original = img.open("/owners/nested/live").unwrap();

    img.add_file_in(dst, b"new", b"new data").unwrap();
    assert_eq!(img.open("/dst/new").unwrap(), b"new data");
    assert_eq!(img.open("/owners/nested/live").unwrap(), original);
}

#[test]
fn move_checks_the_source_record_sector_before_writing() {
    let (mut bytes, src, _) = fixture();
    let mut img = mount(&mut bytes);
    let dst = img.stat("/owners").unwrap().clus;
    let nested = img.stat("/owners/nested").unwrap().clus;
    img.add_file_in(src, b"note", b"data").unwrap();
    set_extent(&mut img, nested, b"live", src, 512);
    assert_refused(&bytes, |img| img.move_in(src, b"note", dst, b"moved"));
}

#[test]
fn recursive_delete_checks_each_touched_directory_sector_before_tombstoning() {
    let (mut bytes, dst) = full_directory("/dst");
    let mut img = mount(&mut bytes);
    let (dst, child) = img.mkdir_in_with_parent(dst, b"child").unwrap();
    img.add_file_in(child, b"leaf", b"keep").unwrap();
    let root = img.boot().root_clus;
    let owner = img.stat("/owners/nested").unwrap().clus;

    // Check the enclosing record, the start and tail of the selected folder,
    // and the descendant's file-record sector.
    for shared in [root, dst, dst + 1, child] {
        let mut before = bytes.clone();
        let mut img = mount(&mut before);
        set_extent(&mut img, owner, b"live", shared, SECTOR_SIZE as i64);
        assert_refused(&before, |img| img.rmdir_recursive(b"dst"));
    }

    let mut img = mount(&mut bytes);
    img.rmdir_recursive(b"dst").unwrap();
    assert!(img.stat("/dst").is_err());
    assert_eq!(
        img.open("/owners/nested/live").unwrap(),
        vec![0x37; 2 * SECTOR_SIZE + 1]
    );
}

#[test]
fn same_parent_move_checks_a_source_sector_outside_the_append() {
    let (mut bytes, src) = full_directory("/dst");
    let mut img = mount(&mut bytes);
    let mut tail = img.read_sectors(src + 1, 1).unwrap();
    tail[DIR_ENTRY_SIZE..2 * DIR_ENTRY_SIZE].fill(0);
    img.write_sectors(src + 1, &tail).unwrap();
    let nested = img.stat("/owners/nested").unwrap().clus;
    set_extent(&mut img, nested, b"live", src, 512);
    assert_refused(&bytes, |img| img.move_in(src, b"file1", src, b"moved"));
}

#[test]
fn relocation_checks_ownership_of_child_links_and_the_enclosing_record() {
    for path in ["/", "/dst"] {
        let (mut bytes, _, _) = fixture();
        let mut img = mount(&mut bytes);
        let root = img.boot().root_clus;
        let dir = img.stat(path).unwrap().clus;
        let nested = img.stat("/owners/nested").unwrap().clus;
        let child = img.mkdir_in(dir, b"child").unwrap();
        let entries = img.read_dir(dir).unwrap().len();
        for n in entries..6 {
            img.add_file_in(dir, format!("f{n}").as_bytes(), b"data")
                .unwrap();
        }
        // A sixth ordinary record forces relocation. For a subdirectory the
        // enclosing record in the root and the child's parent link both change.
        let mut control = bytes.clone();
        let mut healthy = mount(&mut control);
        let moved = healthy.rename_in_with_parent(dir, b"f5", b"new").unwrap();
        assert_ne!(moved, dir);
        assert_eq!(healthy.stat(path).unwrap().clus, moved);
        assert!(paladin_core::verify::verify_volume(&mut healthy).ok);

        let mut shared = vec![child];
        if dir != root {
            shared.push(root);
        }
        for sector in shared {
            let mut damaged = bytes.clone();
            set_extent(&mut mount(&mut damaged), nested, b"live", sector, 512);
            assert_refused(&damaged, |img| img.rename_in(dir, b"f5", b"new"));
        }
    }
}

#[test]
fn in_place_growth_checks_the_self_record_and_enclosing_record_sectors() {
    let (mut bytes, src, _) = fixture();
    let mut img = mount(&mut bytes);
    let root = img.boot().root_clus;
    let nested = img.stat("/owners/nested").unwrap().clus;
    img.add_file_in(src, b"a", b"data").unwrap();
    let dir = img.mkdir(b"growing").unwrap();
    // Renames fill the directory while leaving the adjacent sectors free.
    img.move_in(src, b"a", dir, b"a").unwrap();
    for names in b"abcdefghijklm".windows(2) {
        img.rename_in(dir, &names[..1], &names[1..]).unwrap();
    }
    assert_eq!(img.stat("/growing").unwrap().size, 1024);

    let mut control = bytes.clone();
    let mut healthy = mount(&mut control);
    assert_eq!(
        healthy.rename_in_with_parent(dir, b"m", b"new").unwrap(),
        dir
    );
    assert_eq!(healthy.stat("/growing").unwrap().size, 1536);
    assert!(paladin_core::verify::verify_volume(&mut healthy).ok);

    // The append itself lands in the second and third sectors. Only growth
    // needs to change the first sector and the enclosing record in the root.
    for sector in [dir, root] {
        let mut damaged = bytes.clone();
        set_extent(&mut mount(&mut damaged), nested, b"live", sector, 512);
        assert_refused(&damaged, |img| img.rename_in(dir, b"m", b"new"));
    }
}
