//! In-image .Z conversion against formatted RedSea directory records and sectors.

use std::io::{Cursor, Read, Seek};

use paladin_core::attr::raw;
use paladin_core::compression::{compress, decompress};
use paladin_core::{DIR_ENTRY_SIZE, DirEntry, RedSeaFormatter, RedSeaImage, SECTOR_SIZE};

mod support;
use support::TornWrite;

type Image = RedSeaImage<Cursor<Vec<u8>>>;

fn fresh(sectors: usize) -> Image {
    let mut storage = Cursor::new(vec![0; sectors * SECTOR_SIZE]);
    // Use nonzero volume-local cluster numbers to exercise bitmap indexing.
    RedSeaFormatter::format(&mut storage, sectors.try_into().unwrap(), 88, 0).unwrap();
    RedSeaImage::mount(storage, 0).unwrap()
}

fn snapshot<R: Read + Seek>(image: &mut RedSeaImage<R>) -> Vec<u8> {
    let boot = image.boot();
    image
        .read_sectors(boot.drv_offset, boot.sects.try_into().unwrap())
        .unwrap()
}

// Edit a slot in a single-sector fixture directory to model foreign records.
fn edit_slot(image: &mut Image, parent: i64, name: &[u8], edit: impl FnOnce(&mut [u8])) {
    let mut sector = image.read_sectors(parent, 1).unwrap();
    let (slots, _) = sector.as_chunks_mut::<DIR_ENTRY_SIZE>();
    let slot = slots
        .iter_mut()
        .find(|slot| DirEntry::parse(slot.as_slice()).unwrap().name == name)
        .unwrap();
    edit(slot);
    image.write_sectors(parent, &sector).unwrap();
}

fn allocated(image: &mut Image) -> u32 {
    image
        .read_bitmap()
        .unwrap()
        .iter()
        .map(|byte| byte.count_ones())
        .sum()
}

#[test]
fn round_trip_preserves_the_directory_slot_raw_name_metadata_and_free_space() {
    let mut image = fresh(48);
    let parent = image.mkdir(b"subdir").unwrap();
    let name = b"\xfe.HC";
    let packed_name = b"\xfe.HC.Z";
    let data = vec![0xc7; 3 * SECTOR_SIZE + 57];
    // Tombstoned names do not collide. Five children fill this directory.
    image.add_file_in(parent, packed_name, b"old").unwrap();
    image.delete_in(parent, packed_name).unwrap();
    image.add_file_in(parent, name, &data).unwrap();
    for sibling in [b"one".as_slice(), b"two", b"three"] {
        image.add_file_in(parent, sibling, sibling).unwrap();
    }
    let flags = raw::HIDDEN | raw::CONTIGUOUS | raw::RESIDENT | 0x8000;
    let datetime = [7, 2, 3, 4, 5, 6, 7, 8];
    edit_slot(&mut image, parent, name, |slot| {
        slot[..2].copy_from_slice(&flags.to_le_bytes());
        slot[56..64].copy_from_slice(&datetime);
    });
    let before = image.read_dir(parent).unwrap();
    let index = before.iter().position(|entry| entry.name == name).unwrap();
    let before_alloc = allocated(&mut image);
    assert_eq!(image.compress_file_in(parent, name).unwrap(), packed_name);
    let mut packed = image.read_dir(parent).unwrap();
    let entry = &packed[index];
    assert_eq!(entry.name, packed_name);
    assert_eq!(entry.attr.raw(), flags | raw::COMPRESSED);
    assert_eq!(entry.datetime, datetime);
    let archive = image.read_file(entry).unwrap();
    assert_eq!(archive.len(), usize::try_from(entry.size).unwrap());
    assert_eq!(decompress(&archive).unwrap(), data);
    assert_eq!(allocated(&mut image), before_alloc - 3);
    packed[index] = before[index].clone();
    assert_eq!(packed, before);

    // Reopen from the committed bytes so success also covers persistent state.
    let mut image = RedSeaImage::mount(Cursor::new(snapshot(&mut image)), 0).unwrap();
    assert_eq!(image.stat("/subdir").unwrap().clus, parent);
    assert_eq!(image.decompress_file_in(parent, packed_name).unwrap(), name);
    let restored = image.read_dir(parent).unwrap();
    assert_eq!(restored[index].name, name);
    assert_eq!(restored[index].attr.raw(), flags);
    assert_eq!(restored[index].datetime, datetime);
    assert_eq!(image.read_file(&restored[index]).unwrap(), data);
    assert_eq!(allocated(&mut image), before_alloc);
}

