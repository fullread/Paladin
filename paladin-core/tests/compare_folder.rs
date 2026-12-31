use std::fs;
use std::io::{Cursor, ErrorKind};

use paladin_core::compare::{Difference, DifferenceKind, compare_folder};
use paladin_core::compression::compress;
use paladin_core::transfer::import_folder;
use paladin_core::{DIR_ENTRY_SIZE, RedSeaError, RedSeaFormatter, RedSeaImage, SECTOR_SIZE};

fn volume(sectors: usize) -> Cursor<Vec<u8>> {
    let mut disk = Cursor::new(vec![0; sectors * SECTOR_SIZE]);
    RedSeaFormatter::format(&mut disk, sectors.try_into().unwrap(), 0, 0).unwrap();
    disk
}

#[test]
fn compares_live_relative_paths_under_the_selected_folder_in_byte_order() {
    use DifferenceKind::{DifferentBytes, OnlyInImage, OnlyOnHost, TypeMismatch};

    let temp = tempfile::tempdir().unwrap();
    let host = temp.path();
    fs::create_dir_all(host.join("Nested/Empty")).unwrap();
    fs::create_dir_all(host.join("Subtree/Deeper")).unwrap();
    fs::write(host.join("Subtree/Deeper/File"), b"some data").unwrap();
    fs::write(host.join("Nested/Size"), b"x").unwrap();
    fs::write(host.join("Nested/Equal"), b"same").unwrap();
    fs::write(host.join("Nested/Case"), b"capitalization").unwrap();
    fs::create_dir(host.join("WasDir")).unwrap();
    fs::write(host.join("WasDir/Child"), b"text").unwrap();
    fs::write(host.join("WasFile"), []).unwrap();

    let mut disk = volume(128);
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    import_folder(&mut image, host, "/Selected").unwrap();
    image.add_file(b"Outside", b"outside the scope").unwrap();
    let scope = image.stat("/Selected").unwrap().clus;
    let nested = image.stat("/Selected/Nested").unwrap().clus;
    image.add_file_in(nested, b"Deleted", b"old").unwrap();
    image.delete_in(nested, b"Deleted").unwrap();

    // This seekable source exposes only immutable bytes, as on a read-only mount.
    let mut image = RedSeaImage::mount(Cursor::new(disk.get_ref().as_slice()), 0).unwrap();
    assert!(
        compare_folder(&mut image, scope, host, || true)
            .unwrap()
            .is_empty()
    );

    fs::rename(host.join("Subtree"), host.join("NewTree")).unwrap();
    fs::remove_file(host.join("Nested/Case")).unwrap();
    fs::write(host.join("Nested/case"), b"capitalization").unwrap();
    fs::write(host.join("Nested/Size"), b"longer").unwrap();
    fs::write(host.join("Nested/Deleted"), b"old").unwrap();
    fs::remove_file(host.join("WasDir/Child")).unwrap();
    fs::remove_dir(host.join("WasDir")).unwrap();
    fs::write(host.join("WasDir"), b"now a file").unwrap();
    fs::remove_file(host.join("WasFile")).unwrap();
    fs::create_dir_all(host.join("WasFile/ChildDir")).unwrap();

    let expected = [
        ("Nested/Case", OnlyInImage),
        ("Nested/Deleted", OnlyOnHost),
        ("Nested/Size", DifferentBytes),
        ("Nested/case", OnlyOnHost),
        ("NewTree", OnlyOnHost),
        ("NewTree/Deeper", OnlyOnHost),
        ("NewTree/Deeper/File", OnlyOnHost),
        ("Subtree", OnlyInImage),
        ("Subtree/Deeper", OnlyInImage),
        ("Subtree/Deeper/File", OnlyInImage),
        ("WasDir", TypeMismatch),
        ("WasDir/Child", OnlyInImage),
        ("WasFile", TypeMismatch),
        ("WasFile/ChildDir", OnlyOnHost),
    ]
    .map(|(path, kind)| Difference {
        path: path.as_bytes().to_vec(),
        kind,
    });
    assert_eq!(
        compare_folder(&mut image, scope, host, || true).unwrap(),
        expected
    );
    assert_eq!(fs::read(host.join("Nested/Size")).unwrap(), b"longer");
    assert_eq!(fs::read(host.join("WasDir")).unwrap(), b"now a file");
    assert!(!host.join("Subtree").exists());
}

