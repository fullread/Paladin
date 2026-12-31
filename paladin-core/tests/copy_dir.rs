//! Verify recursive directory copies against the on-disk records and allocation bitmap.

use std::io::{Cursor, Read, Seek};

use paladin_core::attr::raw;
use paladin_core::{DIR_ENTRY_SIZE, DirEntry, RedSeaFormatter, RedSeaImage, SECTOR_SIZE};

mod support;
use support::TornWrite;

type Image = RedSeaImage<Cursor<Vec<u8>>>;

fn fresh(sectors: usize) -> Image {
    let mut storage = Cursor::new(vec![0; sectors * SECTOR_SIZE]);
    RedSeaFormatter::format(&mut storage, sectors.try_into().unwrap(), 0, 0).unwrap();
    RedSeaImage::mount(storage, 0).unwrap()
}

fn snapshot<R: Read + Seek>(img: &mut RedSeaImage<R>) -> Vec<u8> {
    let sectors = img.boot().sects.try_into().unwrap();
    img.read_sectors(0, sectors).unwrap()
}

fn child(img: &mut Image, parent: i64, name: &[u8]) -> DirEntry {
    img.read_dir(parent)
        .unwrap()
        .into_iter()
        .find(|e| !e.attr.is_deleted() && e.name == name)
        .expect("expected a live child with the exact on-disk name")
}

fn check_dir_links(img: &mut Image, parent: i64, dir: &DirEntry) {
    let sector = img.read_sectors(dir.clus, 1).unwrap();
    let own = DirEntry::parse(&sector).unwrap();
    assert_eq!(
        (own.name, own.clus, own.size),
        (dir.name.clone(), dir.clus, dir.size)
    );
    let up = DirEntry::parse(&sector[DIR_ENTRY_SIZE..]).unwrap();
    assert!(up.attr.is_dir());
    assert_eq!((up.name.as_slice(), up.clus), (b"..".as_slice(), parent));
}

// The fixture's entries fit in a single sector; set flags and a date that
// cannot come from the writer's defaults to distinguish a copy from a reimport.
fn set_metadata(img: &mut Image, directory: i64, name: &[u8], attrs: u16, date: [u8; 8]) {
    let mut sector = img.read_sectors(directory, 1).unwrap();
    let (slots, _) = sector.as_chunks_mut::<DIR_ENTRY_SIZE>();
    let slot = slots
        .iter_mut()
        .find(|slot| DirEntry::parse(slot.as_slice()).unwrap().name == name)
        .unwrap();
    slot[..2].copy_from_slice(&attrs.to_le_bytes());
    slot[56..64].copy_from_slice(&date);
    img.write_sectors(directory, &sector).unwrap();
}

