use std::io::{Cursor, Read, Seek};

use paladin_core::{DIR_ENTRY_SIZE, DirEntry, RedSeaFormatter, RedSeaImage, SECTOR_SIZE};

mod support;
use support::TornWrite;

type Image = RedSeaImage<Cursor<Vec<u8>>>;

fn fresh(sectors: usize) -> Image {
    let mut disk = Cursor::new(vec![0; sectors * SECTOR_SIZE]);
    RedSeaFormatter::format(&mut disk, sectors.try_into().unwrap(), 0, 0).unwrap();
    RedSeaImage::mount(disk, 0).unwrap()
}

fn snapshot<R: Read + Seek>(image: &mut RedSeaImage<R>) -> Vec<u8> {
    image
        .read_sectors(0, image.boot().sects.try_into().unwrap())
        .unwrap()
}

fn point_at(image: &mut Image, parent: i64, name: &[u8], target: i64) {
    let mut bytes = image.read_sectors(parent, 1).unwrap();
    let (slots, _) = bytes.as_chunks_mut::<DIR_ENTRY_SIZE>();
    let slot = slots
        .iter_mut()
        .skip(1)
        .find(|slot| DirEntry::parse(slot.as_slice()).unwrap().name == name)
        .unwrap();
    slot[40..48].copy_from_slice(&target.to_le_bytes());
    image.write_sectors(parent, &bytes).unwrap();
}

#[test]
fn cycles_and_aliases_inside_or_outside_the_target_leave_every_byte_intact() {
    let mut img = fresh(64);
    let root = img.boot().root_clus;
    let tree = img.mkdir(b"tree").unwrap();
    let other = img.mkdir(b"other").unwrap();
    img.add_file_in(tree, b"first", b"deleted early by the old traversal")
        .unwrap();
    let inner = img.mkdir_in(tree, b"inner").unwrap();
    img.add_file_in(inner, b"payload", b"shared contents")
        .unwrap();
    img.mkdir_in(tree, b"second").unwrap();
    img.mkdir_in(inner, b"link").unwrap();
    img.mkdir_in(other, b"link").unwrap();
    let normal = snapshot(&mut img);
    // link parent, name, replacement cluster, deletion parent, deletion name
    for (parent, name, target, delete_parent, delete_name) in [
        (inner, b"link".as_slice(), tree, root, b"tree".as_slice()),
        (inner, b"link", root, root, b"tree"),
        (tree, b"second", inner, root, b"tree"),
        (other, b"link", inner, root, b"tree"),
        (other, b"link", tree, root, b"tree"),
        // The delete target itself has one incoming record, but its parent is shared.
        (other, b"link", tree, tree, b"inner"),
    ] {
        let mut img = RedSeaImage::mount(Cursor::new(normal.clone()), 0).unwrap();
        point_at(&mut img, parent, name, target);
        let before = snapshot(&mut img);
        let rev = img.revision();
        let err = img
            .rmdir_recursive_in(delete_parent, delete_name)
            .unwrap_err();
        assert!(err.to_string().contains("link"), "{err}");
        assert_eq!(img.revision(), rev);
        assert_eq!(snapshot(&mut img), before);
        assert_eq!(img.open("/tree/inner/payload").unwrap(), b"shared contents");
    }
}

#[test]
fn unrelated_aliases_stale_parent_links_and_old_tombstones_allow_deletion() {
    let mut img = fresh(64);
    let tree = img.mkdir(b"tree").unwrap();
    let other = img.mkdir(b"other").unwrap();
    let kept = img.mkdir_in(other, b"kept").unwrap();
    img.add_file_in(kept, b"payload", b"preserve").unwrap();
    img.mkdir_in(other, b"alias").unwrap();
    img.mkdir_in(other, b"old").unwrap();
    img.rmdir_in(other, b"old").unwrap();
    // Fill more than one sector and keep the live tree cluster after growth.
    let mut current = tree;
    for i in 0..9 {
        current = img
            .add_file_in_with_parent(current, format!("file{i}").as_bytes(), b"x")
            .unwrap();
    }
    point_at(&mut img, other, b"alias", kept);
    point_at(&mut img, other, b"old", current);
    point_at(&mut img, current, b"..", kept);
    let bitmap = img.read_bitmap().unwrap();
    img.rmdir_recursive(b"tree").unwrap();
    assert!(img.stat("/tree").is_err());
    let records = img.read_dir(current).unwrap();
    assert_eq!(records.len(), 10);
    assert!(!records[0].attr.is_deleted());
    assert!(records[1..].iter().all(|entry| entry.attr.is_deleted()));
    assert_eq!(img.read_bitmap().unwrap(), bitmap);
    assert_eq!(img.open("/other/alias/payload").unwrap(), b"preserve");
}

#[test]
fn recursive_delete_rolls_back_each_failed_sector_write_and_allows_retry() {
    let mut img = fresh(32);
    let tree = img.mkdir(b"tree").unwrap();
    let inner = img.mkdir_in(tree, b"inner").unwrap();
    img.add_file_in(inner, b"leaf", b"keep").unwrap();
    let before = snapshot(&mut img);
    let mut counting = TornWrite::new(&before, usize::MAX);
    RedSeaImage::mount(&mut counting, 0)
        .unwrap()
        .rmdir_recursive(b"tree")
        .unwrap();
    assert!(counting.calls() >= 3);
    for i in 0..counting.calls() {
        let mut img = RedSeaImage::mount(TornWrite::new(&before, i), 0).unwrap();
        assert!(img.rmdir_recursive(b"tree").is_err());
        assert_eq!(snapshot(&mut img), before);
        img.rmdir_recursive(b"tree").unwrap();
        assert!(img.stat("/tree").is_err());
    }
}

#[test]
fn deletes_a_deep_directory_chain_on_a_small_thread_stack() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            const DEPTH: i64 = 2048;
            let mut img = fresh(2056);
            let top = img.mkdir(b"dir").unwrap();
            img.mkdir_in(top, b"dir").unwrap();
            let mut body = img.read_sectors(top, 1).unwrap();
            let mut bitmap = img.read_bitmap().unwrap();
            let bitmap_base = img.boot().drv_offset + img.boot().bitmap_sects;
            // Extend this two-level fixture directly to avoid the allocator's
            // full ownership scan for each mkdir during setup.
            for dir in top..top + DEPTH {
                body[40..48].copy_from_slice(&dir.to_le_bytes());
                body[DIR_ENTRY_SIZE + 40..DIR_ENTRY_SIZE + 48]
                    .copy_from_slice(&(dir - 1).to_le_bytes());
                body[2 * DIR_ENTRY_SIZE + 40..2 * DIR_ENTRY_SIZE + 48]
                    .copy_from_slice(&(dir + 1).to_le_bytes());
                if dir == top + DEPTH - 1 {
                    body[2 * DIR_ENTRY_SIZE..].fill(0);
                }
                img.write_sectors(dir, &body).unwrap();
                let bit = usize::try_from(dir - bitmap_base).unwrap();
                bitmap[bit / 8] |= 1 << (bit % 8);
            }
            img.write_sectors(img.boot().drv_offset + 1, &bitmap)
                .unwrap();
            img.rmdir_recursive(b"dir").unwrap();
            assert!(img.stat("/dir").is_err());
            assert!(img.read_dir(top + DEPTH - 2).unwrap()[1].attr.is_deleted());
        })
        .unwrap()
        .join()
        .unwrap();
}
