#[path = "support/stock_iso.rs"]
mod stock_iso;

use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::process::Command;

use paladin_core::verify::{AllocationMap, space_usage, verify_volume};
use paladin_core::{DIR_ENTRY_SIZE, RedSeaFormatter, RedSeaImage, SECTOR_SIZE};

fn formatted(sectors: usize) -> Cursor<Vec<u8>> {
    let mut disk = Cursor::new(vec![0; sectors * 512]);
    RedSeaFormatter::format(&mut disk, i64::try_from(sectors).unwrap(), 0, 0).unwrap();
    disk
}

#[test]
fn verification_summary_uses_the_correct_singular_and_plural_counts() {
    let mut image = RedSeaImage::mount(formatted(32), 0).unwrap();
    let empty = verify_volume(&mut image);
    assert_eq!(empty.summary(), "0 files, 1 directory, 0 issues");
    image.add_file(b"Note", b"contents").unwrap();
    image.mkdir(b"Child").unwrap();
    let mut report = verify_volume(&mut image);
    assert_eq!(report.summary(), "1 file, 2 directories, 0 issues");
    report.issue_count = 1;
    assert_eq!(report.summary(), "1 file, 2 directories, 1 issue");
}

#[test]
fn manual_verify_explains_an_undetectable_root_and_still_checks_named_children() {
    let mut disk = formatted(32);
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    let child = image.mkdir(b"Child").unwrap();
    image.add_file_in(child, b"Note", b"contents").unwrap();
    assert!(verify_volume(&mut image).ok);
    let root = image.boot().root_clus;
    let mut sector = image.read_sectors(root, 1).unwrap();
    sector[2] = b'X';
    image.write_sectors(root, &sector).unwrap();
    assert!(paladin_core::detect_volumes(&mut disk).unwrap().is_empty());

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("disk.img");
    fs::write(&path, disk.get_ref()).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_paladinfs"))
        .arg("--image")
        .arg(path)
        .args(["--offset", "0", "verify", "--json"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["issue_count"], 1);
    let issue = &report["issues"][0];
    assert_eq!(issue["code"], "directory_self");
    assert_eq!(issue["path"], "/");
    assert_eq!(issue["cluster"], root);
    assert!(issue["message"].as_str().unwrap().contains('X'));
    assert_eq!(report["files_checked"], 1);
    assert_eq!(report["directories_checked"], 2);
}

#[test]
fn space_counts_fragmented_data_runs_and_ignores_bitmap_padding() {
    let mut image = RedSeaImage::mount(formatted(16), 0).unwrap();
    let mut bitmap = image.read_bitmap().unwrap();
    bitmap[0] |= (1 << 2) | (1 << 6);
    bitmap[1] |= 1 << 5;
    image.write_sectors(1, &bitmap).unwrap();
    let usage = space_usage(&mut image).unwrap();
    assert_eq!(usage.free_bytes, 10 * 512);
    assert_eq!(usage.largest_free_extent_bytes, 6 * 512);
    assert_eq!(usage.capacity_bytes, 16 * 512);
}

#[test]
fn allocation_map_uses_absolute_sectors_and_resolves_fragmented_bitmap_pages() {
    let volume_offset = 6144;
    let sectors = 8201;
    let mut disk = Cursor::new(vec![0; volume_offset + sectors * 512]);
    RedSeaFormatter::format(&mut disk, sectors as i64, 88, volume_offset as u64).unwrap();
    let mut image = RedSeaImage::mount(disk, volume_offset as u64).unwrap();
    let data = image.boot().data_area();
    let end = image.boot().volume_end();
    let first = data + 4090..data + 4113;
    let second = data + 4352..data + 4375;
    let free_runs = [first.clone(), second, end - 2..end];
    let mut bitmap = image.read_bitmap().unwrap();
    bitmap.fill(0xff);
    // The last bitmap sector is metadata even on an image with bit zero clear.
    bitmap[0] &= !1;
    for sector in free_runs.iter().cloned().flatten() {
        let index = (sector - (data - 1)) as usize;
        bitmap[index / 8] &= !(1 << (index % 8));
    }
    image.write_sectors(89, &bitmap).unwrap();

    let map = AllocationMap::read(&mut image).unwrap();
    assert_eq!(map.sectors(), 88..88 + sectors as i64);
    assert_eq!(map.largest_free_run(), Some(first.clone()));
    assert_eq!(map.usage(), space_usage(&mut image).unwrap());
    assert_eq!(map.usage().free_bytes, 48 * 512);
    assert_eq!(map.usage().largest_free_extent_bytes, 23 * 512);
    for limit in [1, 3, 256, 9000] {
        let cells = map.regions(-100..i64::MAX, limit);
        assert!(cells.len() <= usize::from(limit));
        assert_eq!(cells[0].sectors.start, 88);
        assert_eq!(cells.last().unwrap().sectors.end, end);
        assert!(
            cells
                .windows(2)
                .all(|pair| pair[0].sectors.end == pair[1].sectors.start)
        );
        for cell in cells {
            let free = cell
                .sectors
                .clone()
                .filter(|s| free_runs.iter().any(|r| r.contains(s)))
                .count() as u64;
            let metadata = cell.sectors.clone().filter(|s| *s < data).count() as u64;
            assert_eq!((cell.free, cell.metadata), (free, metadata));
            assert_eq!(
                cell.allocated + free + metadata,
                (cell.sectors.end - cell.sectors.start) as u64
            );
        }
    }
    assert!(map.regions(0..88, 300).is_empty());
    assert!(map.regions(first, 0).is_empty());
    bitmap.fill(0xff);
    image.write_sectors(89, &bitmap).unwrap();
    let full = AllocationMap::read(&mut image).unwrap();
    assert_eq!(full.largest_free_run(), None);
    assert_eq!(full.usage().free_bytes, 0);
}

#[test]
fn respects_the_end_marker_before_an_unused_directory_tail() {
    let mut disk = formatted(256);
    let raw = disk.get_mut();
    let root = 2 * 512;
    raw[root + 48..root + 56].copy_from_slice(&(130_i64 * 512).to_le_bytes());
    // Bit 1 covers the root; reserve 130 sectors for its extended body.
    for index in 1..=130 {
        raw[512 + index / 8] |= 1 << (index % 8);
    }
    // The real end marker is in the first sector. Old bytes farther on must
    // not be interpreted as a second set of directory records.
    raw[root + 64 * 512..root + 65 * 512].fill(0xff);
    let mut image = RedSeaImage::mount(disk, 0).unwrap();
    let report = verify_volume(&mut image);
    assert!(report.ok, "{report:?}");
    assert_eq!(report.files_checked, 0);
    assert_eq!(report.unreferenced_allocated_bytes, Some(0));
}

#[test]
fn reports_overlap_bitmap_disagreements_and_cycles_with_paths() {
    let mut image = RedSeaImage::mount(formatted(128), 0).unwrap();
    let dir = image.mkdir(b"sub").unwrap();
    image.add_file_in(dir, b"A", b"hello").unwrap();
    image.add_file_in(dir, b"B", b"bye").unwrap();
    image.add_file_in(dir, b"loop", b"x").unwrap();
    image.add_file(b"empty", b"").unwrap();
    image.add_file(b"gone", b"y").unwrap();
    image.delete(b"gone").unwrap();
    let clean = verify_volume(&mut image);
    assert!(clean.ok, "{clean:?}");
    assert_eq!(clean.unreferenced_allocated_bytes, Some(512));
    let mut records = image.read_sectors(dir, 1).unwrap();
    // Native '..' can name the previous location of the parent directory.
    records[64 + 40..64 + 48].copy_from_slice(&(dir + 20).to_le_bytes());
    image.write_sectors(dir, &records).unwrap();
    assert!(verify_volume(&mut image).ok);

    let a = image.stat("/sub/A").unwrap().clus;
    records[3 * 64 + 40..3 * 64 + 48].copy_from_slice(&a.to_le_bytes());
    records[4 * 64] |= 0x10; // loop becomes a DIR referring to itself.
    records[4 * 64 + 40..4 * 64 + 48].copy_from_slice(&dir.to_le_bytes());
    image.write_sectors(dir, &records).unwrap();
    let mut bitmap = image.read_bitmap().unwrap();
    let index = usize::try_from(a - (image.boot().data_area() - 1)).unwrap();
    bitmap[index / 8] &= !(1 << (index % 8));
    image.write_sectors(1, &bitmap).unwrap();
    let report = verify_volume(&mut image);
    assert!(!report.ok);
    for (code, path) in [
        ("repeated_directory", Some("/sub/loop")),
        ("directory_size_mismatch", Some("/sub/loop")),
        ("overlapping_extents", Some("/sub/B")),
        ("live_marked_free", Some("/sub/A")),
    ] {
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.code == code && i.path.as_deref() == path),
            "{report:?}"
        );
    }
}