#[test]
fn nested_copy_has_independent_storage_raw_names_metadata_and_parent_links() {
    let mut img = fresh(128);
    let root = img.boot().root_clus;
    let src = img.mkdir(b"src").unwrap();
    let dst = img.mkdir(b"dst").unwrap();
    let sub = img.mkdir_in(src, b"sub").unwrap();
    img.mkdir_in(sub, b"emptydir").unwrap();
    img.add_file_in(src, b"emptyfile", &[]).unwrap();
    let encoded_name = b"\xfe.Z";
    let data = vec![0x5a; SECTOR_SIZE * 2 + 1];
    img.add_file_in(sub, encoded_name, &data).unwrap();
    img.add_file_in(sub, b"gone", b"never copied").unwrap();
    img.delete_in(sub, b"gone").unwrap();
    img.mkdir_in(dst, b"backup").unwrap();
    img.rmdir_in(dst, b"backup").unwrap(); // A tombstone is not a name collision.

    let dir_flags = raw::DIR | raw::CONTIGUOUS | raw::HIDDEN;
    let file_flags = raw::ARCHIVE | raw::CONTIGUOUS | raw::COMPRESSED | raw::READ_ONLY;
    let date = [0xd1, 2, 3, 4, 5, 6, 7, 0xde];
    set_metadata(&mut img, root, b"src", dir_flags, date);
    set_metadata(&mut img, src, b"src", dir_flags, date);
    set_metadata(&mut img, sub, encoded_name, file_flags, date);
    let source_listing = img.read_dir(sub).unwrap();
    let orig_file = child(&mut img, sub, encoded_name);
    assert_eq!(img.copy_dir_in(root, b"src", dst, b"backup").unwrap(), dst);

    let copy = child(&mut img, dst, b"backup");
    assert_eq!((copy.attr.raw(), copy.datetime), (dir_flags, date));
    assert_ne!(copy.clus, src);
    check_dir_links(&mut img, dst, &copy);
    let copy_sub = child(&mut img, copy.clus, b"sub");
    assert_ne!(copy_sub.clus, sub);
    check_dir_links(&mut img, copy.clus, &copy_sub);
    let emptydir = child(&mut img, copy_sub.clus, b"emptydir");
    check_dir_links(&mut img, copy_sub.clus, &emptydir);
    assert_eq!(img.count_live_children(emptydir.clus).unwrap(), 0);
    let emptyfile = child(&mut img, copy.clus, b"emptyfile");
    assert_eq!(emptyfile.size, 0);
    assert!(img.read_file(&emptyfile).unwrap().is_empty());

    let copied_file = child(&mut img, copy_sub.clus, encoded_name);
    assert_eq!(
        (copied_file.attr.raw(), copied_file.datetime),
        (file_flags, date)
    );
    assert_eq!(img.read_file(&copied_file).unwrap(), data);
    assert!(copied_file.clus + 3 <= orig_file.clus || orig_file.clus + 3 <= copied_file.clus);
    assert!(
        img.read_dir(copy_sub.clus)
            .unwrap()
            .iter()
            .all(|e| e.name != b"gone")
    );
    assert_eq!(img.read_dir(sub).unwrap(), source_listing);
    img.write_sectors(copied_file.clus, &[0x35; SECTOR_SIZE])
        .unwrap();
    assert_eq!(img.read_file(&orig_file).unwrap(), data);
    img.rmdir_recursive_in(dst, b"backup").unwrap();
    assert!(img.stat("/src/sub/emptydir").is_ok());
}

#[test]
fn same_parent_renamed_copy_handles_root_relocation() {
    let mut img = fresh(64);
    let old_root = img.boot().root_clus;
    assert_eq!(child(&mut img, old_root, b"..").clus, old_root);
    let src = img.mkdir(b"src").unwrap();
    for n in 0..4 {
        img.add_file(format!("sibling{n}").as_bytes(), b"sibling")
            .unwrap();
    }
    img.add_file_in(src, b"leaf", b"retained").unwrap();

    let new_root = img
        .copy_dir_in(old_root, b"src", old_root, b"backup")
        .unwrap();
    assert_ne!(
        new_root, old_root,
        "the source blocked in-place root growth"
    );
    assert_eq!(img.boot().root_clus, new_root);
    assert_eq!(child(&mut img, new_root, b"..").clus, new_root);
    for name in [b"src".as_slice(), b"backup".as_slice()] {
        let entry = child(&mut img, new_root, name);
        check_dir_links(&mut img, new_root, &entry);
        let leaf = child(&mut img, entry.clus, b"leaf");
        assert_eq!(img.read_file(&leaf).unwrap(), b"retained");
    }
    // Reopen the disk bytes to verify the boot sector matches the live cache.
    let mut remount = RedSeaImage::mount(Cursor::new(snapshot(&mut img)), 0).unwrap();
    assert_eq!(remount.boot().root_clus, new_root);
    assert_eq!(remount.open("/backup/leaf").unwrap(), b"retained");
}

