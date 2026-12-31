use std::fs;
use std::io::Cursor;

#[path = "support/legacy_filename.rs"]
mod legacy_filename;

use paladin_core::transfer::import_folder;
use paladin_core::{RedSeaFormatter, RedSeaImage, SECTOR_SIZE};

const SECTORS: usize = 64;

fn disk() -> Cursor<Vec<u8>> {
    let mut disk = Cursor::new(vec![0; SECTORS * SECTOR_SIZE]);
    RedSeaFormatter::format(&mut disk, SECTORS.try_into().unwrap(), 0, 0).unwrap();
    disk
}

#[test]
fn new_filename_bytes_match_the_templeos_kernel() {
    // Punctuation accepted by char_bmp_filename in Kernel/StrA.HC (2017-11-20).
    let punctuation = b" !#$%&'(),-.@[]^_`{}~";
    let template = disk();
    for byte in 0..=u8::MAX {
        let mut image = RedSeaImage::mount(template.clone(), 0).unwrap();
        let name = [b'A', byte, b'B'];
        let allowed = byte.is_ascii_alphanumeric() || punctuation.contains(&byte) || byte >= 0x80;
        assert_eq!(
            image.add_file(&name, b"x").is_ok(),
            allowed,
            "byte {byte:#04x}"
        );
    }
}

#[test]
fn mutations_reject_plus_and_host_import_accepts_tilde() {
    let mut image = RedSeaImage::mount(disk(), 0).unwrap();
    let root = image.boot().root_clus;
    let folder = image.mkdir(b"folder").unwrap();
    image.add_file(b"original", b"keep").unwrap();

    let host = tempfile::tempdir().unwrap();
    fs::write(host.path().join("A+B.HC"), b"host file").unwrap();
    let invalid = b"A+B.HC";
    let before = image.read_sectors(0, SECTORS).unwrap();
    assert!(image.add_file(invalid, b"").is_err());
    assert!(image.mkdir(invalid).is_err());
    assert!(image.rename_in_place(root, b"original", invalid).is_err());
    assert!(image.rename_in(root, b"folder", invalid).is_err());
    assert!(
        image
            .move_between_dirs(root, b"original", folder, invalid)
            .is_err()
    );
    assert!(
        image
            .copy_file_in(root, b"original", folder, invalid)
            .is_err()
    );
    assert!(image.copy_dir_in(root, b"folder", root, invalid).is_err());
    assert!(import_folder(&mut image, host.path(), "/import").is_err());
    assert!(image.read_sectors(0, SECTORS).unwrap() == before);

    fs::rename(host.path().join("A+B.HC"), host.path().join("~")).unwrap();
    import_folder(&mut image, host.path(), "/~").unwrap();
    assert_eq!(image.open("/~/~").unwrap(), b"host file");
}

#[test]
fn legacy_plus_name_can_be_inspected_copied_under_a_new_name_and_repaired() {
    let mut disk = disk();
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    let folder = image.mkdir(b"src").unwrap();
    image
        .add_file_in(folder, b"A-B.HC", b"old payload")
        .unwrap();

    legacy_filename::patch(&mut image, folder, b"A-B.HC", b"A+B.HC");

    let mut image = RedSeaImage::mount(disk, 0).unwrap();
    let root = image.boot().root_clus;
    let original = image.stat("/src/A+B.HC").unwrap();
    assert!(image.read_dir(folder).unwrap().contains(&original));
    assert_eq!(image.open("/src/A+B.HC").unwrap(), b"old payload");

    let before = image.read_sectors(0, SECTORS).unwrap();
    image.rename_in_place(folder, b"A+B.HC", b"A+B.HC").unwrap();
    assert!(
        image
            .move_between_dirs(folder, b"A+B.HC", root, b"A+B.HC")
            .is_err()
    );
    assert!(image.copy_dir_in(root, b"src", root, b"backup").is_err());
    assert!(image.compress_file_in(folder, b"A+B.HC").is_err());
    assert!(image.read_sectors(0, SECTORS).unwrap() == before);
    image.copy_file_in(folder, b"A+B.HC", root, b"~").unwrap();
    image.rename_in(folder, b"A+B.HC", b"A~B.HC").unwrap();

    assert_eq!(image.open("/~").unwrap(), b"old payload");
    assert_eq!(image.open("/src/A~B.HC").unwrap(), b"old payload");
    let tombstone = image.stat_including_deleted("/src/A+B.HC").unwrap();
    assert!(tombstone.attr.is_deleted());
    assert_eq!(tombstone.clus, original.clus);
}
