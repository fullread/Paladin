use std::io::Cursor;

use paladin_core::{DIR_ENTRY_SIZE, DirEntry, RedSeaFormatter, RedSeaImage, SECTOR_SIZE};

type Image = RedSeaImage<Cursor<Vec<u8>>>;
const SECTORS: usize = 64;

fn fresh() -> Image {
    let mut storage = Cursor::new(vec![0; SECTORS * SECTOR_SIZE]);
    RedSeaFormatter::format(&mut storage, SECTORS.try_into().unwrap(), 0, 0).unwrap();
    RedSeaImage::mount(storage, 0).unwrap()
}

// Emulate an existing image with a folder named ".cache". Its parent record
// and its own self record both carry the old name. No production writer has
// to author a leading-dot directory to set up the fixture.
fn legacy_cache(img: &mut Image, parent: i64) -> i64 {
    let cache = img.mkdir_in(parent, b"xcache").unwrap();
    img.add_file_in(cache, b".state", b"old settings").unwrap();
    for directory in [parent, cache] {
        let mut sector = img.read_sectors(directory, 1).unwrap();
        let (slots, _) = sector.as_chunks_mut::<DIR_ENTRY_SIZE>();
        let record = slots
            .iter_mut()
            .find(|slot| DirEntry::parse(slot.as_slice()).unwrap().name == b"xcache")
            .unwrap();
        // The 38-byte name field starts immediately after the two attribute bytes.
        record[2] = b'.';
        img.write_sectors(directory, &sector).unwrap();
    }
    cache
}

#[test]
fn leading_dot_directory_destinations_are_rejected_before_changing_the_image() {
    let mut img = fresh();
    let root = img.boot().root_clus;
    img.mkdir(b"source").unwrap();
    let dst = img.mkdir(b"dst").unwrap();
    // The destination already needs to grow on its next successful insert.
    for name in [b"a", b"b", b"c", b"d", b"e"] {
        img.add_file_in(dst, name, name).unwrap();
    }
    let before = img.read_sectors(0, SECTORS).unwrap();
    for name in [b".config".as_slice(), b"..ordinary", b".\xFF"] {
        assert!(img.mkdir(name).is_err());
        assert!(img.mkdir_in_with_parent(dst, name).is_err());
        assert!(img.rename(b"source", name).is_err());
        assert!(img.rename_place(b"source", name).is_err());
        assert!(img.move_in(root, b"source", root, name).is_err());
        assert!(img.move_between_dirs(root, b"source", dst, name).is_err());
        assert!(img.copy_dir_in(root, b"source", dst, name).is_err());
        assert_eq!(img.read_sectors(0, SECTORS).unwrap(), before);
    }
}

#[test]
fn legacy_directories_can_be_inspected_and_renamed_to_an_ordinary_name() {
    for in_place in [true, false] {
        let mut img = fresh();
        let root = img.boot().root_clus;
        let cache = legacy_cache(&mut img, root);
        let mut img =
            RedSeaImage::mount(Cursor::new(img.read_sectors(0, SECTORS).unwrap()), 0).unwrap();
        assert_eq!(img.stat("/.cache").unwrap().clus, cache);
        assert!(
            img.root_dir()
                .unwrap()
                .iter()
                .any(|entry| entry.name == b".cache" && entry.attr.is_dir())
        );
        assert_eq!(img.open("/.cache/.state").unwrap(), b"old settings");

        let before = img.read_sectors(0, SECTORS).unwrap();
        assert!(img.rename(b".cache", b".cache").is_err());
        assert!(img.rename_place(b".cache", b".cache").is_err());
        assert!(img.move_in(root, b".cache", root, b".cache").is_err());
        assert_eq!(img.read_sectors(0, SECTORS).unwrap(), before);

        if in_place {
            img.rename_place(b".cache", b"cache").unwrap();
        } else {
            img.rename(b".cache", b"cache").unwrap();
            assert!(
                img.stat_including_deleted("/.cache")
                    .unwrap()
                    .attr
                    .is_deleted()
            );
        }
        assert!(img.stat("/.cache").is_err());
        assert_eq!(img.stat("/cache").unwrap().clus, cache);
        assert_eq!(img.open("/cache/.state").unwrap(), b"old settings");
    }
}

#[test]
fn recursive_copy_checks_each_live_folder_name_and_allows_repairing_a_legacy_name() {
    let mut img = fresh();
    let root = img.boot().root_clus;
    let src = img.mkdir(b"src").unwrap();
    let branch = img.mkdir_in(src, b"branch").unwrap();
    let cache = legacy_cache(&mut img, branch);
    let dst = img.mkdir(b"dst").unwrap();
    let before = img.read_sectors(0, SECTORS).unwrap();

    let error = img.copy_dir_in(root, b"src", dst, b"tree").unwrap_err();
    assert!(error.to_string().contains(".cache"), "{error}");
    assert!(img.copy_dir_in(branch, b".cache", dst, b".cache").is_err());
    assert!(
        img.move_between_dirs(branch, b".cache", dst, b".cache")
            .is_err()
    );
    assert_eq!(img.read_sectors(0, SECTORS).unwrap(), before);
    assert_eq!(
        img.open("/src/branch/.cache/.state").unwrap(),
        b"old settings"
    );

    img.copy_dir_in(branch, b".cache", dst, b"backup").unwrap();
    assert_eq!(img.open("/dst/backup/.state").unwrap(), b"old settings");
    img.move_between_dirs(branch, b".cache", dst, b"cache")
        .unwrap();
    assert_eq!(img.stat("/dst/cache").unwrap().clus, cache);
    assert_eq!(img.open("/dst/cache/.state").unwrap(), b"old settings");
    // The leading-dot name now survives only as a tombstone in the source.
    img.copy_dir_in(root, b"src", dst, b"tree").unwrap();
    assert!(img.stat("/dst/tree/branch").unwrap().attr.is_dir());
    assert!(
        img.stat_including_deleted("/dst/tree/branch/.cache")
            .is_err()
    );
}

#[test]
fn regular_files_keep_leading_dots_and_directories_allow_internal_dots() {
    let mut img = fresh();
    let root = img.boot().root_clus;
    let dir = img.mkdir(b"my.settings").unwrap();
    img.add_file(b".config", b"settings").unwrap();
    img.rename(b".config", b".config").unwrap();
    img.rename_place(b".config", b".config").unwrap();
    img.move_in(root, b".config", root, b".config").unwrap();
    img.rename(b".config", b".options").unwrap();
    img.rename_place(b".options", b"..prefs").unwrap();
    img.move_between_dirs(root, b"..prefs", dir, b".env")
        .unwrap();
    img.copy_dir_in(root, b"my.settings", root, b"settings.backup")
        .unwrap();
    assert_eq!(img.open("/my.settings/.env").unwrap(), b"settings");
    assert_eq!(img.open("/settings.backup/.env").unwrap(), b"settings");
}
