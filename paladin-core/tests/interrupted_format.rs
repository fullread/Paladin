use std::io::Cursor;

use paladin_core::{RedSeaError, RedSeaFormatter, RedSeaImage, SECTOR_SIZE, is_redsea_signature};

#[path = "support/limited_writes.rs"]
mod limited_writes;
use limited_writes::LimitedWrites;

const SECTORS: usize = 16;
const OLD_SECTORS: usize = SECTORS - 1;
// One bitmap sector, one root sector, one boot sector, then the signature byte.
const BOOT_WRITE_START: usize = 2 * SECTOR_SIZE;
const FORMAT_BYTES: usize = 3 * SECTOR_SIZE + 1;

#[test]
fn interrupted_format_of_a_blank_volume_stays_unmountable_until_the_final_byte() {
    let blank = vec![0; SECTORS * SECTOR_SIZE];
    check_all_prefixes(&blank, false);
}

#[test]
fn interrupted_reformat_can_mount_old_geometry_with_overwritten_metadata() {
    let mut initial = vec![0; SECTORS * SECTOR_SIZE];
    let mut disk = Cursor::new(initial.as_mut_slice());
    RedSeaFormatter::format(&mut disk, OLD_SECTORS as i64, 0, 0).unwrap();
    let mut old = RedSeaImage::mount(disk, 0).unwrap();
    old.add_file(b"KEEP.TXT", b"original contents").unwrap();
    check_all_prefixes(&initial, true);
}

fn check_all_prefixes(initial: &[u8], populated: bool) {
    let mut empty = vec![0; SECTORS * SECTOR_SIZE];
    RedSeaFormatter::format(&mut Cursor::new(&mut empty), SECTORS as i64, 0, 0).unwrap();

    for accepted in 0..=FORMAT_BYTES {
        let mut bytes = initial.to_vec();
        let mut disk = LimitedWrites {
            bytes: Cursor::new(bytes.as_mut_slice()),
            writes_left: 0,
            final_bytes: accepted,
        };
        let result = RedSeaFormatter::format(&mut disk, SECTORS as i64, 0, 0);
        let complete = accepted == FORMAT_BYTES;
        assert_eq!(disk.final_bytes, 0, "unused budget at {accepted} bytes");
        if complete {
            result.unwrap();
        } else {
            assert!(
                matches!(result, Err(RedSeaError::Io(_))),
                "expected an I/O failure after {accepted} bytes, got {result:?}"
            );
        }

        // The bitmap and root occupy consecutive sectors on disk and are written
        // in that order. The remaining suffix, including file data, stays intact.
        let end = SECTOR_SIZE + accepted.min(BOOT_WRITE_START);
        assert_eq!(
            &bytes[SECTOR_SIZE..end],
            &empty[SECTOR_SIZE..end],
            "written metadata at {accepted} bytes"
        );
        assert_eq!(
            &bytes[end..],
            &initial[end..],
            "unwritten data at {accepted} bytes"
        );
        let boot_prefix = accepted.saturating_sub(BOOT_WRITE_START).min(SECTOR_SIZE);
        assert_eq!(
            &bytes[boot_prefix..SECTOR_SIZE],
            &initial[boot_prefix..SECTOR_SIZE],
            "unwritten boot bytes at {accepted} bytes"
        );

        // An old 0x88 survives the first three bytes of the boot-sector write.
        let mountable = complete || (populated && accepted < BOOT_WRITE_START + 4);
        assert_eq!(
            bytes[3],
            if mountable { 0x88 } else { 0 },
            "boot signature byte at {accepted} bytes"
        );
        assert_eq!(
            is_redsea_signature(&bytes),
            mountable,
            "probe at {accepted} bytes"
        );
        let mounted = RedSeaImage::mount(Cursor::new(&bytes), 0);
        assert_eq!(mounted.is_ok(), mountable, "mount at {accepted} bytes");
        if let Ok(mut image) = mounted {
            let sectors = if complete { SECTORS } else { OLD_SECTORS };
            assert_eq!(
                image.boot().sects,
                sectors as i64,
                "geometry at {accepted} bytes"
            );
            if accepted <= SECTOR_SIZE {
                assert_eq!(
                    image.open("/KEEP.TXT").unwrap(),
                    b"original contents",
                    "old file at {accepted} bytes"
                );
            }
            if accepted == SECTOR_SIZE {
                // The live file's sectors are now free. Only the bitmap and root remain reserved.
                let bitmap = image.read_bitmap().unwrap();
                assert_eq!(bitmap[0], 0b11);
                assert!(bitmap[1..].iter().all(|&byte| byte == 0));
            }
            if accepted >= BOOT_WRITE_START {
                let root = image.root_dir().unwrap();
                assert_eq!(root.len(), 1, "empty root at {accepted} bytes");
                assert_eq!(root[0].name, b"..", "parent link at {accepted} bytes");
            }
        }
    }
}