#[test]
fn native_empty_files_copy_individually_and_inside_a_folder() {
    let mut img = fresh(64);
    let root = img.boot().root_clus;
    let source = img.mkdir(b"source").unwrap();
    img.add_file_in(source, b"empty", &[]).unwrap();
    let mut body = img.read_sectors(source, 1).unwrap();
    let record = &mut body[2 * DIR_ENTRY_SIZE..3 * DIR_ENTRY_SIZE];
    assert_eq!(DirEntry::parse(record).unwrap().name, b"empty");
    record[40..48].copy_from_slice(&(-1_i64).to_le_bytes());
    record[56..64].copy_from_slice(&[0x59; 8]);
    img.write_sectors(source, &body).unwrap();
    let original = img.stat("/source/empty").unwrap();

    img.copy_file_in(source, b"empty", root, b"file-copy")
        .unwrap();
    img.copy_dir_in(root, b"source", root, b"directory-copy")
        .unwrap();
    let file = img.stat("/file-copy").unwrap();
    let nested = img.stat("/directory-copy/empty").unwrap();
    for copied in [&file, &nested] {
        assert_eq!(
            (copied.size, copied.attr, copied.datetime),
            (0, original.attr, original.datetime)
        );
        assert!(img.read_file(copied).unwrap().is_empty());
        assert_eq!(img.read_sectors(copied.clus, 1).unwrap(), [0; SECTOR_SIZE]);
    }
    assert_ne!(file.clus, nested.clus);
    assert_eq!(img.stat("/source/empty").unwrap(), original);

    // The same sentinel is invalid for a file that actually needs data sectors.
    body[2 * DIR_ENTRY_SIZE + 48..2 * DIR_ENTRY_SIZE + 56].copy_from_slice(&1_i64.to_le_bytes());
    img.write_sectors(source, &body).unwrap();
    let before = snapshot(&mut img);
    assert!(img.copy_file_in(source, b"empty", root, b"bad").is_err());
    assert_eq!(snapshot(&mut img), before);
}

#[test]
fn copying_to_full_subdirectory_returns_relocated_destination_cluster() {
    let mut img = fresh(64);
    let root = img.boot().root_clus;
    img.add_file(b"unrelated", b"must survive a sibling's relocation")
        .unwrap();
    let dst = img.mkdir(b"dst").unwrap();
    let src = img.mkdir(b"src").unwrap(); // occupies the sector immediately after dst
    for n in 0..5 {
        img.mkdir_in(dst, format!("dir{n}").as_bytes()).unwrap();
    }
    img.add_file_in(src, b"x", b"x").unwrap();
    let new_dst = img.copy_dir_in(root, b"src", dst, b"copied").unwrap();
    assert_ne!(new_dst, dst);
    assert_eq!(img.stat("/dst").unwrap().clus, new_dst);
    let copy = child(&mut img, new_dst, b"copied");
    check_dir_links(&mut img, new_dst, &copy);
    let sibling = child(&mut img, new_dst, b"dir0");
    check_dir_links(&mut img, new_dst, &sibling);
    assert_eq!(img.open("/dst/copied/x").unwrap(), b"x");
    assert_eq!(img.open("/src/x").unwrap(), b"x");
    assert_eq!(
        img.open("/unrelated").unwrap(),
        b"must survive a sibling's relocation"
    );
}