#[test]
fn cli_emits_json_and_failing_status_for_a_damaged_image() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("disk.img");
    let mut disk = formatted(64).into_inner();
    disk[512] |= 4; // cluster 3 now has no live owner
    disk[512] &= !1; // the reserved bitmap sector is marked free
    fs::write(&path, &disk).unwrap();
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_paladinfs"))
            .arg("--image")
            .arg(&path)
            .args(args)
            .output()
            .unwrap()
    };
    let verify = cli(&["verify", "--json"]);
    assert!(!verify.status.success());
    let report: serde_json::Value = serde_json::from_slice(&verify.stdout).unwrap();
    assert_eq!(report["issues"][0]["code"], "reserved_marked_free");
    assert_eq!(report["unreferenced_allocated_bytes"], 512);
    let space = cli(&["space", "--json"]);
    assert!(space.status.success());
    let space: serde_json::Value = serde_json::from_slice(&space.stdout).unwrap();
    assert_eq!(space["free_bytes"], 60 * 512);
    assert_eq!(space["largest_free_extent_bytes"], 60 * 512);
    assert_eq!(fs::read(&path).unwrap(), disk);
}

#[test]
fn cli_reports_duplicate_live_names_but_allows_reuse_after_deletion() {
    let mut disk = formatted(64);
    let name = b"part\xff";
    let dir = {
        let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
        let dir = image.mkdir(b"sub").unwrap();
        image.add_file_in(dir, name, b"old").unwrap();
        image.delete_in(dir, name).unwrap();
        let child = image.mkdir_in(dir, name).unwrap();
        image.add_file_in(child, name, b"child").unwrap();
        image
            .add_file_in(dir, b"Part\xff", b"case variant")
            .unwrap();
        image
            .add_file_in(dir, b"part\xfe", b"byte variant")
            .unwrap();
        let matching: Vec<_> = image
            .read_dir(dir)
            .unwrap()
            .into_iter()
            .filter(|entry| entry.name == name)
            .map(|entry| entry.attr.is_deleted())
            .collect();
        assert_eq!(matching, [true, false]);
        dir
    };
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("disk.img");
    let (status, clean) = verify_cli(&path, disk.get_ref());
    assert!(status.success(), "{clean}");
    assert_eq!(clean["issue_count"], 0);

    // Give the case variant the exact name of its live directory sibling.
    // Their extents and the earlier tombstone are untouched.
    let start = usize::try_from(dir).unwrap() * 512;
    let (slots, _) = disk.get_mut()[start..start + 512].as_chunks_mut::<DIR_ENTRY_SIZE>();
    let record = slots
        .iter_mut()
        .find(|slot| &slot[2..8] == b"Part\xff\0")
        .unwrap();
    record[2] = b'p';
    let (status, report) = verify_cli(&path, disk.get_ref());
    assert!(!status.success(), "{report}");
    assert_eq!(report["issue_count"], 1);
    let issue = &report["issues"][0];
    assert_eq!(issue["code"], "duplicate_name");
    assert_eq!(issue["path"], "/sub/part�");
    assert_eq!(issue["path_bytes"], serde_json::json!(b"/sub/part\xff"));
    assert_eq!(issue["cluster"], dir);
    assert!(
        issue["message"].as_str().unwrap().contains("slots 3 and 4"),
        "{issue}"
    );
    assert_eq!(report["files_checked"], 3);
    assert_eq!(report["directories_checked"], 3);
    assert_eq!(
        report["unreferenced_allocated_bytes"],
        clean["unreferenced_allocated_bytes"]
    );
}

