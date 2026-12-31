use std::io::Cursor;

use paladin_core::{DIR_ENTRY_SIZE, RedSeaFormatter, RedSeaImage, SECTOR_SIZE};

#[test]
fn formatter_writes_the_native_root_records_at_an_embedded_offset() {
    let offset = SECTOR_SIZE;
    let sectors = 32;
    let mut bytes = vec![0; offset + sectors * SECTOR_SIZE];
    RedSeaFormatter::format(
        &mut Cursor::new(&mut bytes),
        sectors as i64,
        88,
        offset as u64,
    )
    .unwrap();

    // Inspect the bytes consumed by RedSeaFilesFind. The absolute cluster is
    // 88 + one boot sector + one bitmap sector, independent of the byte offset.
    let start = offset + 2 * SECTOR_SIZE;
    let mut expected = [0; SECTOR_SIZE];
    for (slot, name, size) in [(0, b".".as_slice(), 512_i64), (1, b"..".as_slice(), 0)] {
        let record = &mut expected[slot * DIR_ENTRY_SIZE..(slot + 1) * DIR_ENTRY_SIZE];
        record[..2].copy_from_slice(&0x0810_u16.to_le_bytes()); // DIR | CONTIGUOUS
        record[2..2 + name.len()].copy_from_slice(name);
        record[40..48].copy_from_slice(&90_i64.to_le_bytes());
        record[48..56].copy_from_slice(&size.to_le_bytes());
    }
    assert_eq!(&bytes[start..start + SECTOR_SIZE], &expected);
}

#[test]
fn root_relocation_preserves_native_and_legacy_slot_one() {
    for legacy in [false, true] {
        let mut storage = Cursor::new(vec![0; 32 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut storage, 32, 0, 0).unwrap();
        let (root, child);
        {
            let mut image = RedSeaImage::mount(&mut storage, 0).unwrap();
            root = image.boot().root_clus;
            child = image.mkdir(b"first").unwrap();
            image.add_file_in(child, b"note", b"original").unwrap();
        }
        if legacy {
            // Earlier Paladin placed the first ordinary child in slot 1.
            let start = usize::try_from(root).unwrap() * SECTOR_SIZE;
            let sector = &mut storage.get_mut()[start..start + SECTOR_SIZE];
            sector.copy_within(2 * DIR_ENTRY_SIZE..3 * DIR_ENTRY_SIZE, DIR_ENTRY_SIZE);
            sector[2 * DIR_ENTRY_SIZE..3 * DIR_ENTRY_SIZE].fill(0);
        }
        {
            let mut image = RedSeaImage::mount(&mut storage, 0).unwrap();
            assert_eq!(image.open("/first/note").unwrap(), b"original");
            // The first child occupies the sector next to root, forcing
            // relocation when an insertion needs a second directory sector.
            for n in 0..8 {
                image.add_file(format!("file{n}").as_bytes(), b"x").unwrap();
                if image.boot().root_clus != root {
                    break;
                }
            }
        }

        let mut image = RedSeaImage::mount(&mut storage, 0).unwrap();
        let new_root = image.boot().root_clus;
        assert_ne!(new_root, root);
        let body = image.read_sectors(new_root, 1).unwrap();
        let one = &body[DIR_ENTRY_SIZE..2 * DIR_ENTRY_SIZE];
        if legacy {
            assert_eq!(&one[2..8], b"first\0");
            assert_eq!(one[40..48], child.to_le_bytes());
        } else {
            assert_eq!(&one[2..5], b"..\0");
            assert_eq!(one[40..48], new_root.to_le_bytes());
            assert_eq!(one[48..56], 0_i64.to_le_bytes());
        }
        assert_eq!(image.stat("/first").unwrap().clus, child);
        assert_eq!(image.open("/first/note").unwrap(), b"original");
        assert_eq!(image.read_dir(child).unwrap()[0].clus, new_root);
    }
}