#[test]
fn compares_all_stored_bytes_including_an_archive_with_the_same_expanded_content() {
    let temp = tempfile::tempdir().unwrap();
    let host = temp.path();
    let mut disk = volume(4096);
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    let root = image.boot().root_clus;
    let expanded = vec![b'A'; 4096];
    let archive = compress(&expanded).unwrap();
    image.add_file(b"Data.TXT.Z", &archive).unwrap();
    fs::write(host.join("Data.TXT.Z"), &archive).unwrap();
    let mut large = vec![0x81; 1024 * 1024 + 13];
    image.add_file(b"Large", &large).unwrap();
    fs::write(host.join("Large"), &large).unwrap();
    assert!(
        compare_folder(&mut image, root, host, || true)
            .unwrap()
            .is_empty()
    );

    // A valid STORED-mode archive expands to the very same text as the LZW archive.
    let mut stored = Vec::new();
    stored.extend_from_slice(&((expanded.len() + 17) as i64).to_le_bytes());
    stored.extend_from_slice(&(expanded.len() as i64).to_le_bytes());
    stored.push(1);
    stored.extend_from_slice(&expanded);
    assert_eq!(
        paladin_core::compression::decompress(&stored).unwrap(),
        expanded
    );
    fs::write(host.join("Data.TXT.Z"), &stored).unwrap();
    *large.last_mut().unwrap() = 0;
    fs::write(host.join("Large"), &large).unwrap();
    assert_eq!(
        compare_folder(&mut image, root, host, || true).unwrap(),
        ["Data.TXT.Z", "Large"].map(|path| Difference {
            path: path.as_bytes().to_vec(),
            kind: DifferenceKind::DifferentBytes,
        })
    );
    assert_eq!(fs::read(host.join("Data.TXT.Z")).unwrap(), stored);
    assert_eq!(image.open("/Data.TXT.Z").unwrap(), archive);
}

#[test]
fn accepts_native_empty_files_and_reports_incomplete_comparisons() {
    let temp = tempfile::tempdir().unwrap();
    let host = temp.path();
    let mut image = RedSeaImage::mount(volume(32), 0).unwrap();
    let root = image.boot().root_clus;
    image.add_file(b"Empty", &[]).unwrap();
    let mut records = image.read_sectors(root, 1).unwrap();
    // Native empty files can have no data extent.
    records[2 * DIR_ENTRY_SIZE + 40..2 * DIR_ENTRY_SIZE + 48]
        .copy_from_slice(&(-1_i64).to_le_bytes());
    image.write_sectors(root, &records).unwrap();
    fs::write(host.join("Empty"), []).unwrap();
    assert!(
        compare_folder(&mut image, root, host, || true)
            .unwrap()
            .is_empty()
    );
    let cancelled = compare_folder(&mut image, root, host, || false).unwrap_err();
    assert!(matches!(cancelled, RedSeaError::Io(e) if e.kind() == ErrorKind::Interrupted));
    assert!(compare_folder(&mut image, root, &host.join("Empty"), || true).is_err());
}

#[test]
fn distinguishes_raw_image_names_with_the_same_lossy_display() {
    let temp = tempfile::tempdir().unwrap();
    let mut image = RedSeaImage::mount(volume(32), 0).unwrap();
    let root = image.boot().root_clus;
    for name in [b"File\xfe", b"File\xff"] {
        image.add_file(name, b"match").unwrap();
    }
    fs::write(temp.path().join("File\u{fffd}"), b"match").unwrap();
    assert_eq!(
        compare_folder(&mut image, root, temp.path(), || true).unwrap(),
        [
            Difference {
                path: "File\u{fffd}".as_bytes().to_vec(),
                kind: DifferenceKind::OnlyOnHost
            },
            Difference {
                path: b"File\xfe".to_vec(),
                kind: DifferenceKind::OnlyInImage
            },
            Difference {
                path: b"File\xff".to_vec(),
                kind: DifferenceKind::OnlyInImage
            },
        ]
    );
}

#[test]
fn reports_path_for_a_repeated_live_directory() {
    let temp = tempfile::tempdir().unwrap();
    let mut image = RedSeaImage::mount(volume(32), 0).unwrap();
    let root = image.boot().root_clus;
    let scope = image.mkdir(b"Scope").unwrap();
    image.mkdir_in(scope, b"Loop").unwrap();
    let mut records = image.read_sectors(scope, 1).unwrap();
    records[2 * DIR_ENTRY_SIZE + 40..2 * DIR_ENTRY_SIZE + 48].copy_from_slice(&scope.to_le_bytes());
    image.write_sectors(scope, &records).unwrap();
    let err = compare_folder(&mut image, root, temp.path(), || true).unwrap_err();
    assert!(err.to_string().contains("Scope/Loop"), "{err}");
}

#[cfg(unix)]
#[test]
fn refuses_host_symlinks_even_in_host_only_subtrees() {
    let temp = tempfile::tempdir().unwrap();
    let host = temp.path().join("host");
    fs::create_dir_all(host.join("subtree")).unwrap();
    std::os::unix::fs::symlink(temp.path(), host.join("subtree/Link")).unwrap();
    let mut image = RedSeaImage::mount(volume(32), 0).unwrap();
    let root = image.boot().root_clus;
    let err = compare_folder(&mut image, root, &host, || true).unwrap_err();
    assert!(err.to_string().contains("Link"), "{err}");
}