fn verify_cli(path: &Path, bytes: &[u8]) -> (std::process::ExitStatus, serde_json::Value) {
    fs::write(path, bytes).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_paladinfs"))
        .arg("--image")
        .arg(path)
        .args(["verify", "--json"])
        .output()
        .unwrap();
    let report = serde_json::from_slice(&output.stdout).unwrap();
    (output.status, report)
}

#[test]
fn cli_reports_parent_and_self_sizes_and_checks_the_whole_directory() {
    let mut disk = formatted(64);
    let (parent, child) = {
        let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
        let parent = image.mkdir(b"parent").unwrap();
        let mut child = image.mkdir_in(parent, b"child").unwrap();
        for letter in b'A'..=b'G' {
            child = image
                .add_file_in_with_parent(child, &[letter], b"file")
                .unwrap();
        }
        (parent, child)
    };
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("disk.img");
    let (status, clean) = verify_cli(&path, disk.get_ref());
    assert!(status.success(), "{clean}");
    assert_eq!(clean["issue_count"], 0);

    // Slot 2 is the parent's live child entry. The child's self-record still
    // covers two sectors, including the final file in the second sector.
    let size_offset =
        usize::try_from(parent).unwrap() * 512 + 2 * paladin_core::DIR_ENTRY_SIZE + 48;
    let size_field = size_offset..size_offset + 8;
    assert_eq!(disk.get_ref()[size_field.clone()], 1024_i64.to_le_bytes());
    for parent_size in [512_i64, -1, 1536] {
        disk.get_mut()[size_field.clone()].copy_from_slice(&parent_size.to_le_bytes());
        let (status, report) = verify_cli(&path, disk.get_ref());
        assert!(!status.success(), "{report}");
        assert_eq!(report["issue_count"], 1, "{report}");
        let issue = &report["issues"][0];
        assert_eq!(issue["code"], "directory_size_mismatch");
        assert_eq!(issue["path"], "/parent/child");
        assert_eq!(issue["path_bytes"], serde_json::json!(b"/parent/child"));
        assert_eq!(issue["cluster"], child);
        assert_eq!(
            issue["message"],
            format!("Parent entry size {parent_size} bytes, self-record size 1024 bytes")
        );
        assert_eq!(report["files_checked"], 7);
        assert_eq!(report["unreferenced_allocated_bytes"], 0);
    }
}