#[test]
fn extensionless_empty_files_with_unallocated_clusters_round_trip() {
    for sentinel in [-1_i64, 0] {
        let mut image = fresh(32);
        let root = image.boot().root_clus;
        image.add_file(b"README", b"").unwrap();
        // TempleOS uses -1 for an unallocated empty file. Other images use zero.
        let old = image.stat("/README").unwrap().clus;
        let boot = image.boot();
        let bitmap_clus = boot.drv_offset + 1;
        let bit = usize::try_from(old - boot.drv_offset - boot.bitmap_sects).unwrap();
        let mut bitmap = image.read_bitmap().unwrap();
        bitmap[bit / 8] &= !(1 << (bit % 8));
        image.write_sectors(bitmap_clus, &bitmap).unwrap();
        edit_slot(&mut image, root, b"README", |slot| {
            slot[40..48].copy_from_slice(&sentinel.to_le_bytes());
        });
        assert_eq!(
            image.compress_file_in(root, b"README").unwrap(),
            b"README..Z"
        );
        assert_eq!(decompress(&image.open("/README..Z").unwrap()).unwrap(), b"");
        assert_eq!(
            image.decompress_file_in(root, b"README..Z").unwrap(),
            b"README"
        );
        assert_eq!(image.open("/README").unwrap(), b"");
    }
}

#[test]
fn a_foreign_single_suffix_or_compressed_flag_allows_expansion() {
    let mut image = fresh(32);
    let root = image.boot().root_clus;
    let packed = compress(b"unusual archive").unwrap();
    image.add_file(b"host.Z", &packed).unwrap();
    assert!(!image.stat("/host.Z").unwrap().attr.is_compressed());
    assert_eq!(image.decompress_file_in(root, b"host.Z").unwrap(), b"host");
    assert_eq!(image.open("/host").unwrap(), b"unusual archive");

    image.add_file(b"flagged", &packed).unwrap();
    edit_slot(&mut image, root, b"flagged", |slot| {
        slot[..2].copy_from_slice(&(raw::COMPRESSED | raw::CONTIGUOUS).to_le_bytes());
        slot[56..64].fill(9);
    });
    assert_eq!(
        image.decompress_file_in(root, b"flagged").unwrap(),
        b"flagged"
    );
    let entry = image.stat("/flagged").unwrap();
    assert_eq!(entry.attr.raw(), raw::CONTIGUOUS);
    assert_eq!(entry.datetime, [9; 8]);
    assert_eq!(image.read_file(&entry).unwrap(), b"unusual archive");
}

#[test]
fn expands_one_layer_at_a_time_and_preserves_volume_labels() {
    let mut image = fresh(32);
    let root = image.boot().root_clus;
    let inner = compress(b"nested archive").unwrap();
    image
        .add_file(b"note.TXT.Z.Z", &compress(&inner).unwrap())
        .unwrap();
    image.decompress_file_in(root, b"note.TXT.Z.Z").unwrap();
    let entry = image.stat("/note.TXT.Z").unwrap();
    assert!(entry.attr.is_compressed());
    assert_eq!(image.read_file(&entry).unwrap(), inner);
    image.decompress_file_in(root, b"note.TXT.Z").unwrap();
    assert_eq!(image.open("/note.TXT").unwrap(), b"nested archive");

    for name in [b"Label".as_slice(), b"Label.DD.Z"] {
        image.add_file(name, &inner).unwrap();
        edit_slot(&mut image, root, name, |slot| {
            slot[..2].copy_from_slice(&raw::VOL_ID.to_le_bytes());
        });
        let before = snapshot(&mut image);
        assert!(image.compress_file_in(root, name).is_err());
        assert!(image.decompress_file_in(root, name).is_err());
        assert_eq!(snapshot(&mut image), before);
    }
}

#[test]
fn rejected_conversions_leave_the_image_byte_identical() {
    let mut image = fresh(32);
    let mut root = image.boot().root_clus;
    let packed = compress(b"belongs to an existing archive").unwrap();
    let oversized = compress(&vec![0x11; 64 * SECTOR_SIZE]).unwrap();
    let long_name = [b'n'; 37];
    for (name, bytes) in [
        (b"busy.HC".as_slice(), b"belongs to plain file".as_slice()),
        (b"busy.HC.Z", &packed),
        (b"bad.Z", b"invalid archive"),
        (b"large.BIN.Z", &oversized),
        (&long_name, b"legal plain name"),
        (b"gone", b"previous contents"),
    ] {
        root = image.add_file_in_with_parent(root, name, bytes).unwrap();
    }
    image.delete_in(root, b"gone").unwrap();
    let (root, _) = image.mkdir_in_with_parent(root, b"folder").unwrap();
    let before = snapshot(&mut image);
    for name in [
        b"busy.HC".as_slice(),
        b"busy.HC.Z",
        b"gone",
        b"folder",
        b"..",
        &long_name,
    ] {
        assert!(image.compress_file_in(root, name).is_err(), "{name:?}");
        assert_eq!(snapshot(&mut image), before, "{name:?}");
    }
    for name in [
        b"busy.HC.Z".as_slice(),
        b"busy.HC",
        b"bad.Z",
        b"large.BIN.Z",
        b"folder",
    ] {
        assert!(image.decompress_file_in(root, name).is_err(), "{name:?}");
        assert_eq!(snapshot(&mut image), before, "{name:?}");
    }
}

