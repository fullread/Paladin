//! Cross-check the two views of a blank disc and native boot-template validation.

#[path = "support/stock_iso.rs"]
mod stock_iso;

use std::fs::{self, OpenOptions};
use std::io::Cursor;

use paladin_core::RedSeaImage;
use paladin_core::iso::{VOLUME_BYTE_OFFSET, create_bootable_iso, create_data_iso};

const BLOCK: usize = 2048;

fn iso_number(bytes: &[u8]) -> usize {
    let little = u32::from_le_bytes(bytes[..4].try_into().unwrap());
    let big = u32::from_be_bytes(bytes[4..8].try_into().unwrap());
    assert_eq!(little, big);
    usize::try_from(little).unwrap()
}

#[test]
fn iso_directory_points_at_the_live_writable_redsea_volume() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("data.iso");
    create_data_iso(&path, 1).unwrap();
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mut mounted = RedSeaImage::mount(file, VOLUME_BYTE_OFFSET).unwrap();
    mounted
        .add_file(b"NOTES.TXT", b"written after ISO creation")
        .unwrap();
    drop(mounted);

    let bytes = fs::read(path).unwrap();
    let primary = &bytes[16 * BLOCK..17 * BLOCK];
    assert_eq!(iso_number(&primary[80..88]) * BLOCK, bytes.len());
    assert_eq!(
        &bytes[18 * BLOCK + 314..18 * BLOCK + 330],
        b"TempleOS RedSea\0"
    );
    let directory = iso_number(&primary[158..166]) * BLOCK;
    let dot_len = usize::from(bytes[directory]);
    let dotdot_len = usize::from(bytes[directory + dot_len]);
    let record = &bytes[directory + dot_len + dotdot_len..];
    assert_eq!(&record[33..33 + usize::from(record[32])], b"REDSEA.IMG;1");
    let start = iso_number(&record[2..10]) * BLOCK;
    let size = iso_number(&record[10..18]);
    assert_eq!(u64::try_from(start).unwrap(), VOLUME_BYTE_OFFSET);
    assert_eq!(size, 1024 * 1024);
    let mut extracted = RedSeaImage::mount(Cursor::new(&bytes[start..start + size]), 0).unwrap();
    assert_eq!(
        extracted.open("/NOTES.TXT").unwrap(),
        b"written after ISO creation"
    );
}

#[test]
fn blank_data_disc_cannot_be_a_bootable_template() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("data.iso");
    let destination = temp.path().join("boot.iso");
    create_data_iso(&source, 1).unwrap();
    let before = fs::read(&source).unwrap();
    let error = create_bootable_iso(&source, &destination).unwrap_err();
    assert!(error.to_string().contains("El Torito"), "{error}");
    assert!(before == fs::read(&source).unwrap());
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
}

#[test]
fn rejects_a_damaged_catalog_and_a_stale_stock_kernel_pointer() {
    let Some(native) = stock_iso::path(false) else {
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("damaged.iso");
    let destination = temp.path().join("new.iso");
    let mut bytes = fs::read(native).unwrap();
    let catalog_ptr = 17 * BLOCK + 71;
    let catalog = u32::from_le_bytes(bytes[catalog_ptr..catalog_ptr + 4].try_into().unwrap())
        as usize
        * BLOCK;
    bytes[catalog + 28] ^= 1;
    fs::write(&source, &bytes).unwrap();
    let err = create_bootable_iso(&source, &destination).unwrap_err();
    assert!(err.to_string().contains("boot catalog"), "{err}");
    assert!(!destination.exists());
    bytes[catalog + 28] ^= 1;
    let loader =
        u32::from_le_bytes(bytes[catalog + 40..catalog + 44].try_into().unwrap()) as usize * BLOCK;
    let marker = b"TempleOS requires a 64-bit capable processor.\n\r\0";
    let pos = bytes[loader..loader + BLOCK]
        .windows(marker.len())
        .position(|s| s == marker)
        .unwrap();
    bytes[loader + pos + marker.len()] ^= 1;
    fs::write(&source, &bytes).unwrap();
    let err = create_bootable_iso(&source, &destination).unwrap_err();
    assert!(
        err.to_string().contains("boot loader no longer points"),
        "{err}"
    );
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
}