#[test]
fn checks_native_kernel_pointer_and_skips_unrelated_volumes() {
    let Some(source) = stock_iso::path(false) else {
        return;
    };
    let mut disc = fs::read(source).unwrap();
    let mut image = RedSeaImage::mount(Cursor::new(&disc), 45056).unwrap();
    let original = verify_volume(&mut image);
    assert!(original.boot_checked && original.ok, "{original:?}");
    let marker = b"TempleOS requires a 64-bit capable processor.\n\r\0";
    let table = disc[21 * 2048..22 * 2048]
        .windows(marker.len())
        .position(|s| s == marker)
        .unwrap()
        + 21 * 2048
        + marker.len();
    disc[table] ^= 1;
    let mut image = RedSeaImage::mount(Cursor::new(&disc), 45056).unwrap();
    let corrupt = verify_volume(&mut image);
    assert!(
        corrupt
            .issues
            .iter()
            .any(|i| i.code == "boot_record" && i.message.contains("no longer points"))
    );
    let mut raw = RedSeaImage::mount(Cursor::new(&disc[45056..]), 0).unwrap();
    let plain = verify_volume(&mut raw);
    assert!(!plain.boot_checked && plain.ok);
}

#[test]
fn verify_requires_an_end_marker_within_the_declared_directory_capacity() {
    let mut disk = formatted(64);
    let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
    let mut dir = image.mkdir(b"full").unwrap();
    // Thirteen children leave the last slot of the second sector for the end marker.
    for index in 0..13 {
        dir = image
            .add_file_in_with_parent(dir, format!("file{index}").as_bytes(), b"x")
            .unwrap();
    }
    assert_eq!(image.stat("/full").unwrap().size, 1024);
    assert!(verify_volume(&mut image).ok);

    let mut tail = image.read_sectors(dir + 1, 1).unwrap();
    let last = &mut tail[SECTOR_SIZE - DIR_ENTRY_SIZE..];
    assert_eq!(last, &[0; DIR_ENTRY_SIZE]);
    // An otherwise valid native empty file now occupies the last slot.
    last[2..6].copy_from_slice(b"tail");
    image.write_sectors(dir + 1, &tail).unwrap();
    assert_eq!(image.stat("/full/tail").unwrap().size, 0);

    let temp = tempfile::tempdir().unwrap();
    let (status, report) = verify_cli(&temp.path().join("full.img"), disk.get_ref());
    assert!(!status.success(), "{report}");
    assert_eq!(report["issue_count"], 1, "{report}");
    let issue = &report["issues"][0];
    assert_eq!(issue["code"], "missing_directory_terminator");
    assert_eq!(issue["path"], "/full");
    assert_eq!(issue["path_bytes"], serde_json::json!(b"/full"));
    assert_eq!(issue["cluster"], dir);
    assert_eq!(report["files_checked"], 14);
    assert_eq!(report["unreferenced_allocated_bytes"], 0);
}