#[test]
fn rejects_invalid_names_missing_and_wrong_types_duplicates_and_cycles_before_writing() {
    let mut img = fresh(64);
    let root = img.boot().root_clus;
    let src = img.mkdir(b"src").unwrap();
    let child = img.mkdir_in(src, b"child").unwrap();
    let dst = img.mkdir(b"dst").unwrap();
    img.add_file_in(dst, b"already", b"occupied").unwrap();
    let file_clus = img.stat("/dst/already").unwrap().clus;
    let before = snapshot(&mut img);

    let cases: &[(i64, &[u8], i64, &[u8])] = &[
        (root, b"src", dst, b"already"),
        (root, b"src", root, b"src"),
        (root, b"missing", dst, b"new"),
        (dst, b"already", root, b"new"),
        (file_clus, b"src", dst, b"new"),
        (root, b"src", file_clus, b"new"),
        (root, b"src", src, b"self"),
        (root, b"src", child, b"inside"),
        (src, b"..", dst, b"parent"),
        (root, b".", dst, b"root"),
        (root, b"src", root, b"."),
        (root, b"src", root, b".."),
        (root, b"src", dst, b""),
        (root, b"src", dst, b"bad/name"),
        (root, b"src", dst, b"bad\0name"),
        (root, b"src", dst, &[b'n'; 38]),
    ];
    for &(parent, old, dest, new) in cases {
        assert!(
            img.copy_dir_in(parent, old, dest, new).is_err(),
            "{old:?} -> {new:?}"
        );
        assert_eq!(
            snapshot(&mut img),
            before,
            "image changed for {old:?} -> {new:?}"
        );
    }
}

#[test]
fn insufficient_space_for_tree_and_destination_growth_leaves_every_sector_unchanged() {
    let mut img = fresh(19);
    let root = img.boot().root_clus;
    let dst = img.mkdir(b"dst").unwrap();
    for n in 0..5 {
        img.add_file_in(dst, format!("f{n}").as_bytes(), b"data")
            .unwrap();
    }
    let src = img.mkdir(b"src").unwrap();
    img.add_file_in(src, b"leaf", &[0x43; 4 * SECTOR_SIZE])
        .unwrap();
    // Only five sectors remain: enough for the subtree alone but not for
    // the full destination's extra sector. Failed growth must not repoint dst.
    let before = snapshot(&mut img);
    assert!(img.copy_dir_in(root, b"src", dst, b"copy").is_err());
    assert_eq!(snapshot(&mut img), before);
    assert_eq!(img.stat("/dst").unwrap().clus, dst);
}

#[test]
fn fragmented_free_space_cannot_split_one_files_contiguous_run() {
    let mut img = fresh(32);
    let root = img.boot().root_clus;
    let src = img.mkdir(b"src").unwrap();
    img.add_file_in(src, b"leaf", &[0x72; 3 * SECTOR_SIZE])
        .unwrap();
    let mut bits = img.read_bitmap().unwrap();
    // Model allocated sectors past the source (e.g. retained deleted files).
    // The remaining free sectors are numerous, but none are adjacent.
    for sector in (8_usize..32).step_by(2) {
        let bit = sector - 1; // drv_offset + bitmap_sects = 1
        bits[bit / 8] |= 1 << (bit % 8);
    }
    img.write_sectors(1, &bits).unwrap();
    let before = snapshot(&mut img);
    assert!(img.copy_dir_in(root, b"src", root, b"copy").is_err());
    assert_eq!(snapshot(&mut img), before);
}

#[test]
fn large_source_directory_on_embedded_volume_copies_all_slots_and_empty_files() {
    const PREFIX: usize = 0xb000;
    const SECTORS: usize = 128;
    let end = PREFIX + SECTORS * SECTOR_SIZE;
    let mut storage = vec![0xa5; end + SECTOR_SIZE];
    {
        let mut backing = Cursor::new(&mut storage);
        RedSeaFormatter::format(&mut backing, 128, 88, 0xb000).unwrap();
        let mut img = RedSeaImage::mount(backing, 0xb000).unwrap();
        let root = img.boot().root_clus;
        let src = img.mkdir(b"src").unwrap();
        img.add_file_in(src, b"empty", &[]).unwrap();
        // Some external writers use clus=0 for an empty file. The reader
        // accepts that representation and no source sectors should be read.
        let mut first = img.read_sectors(src, 1).unwrap();
        let slot = &mut first[2 * DIR_ENTRY_SIZE..3 * DIR_ENTRY_SIZE];
        assert_eq!(DirEntry::parse(slot).unwrap().name, b"empty");
        slot[40..48].fill(0);
        img.write_sectors(src, &first).unwrap();

        for n in 0_u8..18 {
            let src = img.stat("/src").unwrap().clus;
            img.add_file_in(src, format!("item{n}").as_bytes(), &[n])
                .unwrap();
        }
        img.copy_dir_in(root, b"src", root, b"all").unwrap();
        assert!(img.open("/all/empty").unwrap().is_empty());
        for n in 0_u8..18 {
            assert_eq!(img.open(&format!("/all/item{n}")).unwrap(), [n]);
        }
        assert!(img.stat("/all").unwrap().size >= 3 * 512);
    }
    assert!(storage[..PREFIX].iter().all(|byte| *byte == 0xa5));
    assert!(storage[end..].iter().all(|byte| *byte == 0xa5));
}