#[test]
fn full_volume_reuses_source_space_during_compression_and_expansion() {
    let mut image = fresh(32);
    let root = image.boot().root_clus;
    let data = vec![b'A'; 10 * SECTOR_SIZE];
    image.add_file(b"file.BIN", &data).unwrap();
    let source = image.stat("/file.BIN").unwrap().clus;
    let free_tail = usize::try_from(image.boot().volume_end() - source - 10).unwrap();
    let neighbor = vec![0xf5; free_tail * SECTOR_SIZE];
    image.add_file(b"neighbor", &neighbor).unwrap();
    assert!(image.add_file(b"another", b"no space").is_err());
    image.compress_file_in(root, b"file.BIN").unwrap();
    image.decompress_file_in(root, b"file.BIN.Z").unwrap();
    assert_eq!(image.open("/file.BIN").unwrap(), data);
    assert_eq!(image.open("/neighbor").unwrap(), neighbor);
}

#[test]
fn conversion_rejects_source_extents_shared_with_live_files_or_directories() {
    let mut image = fresh(32);
    let root = image.boot().root_clus;
    let sub = image.mkdir(b"sub").unwrap();
    image.add_file_in(sub, b"regular", b"source data").unwrap();
    image.add_file(b"sibling", b"somebody else's data").unwrap();
    let sibling = image.stat("/sibling").unwrap().clus;
    for live_extent in [root, sub, sibling] {
        edit_slot(&mut image, sub, b"regular", |slot| {
            slot[40..48].copy_from_slice(&live_extent.to_le_bytes());
        });
        let before = snapshot(&mut image);
        assert!(image.compress_file_in(sub, b"regular").is_err());
        assert_eq!(snapshot(&mut image), before);
    }
}

#[test]
fn interrupted_conversions_roll_back_each_write_and_allow_retry() {
    let data = vec![b'A'; 5 * SECTOR_SIZE];
    let archive = compress(&data).unwrap();
    for expand in [false, true] {
        let mut original = fresh(32);
        let root = original.boot().root_clus;
        if expand {
            original.add_file(b"file.TXT.Z", &archive).unwrap();
        } else {
            original.add_file(b"file.TXT", &data).unwrap();
        }
        original.add_file(b"neighbor", b"unchanged").unwrap();
        let before = snapshot(&mut original);
        let mut counter = TornWrite::new(&before, usize::MAX);
        let mut healthy = RedSeaImage::mount(&mut counter, 0).unwrap();
        if expand {
            healthy.decompress_file_in(root, b"file.TXT.Z").unwrap();
        } else {
            healthy.compress_file_in(root, b"file.TXT").unwrap();
        }
        let committed = snapshot(&mut healthy);
        assert!(counter.calls() > 0);
        for failure in 0..counter.calls() {
            let mut image = RedSeaImage::mount(TornWrite::new(&before, failure), 0).unwrap();
            let convert = |image: &mut RedSeaImage<TornWrite>| {
                if expand {
                    image.decompress_file_in(root, b"file.TXT.Z")
                } else {
                    image.compress_file_in(root, b"file.TXT")
                }
            };
            assert!(
                convert(&mut image).is_err(),
                "expand={expand} call={failure}"
            );
            assert_eq!(
                snapshot(&mut image),
                before,
                "expand={expand} call={failure}"
            );
            convert(&mut image).unwrap();
            assert_eq!(
                snapshot(&mut image),
                committed,
                "expand={expand} call={failure}"
            );
        }
    }
}

#[test]
fn ambiguous_trailing_dot_compression_preserves_the_volume() {
    for has_sibling in [false, true] {
        let mut image = fresh(32);
        let root = image.boot().root_clus;
        image.add_file(b"host.", b"trailing dot").unwrap();
        if has_sibling {
            image.add_file(b"host", b"extensionless").unwrap();
        }
        let before = snapshot(&mut image);
        let error = image.compress_file_in(root, b"host.").unwrap_err();
        assert!(error.to_string().contains("trailing dot"), "{error}");
        assert_eq!(snapshot(&mut image), before);
        assert_eq!(image.open("/host.").unwrap(), b"trailing dot");
        if has_sibling {
            assert_eq!(image.compress_file_in(root, b"host").unwrap(), b"host..Z");
            assert_eq!(image.decompress_file_in(root, b"host..Z").unwrap(), b"host");
            assert_eq!(image.open("/host").unwrap(), b"extensionless");
            assert_eq!(image.open("/host.").unwrap(), b"trailing dot");
        }
    }
    let mut image = fresh(32);
    let root = image.boot().root_clus;
    for name in [b"host..".as_slice(), b"host.HC."] {
        image.add_file(name, b"reversible").unwrap();
        let archive = image.compress_file_in(root, name).unwrap();
        assert_eq!(image.decompress_file_in(root, &archive).unwrap(), name);
    }
}