#[test]
fn verify_requires_a_live_parent_in_subdirectory_slot_one_only() {
    let mut image = RedSeaImage::mount(formatted(32), 0).unwrap();
    let dir = image.mkdir(b"sub").unwrap();
    image.add_file_in(dir, b"child", b"x").unwrap();

    // A legacy root can have an ordinary child in slot one. A native
    // subdirectory's live parent record can point to an old cluster.
    let root = image.boot().root_clus;
    let mut root_sector = image.read_sectors(root, 1).unwrap();
    root_sector.copy_within(2 * DIR_ENTRY_SIZE..3 * DIR_ENTRY_SIZE, DIR_ENTRY_SIZE);
    root_sector[2 * DIR_ENTRY_SIZE..3 * DIR_ENTRY_SIZE].fill(0);
    image.write_sectors(root, &root_sector).unwrap();
    let mut original = image.read_sectors(dir, 1).unwrap();
    original[DIR_ENTRY_SIZE + 40..DIR_ENTRY_SIZE + 48].copy_from_slice(&(dir + 5).to_le_bytes());
    image.write_sectors(dir, &original).unwrap();
    assert!(verify_volume(&mut image).ok);

    for case in ["missing", "deleted", "file", "wrong slot"] {
        let mut sector = original.clone();
        let up = &mut sector[DIR_ENTRY_SIZE..2 * DIR_ENTRY_SIZE];
        match case {
            "missing" => up.fill(0),
            "deleted" => up[..2].copy_from_slice(
                &(paladin_core::attr::raw::DIR | paladin_core::attr::raw::DELETED).to_le_bytes(),
            ),
            "file" => up[..2].fill(0),
            "wrong slot" => sector[DIR_ENTRY_SIZE..3 * DIR_ENTRY_SIZE].rotate_left(DIR_ENTRY_SIZE),
            _ => unreachable!(),
        }
        image.write_sectors(dir, &sector).unwrap();
        let report = verify_volume(&mut image);
        assert!(!report.ok, "{case}: {report:?}");
        assert_eq!(report.issue_count, 1, "{case}: {report:?}");
        let issue = &report.issues[0];
        assert_eq!(issue.code, "invalid_directory_parent");
        assert_eq!(issue.path.as_deref(), Some("/sub"));
        assert_eq!(issue.path_bytes.as_deref(), Some(b"/sub".as_slice()));
        assert_eq!(issue.cluster, Some(dir));
        assert!(issue.message.contains("slot 1"));
        assert_eq!(report.files_checked, u64::from(case != "missing"));
    }
}

#[test]
fn verify_reports_invalid_directory_capacity_and_checks_readable_records() {
    let temp = tempfile::tempdir().unwrap();
    let image_path = temp.path().join("capacity.img");
    for path in ["/", "/sub"] {
        let mut disk = formatted(32);
        let (root, dir) = {
            let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
            let root = image.boot().root_clus;
            let dir = if path == "/" {
                root
            } else {
                image.mkdir(b"sub").unwrap()
            };
            image.add_file_in(dir, b"note", b"payload").unwrap();
            (root, dir)
        };
        for size in [256_i64, 0] {
            let mut bytes = disk.get_ref().clone();
            let size_field = usize::try_from(dir).unwrap() * SECTOR_SIZE + 48;
            bytes[size_field..size_field + 8].copy_from_slice(&size.to_le_bytes());
            if dir != root {
                // Keep the parent's copy in agreement with the self-record.
                let parent_field =
                    usize::try_from(root).unwrap() * SECTOR_SIZE + 2 * DIR_ENTRY_SIZE + 48;
                bytes[parent_field..parent_field + 8].copy_from_slice(&size.to_le_bytes());
            }
            let (status, report) = verify_cli(&image_path, &bytes);
            assert!(!status.success(), "{path} ({size} bytes): {report}");
            let issue = report["issues"]
                .as_array()
                .unwrap()
                .iter()
                .find(|issue| issue["code"] == "invalid_directory_capacity")
                .unwrap();
            assert_eq!(issue["path"], path);
            assert_eq!(issue["path_bytes"], serde_json::json!(path.as_bytes()));
            assert_eq!(issue["cluster"], dir);
            let message = issue["message"].as_str().unwrap();
            assert!(message.contains(&format!("{size} bytes")), "{message}");
            assert!(message.contains("512"), "{message}");
            let text = Command::new(env!("CARGO_BIN_EXE_paladinfs"))
                .arg("--image")
                .arg(&image_path)
                .arg("verify")
                .output()
                .unwrap();
            assert!(!text.status.success());
            let listing = String::from_utf8(text.stdout).unwrap();
            assert!(listing.contains(&format!("invalid_directory_capacity: {path}: {message}")));
            assert!(message.contains(&format!("sector {dir}")), "{message}");
            if size == 256 {
                // The self-record, parent, file and terminator all fit in the reported capacity.
                assert_eq!(report["issue_count"], 1, "{report}");
                assert_eq!(report["files_checked"], 1);
                let mut image = RedSeaImage::mount(Cursor::new(&bytes), 0).unwrap();
                let note = if path == "/" { "/note" } else { "/sub/note" };
                assert_eq!(image.stat(note).unwrap().size, 7);
            }
        }
    }
}