#[test]
fn rejects_damaged_source_directory_links_before_copying() {
    let mut img = fresh(32);
    let root = img.boot().root_clus;
    let src = img.mkdir(b"src").unwrap();
    let sub = img.mkdir_in(src, b"child").unwrap();
    img.mkdir_in(sub, b"grandchild").unwrap();
    let mut sector = img.read_sectors(sub, 1).unwrap();
    let entry = &mut sector[2 * DIR_ENTRY_SIZE..3 * DIR_ENTRY_SIZE];
    entry[40..48].copy_from_slice(&src.to_le_bytes());
    img.write_sectors(sub, &sector).unwrap();
    let before = snapshot(&mut img);
    assert!(img.copy_dir_in(root, b"src", root, b"copy").is_err());
    assert_eq!(snapshot(&mut img), before);
}

#[test]
fn rejects_source_extent_mismarked_free_in_bitmap_without_overwriting_content() {
    let mut img = fresh(32);
    let root = img.boot().root_clus;
    let src = img.mkdir(b"src").unwrap();
    img.add_file_in(src, b"leaf", &[0x55; SECTOR_SIZE * 2])
        .unwrap();
    let file = img.stat("/src/leaf").unwrap();
    let mut bits = img.read_bitmap().unwrap();
    // The second file sector is still live despite the missing bitmap bit.
    let bit = usize::try_from(file.clus + 1 - img.boot().bitmap_sects).unwrap();
    bits[bit / 8] &= !(1 << (bit % 8));
    img.write_sectors(1, &bits).unwrap();
    let before = snapshot(&mut img);
    assert!(img.copy_dir_in(root, b"src", root, b"copy").is_err());
    assert_eq!(snapshot(&mut img), before);
}

#[test]
fn torn_write_at_each_stage_of_copy_with_root_growth_can_be_rolled_back_and_retried() {
    let mut original = fresh(64);
    let root = original.boot().root_clus;
    let src = original.mkdir(b"source").unwrap();
    original
        .add_file_in(src, b"leaf", &[0x5a; SECTOR_SIZE + 1])
        .unwrap();
    for n in 0..4 {
        original.add_file(format!("f{n}").as_bytes(), b"x").unwrap();
    }
    // Seed free sectors with nonzero old contents so zeroing newly allocated
    // space cannot accidentally pass as byte-exact rollback.
    let bitmap = original.read_bitmap().unwrap();
    for sector in 3_usize..64 {
        let bit = sector - 1;
        if bitmap[bit / 8] & (1 << (bit % 8)) == 0 {
            original
                .write_sectors(sector.try_into().unwrap(), &[0x9a; SECTOR_SIZE])
                .unwrap();
        }
    }
    let before = snapshot(&mut original);
    let mut storage = TornWrite::new(&before, usize::MAX);
    let mut healthy = RedSeaImage::mount(&mut storage, 0).unwrap();
    healthy.copy_dir_in(root, b"source", root, b"copy").unwrap();
    assert_ne!(healthy.boot().root_clus, root);
    assert!(storage.calls() > 0);
    for failure_at in 0..storage.calls() {
        let faulty = TornWrite::new(&before, failure_at);
        let mut img = RedSeaImage::mount(faulty, 0).unwrap();
        assert!(
            img.copy_dir_in(root, b"source", root, b"copy").is_err(),
            "expected failure during I/O call {failure_at}"
        );
        assert_eq!(
            snapshot(&mut img),
            before,
            "I/O failure {failure_at} wasn't rolled back"
        );
        assert_eq!(
            img.boot().root_clus,
            root,
            "cached boot changed on I/O failure {failure_at}"
        );
        img.copy_dir_in(root, b"source", root, b"copy")
            .expect("retry on the same mount");
        assert_eq!(img.open("/copy/leaf").unwrap(), &[0x5a; SECTOR_SIZE + 1]);
    }
}

