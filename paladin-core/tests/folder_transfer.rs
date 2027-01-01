use std::fs;
use std::io::Cursor;

#[path = "support/legacy_filename.rs"]
mod legacy_filename;

use paladin_core::transfer::{export_folder, import_folder, import_folder_in};
use paladin_core::{RedSeaFormatter, RedSeaImage};

fn volume(sectors: usize) -> Cursor<Vec<u8>> {
    let mut disk = Cursor::new(vec![0; sectors * 512]);
    RedSeaFormatter::format(&mut disk, i64::try_from(sectors).unwrap(), 0, 0).unwrap();
    disk
}

#[test]
fn nested_archive_and_empty_folders_round_trip_after_growth() {
    let host = tempfile::tempdir().unwrap();
    let src = host.path().join("project");
    fs::create_dir_all(src.join("Sources/Empty")).unwrap();
    let archive = paladin_core::compression::compress(b"hello TempleOS").unwrap();
    fs::write(src.join("Sources/Main.HC.Z"), &archive).unwrap();
    fs::write(src.join("empty.txt"), []).unwrap();
    for i in 0..12 {
        fs::write(src.join(format!("file{i}")), [0xff, 1, 2]).unwrap();
    }
    let mut disk = volume(512);
    let mut img = RedSeaImage::mount(&mut disk, 0).unwrap();
    let home = img.mkdir(b"Home").unwrap();
    for i in 0..5 {
        img.add_file_in(home, format!("f{i}").as_bytes(), &[])
            .unwrap();
    }
    import_folder(&mut img, &src, "/Home/Project").unwrap();
    assert_ne!(img.stat("/Home").unwrap().clus, home);
    assert!(
        img.stat("/Home/Project/Sources/Empty")
            .unwrap()
            .attr
            .is_dir()
    );
    assert_eq!(
        img.open("/Home/Project/Sources/Main.HC.Z").unwrap(),
        archive
    );
    let deleted = img.stat("/Home/Project").unwrap().clus;
    img.delete_in(deleted, b"file0").unwrap();
    let dst = host.path().join("out");
    export_folder(&mut img, "/Home/Project", &dst).unwrap();
    assert!(dst.join("Sources/Empty").is_dir());
    assert_eq!(fs::read(dst.join("Sources/Main.HC.Z")).unwrap(), archive);
    assert_eq!(fs::read(dst.join("file11")).unwrap(), [0xff, 1, 2]);
    assert_eq!(fs::metadata(dst.join("empty.txt")).unwrap().len(), 0);
    assert!(!dst.join("file0").exists());
    assert!(export_folder(&mut img, "/Home", &dst).is_err());
    assert!(import_folder(&mut img, &src, "/Home/Project").is_err());
}

#[test]
fn import_errors_preserve_the_original_image_and_exclusions_follow_hard_links() {
    let host = tempfile::tempdir().unwrap();
    let src = host.path().join("project");
    fs::create_dir_all(src.join(".invalid")).unwrap();
    fs::write(src.join("first"), [0; 512]).unwrap();
    let mut disk = volume(32);
    let original = disk.get_ref().clone();
    assert!(
        import_folder(
            &mut RedSeaImage::mount(&mut disk, 0).unwrap(),
            &src,
            "/project"
        )
        .is_err()
    );
    assert!(disk.get_ref() == &original);
    fs::remove_dir(src.join(".invalid")).unwrap();
    // The files fit the raw capacity check but cannot all be allocated.
    fs::write(src.join("second"), [0; 15 * 512]).unwrap();
    fs::write(src.join("third"), [0; 15 * 512]).unwrap();
    assert!(
        import_folder(
            &mut RedSeaImage::mount(&mut disk, 0).unwrap(),
            &src,
            "/project"
        )
        .is_err()
    );
    assert!(disk.get_ref() == &original);
    fs::remove_file(src.join("third")).unwrap();
    fs::hard_link(src.join("second"), src.join("same.iso")).unwrap();
    let mut img = RedSeaImage::mount(&mut disk, 0).unwrap();
    let root = img.boot().root_clus;
    import_folder_in(&mut img, &src, root, b"project", &[&src.join("second")]).unwrap();
    assert!(img.stat("/project/first").is_ok());
    assert!(img.stat("/project/second").is_err());
    assert!(img.stat("/project/same.iso").is_err());
}

