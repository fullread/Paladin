use std::io::Cursor;

use paladin_core::{RedSeaFormatter, RedSeaImage, SECTOR_SIZE};

fn full_destination() -> (RedSeaImage<Cursor<Vec<u8>>>, i64) {
    let mut storage = Cursor::new(vec![0; 32 * SECTOR_SIZE]);
    RedSeaFormatter::format(&mut storage, 32, 0, 0).unwrap();
    let mut image = RedSeaImage::mount(storage, 0).unwrap();
    let destination = image.mkdir(b"dst").unwrap();
    // The first child occupies the adjacent sector so full-directory growth
    // must relocate rather than extending in place.
    for name in [b"a", b"b", b"c", b"d", b"e"] {
        image.add_file_in(destination, name, b"data").unwrap();
    }
    (image, destination)
}

#[test]
fn file_and_folder_creation_return_the_committed_parent() {
    let (mut image, old) = full_destination();
    let parent = image.add_file_in_with_parent(old, b"sixth", b"6").unwrap();
    assert_ne!(parent, old);
    assert_eq!(image.stat("/dst").unwrap().clus, parent);
    image.add_file_in(parent, b"seventh", b"7").unwrap();
    assert_eq!(image.open("/dst/sixth").unwrap(), b"6");
    assert_eq!(image.open("/dst/seventh").unwrap(), b"7");

    let (mut image, old) = full_destination();
    let (parent, child) = image.mkdir_in_with_parent(old, b"child").unwrap();
    assert_ne!(parent, old);
    assert_eq!(image.stat("/dst/child").unwrap().clus, child);
    let up = image
        .read_dir(child)
        .unwrap()
        .into_iter()
        .find(|e| e.name == b"..")
        .unwrap();
    assert_eq!(up.clus, parent);
    image.add_file_in(parent, b"another", b"bytes").unwrap();
    assert_eq!(image.open("/dst/another").unwrap(), b"bytes");
}

#[test]
fn allocation_failure_after_planned_growth_leaves_parent_and_storage_intact() {
    let (mut image, destination) = full_destination();
    let before = image.read_sectors(0, 32).unwrap();
    assert!(
        image
            .add_file_in(destination, b"huge", &[0; 32 * SECTOR_SIZE])
            .is_err()
    );
    assert_eq!(image.read_sectors(0, 32).unwrap(), before);
    assert_eq!(image.stat("/dst").unwrap().clus, destination);
    let new_parent = image
        .add_file_in_with_parent(destination, b"retry", b"ok")
        .unwrap();
    assert_ne!(new_parent, destination);
    assert_eq!(image.open("/dst/retry").unwrap(), b"ok");
}

#[test]
fn failed_root_growth_keeps_cached_root_and_child_parent_link() {
    let mut storage = Cursor::new(vec![0; 32 * SECTOR_SIZE]);
    RedSeaFormatter::format(&mut storage, 32, 0, 0).unwrap();
    let mut image = RedSeaImage::mount(storage, 0).unwrap();
    let root = image.boot().root_clus;
    let child = image.mkdir(b"child").unwrap();
    for name in [b"a", b"b", b"c", b"d"] {
        image.add_file(name, b"data").unwrap();
    }
    let before = image.read_sectors(0, 32).unwrap();
    assert!(image.add_file(b"huge", &[0; 32 * SECTOR_SIZE]).is_err());
    assert_eq!(image.boot().root_clus, root);
    assert_eq!(image.read_sectors(0, 32).unwrap(), before);
    let up = image
        .read_dir(child)
        .unwrap()
        .into_iter()
        .find(|e| e.name == b"..")
        .unwrap();
    assert_eq!(up.clus, root);
    let new_root = image
        .add_file_in_with_parent(root, b"retry", b"ok")
        .unwrap();
    assert_ne!(new_root, root);
    assert_eq!(image.boot().root_clus, new_root);
}

#[test]
fn ordinary_creation_can_extend_a_metadata_only_backing() {
    let mut storage = Cursor::new(Vec::new());
    RedSeaFormatter::format(&mut storage, 32, 0, 0).unwrap();
    let mut image = RedSeaImage::mount(storage, 0).unwrap();
    let root = image.boot().root_clus;
    let (parent, folder) = image.mkdir_in_with_parent(root, b"folder").unwrap();
    assert_eq!(parent, root);
    let parent = image
        .add_file_in_with_parent(folder, b"file", b"data")
        .unwrap();
    assert_eq!(parent, folder);
    assert_eq!(image.open("/folder/file").unwrap(), b"data");
}

#[test]
fn root_growth_extends_a_short_backing_only_after_successful_planning() {
    let mut storage = Cursor::new(Vec::new());
    RedSeaFormatter::format(&mut storage, 32, 0, 0).unwrap();
    let root = {
        let mut image = RedSeaImage::mount(&mut storage, 0).unwrap();
        let root = image.boot().root_clus;
        for name in [b"a", b"b", b"c", b"d", b"e"] {
            image.add_file(name, b"data").unwrap();
        }
        root
    };
    let before = storage.get_ref().clone();
    {
        let mut image = RedSeaImage::mount(&mut storage, 0).unwrap();
        assert!(image.add_file(b"oversize", &[0; 32 * SECTOR_SIZE]).is_err());
        assert_eq!(image.boot().root_clus, root);
    }
    assert_eq!(storage.get_ref(), &before);
    let mut image = RedSeaImage::mount(storage, 0).unwrap();
    let (new_root, child) = image.mkdir_in_with_parent(root, b"child").unwrap();
    assert_ne!(root, new_root);
    assert_eq!(image.stat("/child").unwrap().clus, child);
}

#[test]
fn recursive_copy_still_requires_backing_for_new_allocations() {
    let mut storage = Cursor::new(Vec::new());
    RedSeaFormatter::format(&mut storage, 32, 0, 0).unwrap();
    {
        let mut image = RedSeaImage::mount(&mut storage, 0).unwrap();
        image.mkdir(b"source").unwrap();
    }
    let before = storage.get_ref().clone();
    {
        let mut image = RedSeaImage::mount(&mut storage, 0).unwrap();
        let root = image.boot().root_clus;
        assert!(image.copy_dir_in(root, b"source", root, b"copy").is_err());
    }
    assert_eq!(storage.get_ref(), &before);
}