#[test]
fn recursive_paste_copies_large_members_in_bounded_writes() {
    use std::io::{self, SeekFrom, Write};
    use std::ops::Range;

    struct BoundedDisk {
        bytes: Cursor<Vec<u8>>,
        reads: Vec<Range<u64>>,
    }
    impl Read for BoundedDisk {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            assert!(buffer.len() <= 128 * 1024, "oversized copy read");
            let start = self.bytes.position();
            let n = self.bytes.read(buffer)?;
            self.reads.push(start..self.bytes.position());
            Ok(n)
        }
    }
    impl Write for BoundedDisk {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            assert!(buffer.len() <= 128 * 1024, "oversized copy write");
            self.bytes.write(buffer)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.bytes.flush()
        }
    }
    impl Seek for BoundedDisk {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.bytes.seek(position)
        }
    }

    let mut image = fresh(8192);
    let root = image.boot().root_clus;
    let folder = image.mkdir(b"Source").unwrap();
    let nested = image.mkdir_in(folder, b"Nested").unwrap();
    let data = (0..(1024 * 1024 + 17))
        .map(|i| u8::try_from((i / 37) % 251).unwrap())
        .collect::<Vec<_>>();
    image.add_file_in(nested, b"Large", &data).unwrap();
    let source = image.stat("/Source/Nested/Large").unwrap();
    let mut disk = BoundedDisk {
        bytes: Cursor::new(snapshot(&mut image)),
        reads: Vec::new(),
    };

    RedSeaImage::mount(&mut disk, 0)
        .unwrap()
        .copy_dir_in(root, b"Source", root, b"Copy")
        .unwrap();
    let mut image = RedSeaImage::mount(disk.bytes, 0).unwrap();
    let extent_len = data.len().next_multiple_of(SECTOR_SIZE) as u64;
    let extent = |entry: DirEntry| {
        let start = u64::try_from(entry.clus).unwrap() * SECTOR_SIZE as u64;
        start..start + extent_len
    };
    let original = extent(source);
    let copy = extent(image.stat("/Copy/Nested/Large").unwrap());
    // The low-level reader itself chunks large requests. Ensure the copy
    // actually stages each chunk (reading its destination preimage) before
    // fetching the next, rather than accumulating the entire member in a Vec.
    let mut total = 0;
    let mut unstaged = 0;
    for read in disk.reads {
        if original.contains(&read.start) {
            let bytes = read.end - read.start;
            total += bytes;
            unstaged += bytes;
            assert!(unstaged <= 128 * 1024, "buffered {unstaged} source bytes");
        } else if copy.contains(&read.start) {
            unstaged = 0;
        }
    }
    assert_eq!(total, extent_len);
    assert_eq!(unstaged, 0);
    assert_eq!(image.open("/Copy/Nested/Large").unwrap(), data);
    assert_eq!(image.open("/Source/Nested/Large").unwrap(), data);
    assert!(paladin_core::verify::verify_volume(&mut image).ok);
}