#[test]
fn an_unsafe_name_cannot_escape_the_host_destination_or_leave_a_partial_export() {
    let host = tempfile::tempdir().unwrap();
    let mut disk = volume(32);
    let mut img = RedSeaImage::mount(&mut disk, 0).unwrap();
    img.add_file(b"Good", b"good").unwrap();
    img.add_file(b"Marker", b"bad").unwrap();
    let root = img.boot().root_clus;
    legacy_filename::patch(&mut img, root, b"Marker", b"../bad");
    let mut img = RedSeaImage::mount(&mut disk, 0).unwrap();
    let dest = host.path().join("out");
    assert!(export_folder(&mut img, "/", &dest).is_err());
    assert_eq!(fs::read_dir(host.path()).unwrap().count(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_exports_case_distinct_files_with_original_names_and_contents() {
    let host = tempfile::tempdir().unwrap();
    let dest = host.path().join("output");
    let mut disk = volume(32);
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    image.add_file(b"Hello", b"mixed case\0").unwrap();
    image.add_file(b"HELLO", b"UPPERCASE\xff").unwrap();

    export_folder(&mut image, "/", &dest).unwrap();

    let mut names: Vec<_> = fs::read_dir(&dest)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["HELLO", "Hello"]);
    assert_eq!(fs::read(dest.join("Hello")).unwrap(), b"mixed case\0");
    assert_eq!(fs::read(dest.join("HELLO")).unwrap(), b"UPPERCASE\xff");
}

#[cfg(windows)]
#[test]
fn windows_detects_case_collisions_and_device_names_before_publication() {
    let temp = tempfile::tempdir().unwrap();
    for names in [
        &["Hello", "HELLO"][..],
        &["Aux.txt"],
        &["file-stream"],
        &["COM¹"],
    ] {
        let mut disk = volume(32);
        let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
        for name in names {
            image.add_file(name.as_bytes(), b"abc").unwrap();
        }
        if names == ["file-stream"] {
            let root = image.boot().root_clus;
            legacy_filename::patch(&mut image, root, b"file-stream", b"file:stream");
        }
        assert!(export_folder(&mut image, "/", &temp.path().join("output")).is_err());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }
}

#[test]
fn root_transfers_refuse_a_redirected_self_record_before_writing() {
    let host = tempfile::tempdir().unwrap();
    let project = host.path().join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("marker"), b"original").unwrap();
    let mut disk = volume(32);
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    let root = image.boot().root_clus;
    let child = image.mkdir(b"Sub").unwrap();
    image.add_file(b"Top", b"root file").unwrap();
    image.add_file_in(child, b"Nested", b"child file").unwrap();
    let mut sector = image.read_sectors(root, 1).unwrap();
    sector[40..48].copy_from_slice(&child.to_le_bytes());
    image.write_sectors(root, &sector).unwrap();
    let original = disk.get_ref().clone();

    let destination = host.path().join("output");
    for source in ["", "/", "///"] {
        let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
        assert_eq!(image.stat(source).unwrap().clus, child);
        let error = export_folder(&mut image, source, &destination).unwrap_err();
        assert!(
            error.to_string().contains("root directory self-record"),
            "{error}"
        );
        let error = import_folder(&mut image, &project, &format!("{source}Imported")).unwrap_err();
        assert!(
            error.to_string().contains("root directory self-record"),
            "{error}"
        );
        assert_eq!(disk.get_ref(), &original);
    }
    assert!(!destination.exists());
    assert_eq!(fs::read_dir(host.path()).unwrap().count(), 1);
    assert_eq!(fs::read(project.join("marker")).unwrap(), b"original");
}
