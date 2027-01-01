//! Check allocation and boot references when growing an optical RedSea volume.

#[path = "support/stock_iso.rs"]
mod stock_iso;

use std::fs::{self, File, OpenOptions};
use std::io::Cursor;
use std::path::Path;
use std::process::Command;

use paladin_core::iso::{
    BootRecipe, VOLUME_BYTE_OFFSET, create_bootable_iso, create_bootable_iso_with_capacity,
};
use paladin_core::{
    RedSeaError, RedSeaFormatter, RedSeaImage, open_image_for_edit, open_image_for_stable_read,
};

const MIB: usize = 1024 * 1024;
const BLOCK: usize = 2048;
const BOOT_OFFSET: usize = 22 * BLOCK;
const LOADER_MARKER: &[u8] = b"TempleOS requires a 64-bit capable processor.\n\r\0";

// A concurrent fork can keep the editor's lock alive until exec on Unix.
// Coordinate only the two CLI launch sites and the lock handoff below.
#[cfg(unix)]
static CLI_CALLS: std::sync::RwLock<()> = std::sync::RwLock::new(());

fn cli(path: &Path, args: &[&str]) -> std::process::Output {
    #[cfg(unix)]
    let _guard = CLI_CALLS.read().unwrap();
    Command::new(env!("CARGO_BIN_EXE_paladinfs"))
        .arg("--image")
        .arg(path)
        .args(args)
        .output()
        .unwrap()
}

fn both_u32(field: &mut [u8], value: u32) {
    field[..4].copy_from_slice(&value.to_le_bytes());
    field[4..8].copy_from_slice(&value.to_be_bytes());
}

// A small native-layout stand-in for tests on machines without the distribution.
// QEMU and the full-tree oracle use the actual TempleOS loader and kernel.
fn write_template(path: &Path) {
    let mut bytes = vec![0; BOOT_OFFSET + MIB];
    let mut disk = Cursor::new(bytes.as_mut_slice());
    RedSeaFormatter::format(&mut disk, 2048, 88, VOLUME_BYTE_OFFSET).unwrap();
    let mut image = RedSeaImage::mount(disk, VOLUME_BYTE_OFFSET).unwrap();
    let dir = image.mkdir(b"0000Boot").unwrap();
    image
        .add_file_in(dir, b"0000Kernel.BIN.C", &[0x42; BLOCK])
        .unwrap();
    image.add_file_in(dir, b"EMPTY.TXT", &[]).unwrap();
    let empty_cluster = usize::try_from(image.stat("/0000Boot/EMPTY.TXT").unwrap().clus).unwrap();
    let bitmap_base = usize::try_from(image.boot().drv_offset + image.boot().bitmap_sects).unwrap();
    image.add_file(b"old.txt", b"previous").unwrap();
    image.delete(b"old.txt").unwrap();
    let root = u32::try_from(image.boot().root_clus).unwrap();
    let kernel = u32::try_from(image.stat("/0000Boot/0000Kernel.BIN.C").unwrap().clus).unwrap();
    // Native RedSeaFileWrite uses INVALID_CLUS (-1) for an empty file.
    // Convert the allocated Paladin empty file to the native representation.
    let name = b"EMPTY.TXT\0";
    let entry = bytes.windows(name.len()).position(|w| w == name).unwrap() - 2;
    bytes[entry + 40..entry + 48].copy_from_slice(&(-1i64).to_le_bytes());
    let bit = empty_cluster - bitmap_base;
    bytes[BOOT_OFFSET + 512 + bit / 8] &= !(1 << (bit % 8));
    let disc_blocks = u32::try_from(bytes.len() / BLOCK).unwrap();
    for (lba, kind) in [(16, 1), (17, 0), (18, 2), (19, 255)] {
        let d = &mut bytes[lba * BLOCK..(lba + 1) * BLOCK];
        d[0] = kind;
        d[1..7].copy_from_slice(b"CD001\x01");
        if kind == 1 || kind == 2 {
            both_u32(&mut d[80..88], disc_blocks);
            d[128..132].copy_from_slice(&[0, 8, 8, 0]);
            both_u32(&mut d[152..160], root);
            d[314..330].copy_from_slice(b"TempleOS RedSea\0");
        }
    }
    let boot = &mut bytes[17 * BLOCK..18 * BLOCK];
    boot[7..30].copy_from_slice(b"EL TORITO SPECIFICATION");
    boot[71..75].copy_from_slice(&20u32.to_le_bytes());
    let catalog = &mut bytes[20 * BLOCK..21 * BLOCK];
    catalog[0] = 1;
    catalog[28..30].copy_from_slice(&0u16.wrapping_sub(0xaa56).to_le_bytes());
    catalog[30..33].copy_from_slice(&[0x55, 0xaa, 0x88]);
    catalog[38..40].copy_from_slice(&4u16.to_le_bytes());
    catalog[40..44].copy_from_slice(&21u32.to_le_bytes());
    let loader = &mut bytes[21 * BLOCK..22 * BLOCK];
    loader[..LOADER_MARKER.len()].copy_from_slice(LOADER_MARKER);
    let table = &mut loader[LOADER_MARKER.len()..];
    table[..4].copy_from_slice(&(kernel / 4).to_le_bytes());
    let shift = u16::try_from(kernel % 4).unwrap();
    table[4..6].copy_from_slice(&(1 + u16::from(shift != 0)).to_le_bytes());
    table[6..8].copy_from_slice(&shift.to_le_bytes());
    // The source ends midway through its bitmap. These out-of-volume bits
    // must become free when they first fall inside a larger volume.
    bytes[BOOT_OFFSET + 512 + 255] |= 0x80;
    bytes[BOOT_OFFSET + 512 + 256..BOOT_OFFSET + 1024].fill(0xff);
    fs::write(path, bytes).unwrap();
}

fn writable(path: &Path) -> RedSeaImage<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    RedSeaImage::mount(file, VOLUME_BYTE_OFFSET).unwrap()
}

#[test]
fn boot_status_checks_only_the_selected_volume_and_validates_the_catalog() {
    use paladin_core::verify::{BootStatus, boot_status};
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("disc.img");
    write_template(&path);
    let mut bytes = Cursor::new(fs::read(&path).unwrap());
    // Place an independent data volume in the unused ISO system area.
    RedSeaFormatter::format(&mut bytes, 16, 0, 0).unwrap();
    let mut data = RedSeaImage::mount(&mut bytes, 0).unwrap();
    assert_eq!(boot_status(&mut data).unwrap(), BootStatus::NoLoader);
    let mut optical = RedSeaImage::mount(&mut bytes, VOLUME_BYTE_OFFSET).unwrap();
    assert_eq!(boot_status(&mut optical).unwrap(), BootStatus::BootableIso);

    bytes.get_mut()[20 * BLOCK + 28] ^= 1;
    let mut damaged = RedSeaImage::mount(&mut bytes, VOLUME_BYTE_OFFSET).unwrap();
    assert!(
        matches!(boot_status(&mut damaged).unwrap(), BootStatus::Invalid(reason) if reason.contains("catalog"))
    );

    let blank = tmp.path().join("data.iso");
    paladin_core::iso::create_data_iso(&blank, 1).unwrap();
    assert_eq!(
        boot_status(&mut writable(&blank)).unwrap(),
        BootStatus::NoLoader
    );
}

#[test]
fn unfamiliar_iso_loader_cannot_confirm_a_kernel_reference() {
    use paladin_core::verify::{BootStatus, boot_status};

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("disc.iso");
    write_template(&path);
    let mut disc = fs::read(&path).unwrap();
    let table = 21 * BLOCK + LOADER_MARKER.len();
    disc[table..table + 4].fill(0);
    fs::write(&path, &disc).unwrap();
    assert!(matches!(
        boot_status(&mut writable(&path)).unwrap(),
        BootStatus::Invalid(_)
    ));

    // Without BootDVD's marker the table position is unknown. Finding
    // a live kernel alone cannot establish that the loader points to it.
    disc[21 * BLOCK] ^= 1;
    fs::write(&path, &disc).unwrap();
    assert_eq!(
        boot_status(&mut writable(&path)).unwrap(),
        BootStatus::Unrecognized
    );
    for command in ["info", "volumes"] {
        let output = cli(&path, &[command, "--json"]);
        assert!(output.status.success());
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let row = if command == "info" { &json } else { &json[0] };
        assert_eq!(row["boot_status"], "unknown");
        assert_eq!(row["boot_detail"], BootStatus::Unrecognized.detail());
    }
    let copy = tmp.path().join("copy.iso");
    create_bootable_iso(&path, &copy).unwrap();
    assert_eq!(fs::read(copy).unwrap(), disc);
}

#[test]
fn info_and_volumes_agree_on_bootability_even_with_a_damaged_catalog() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("disc.img");
    write_template(&path);
    let run = |args: &[&str]| {
        let output = cli(&path, args);
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let json = |args: &[&str]| serde_json::from_str::<serde_json::Value>(&run(args)).unwrap();
    let row = |offset: u64, info: &serde_json::Value| {
        serde_json::json!({
            "offset": offset, "size": info["size_bytes"],
            "boot_status": info["boot_status"], "boot_detail": info["boot_detail"],
        })
    };
    assert!(run(&["info"]).contains("boot_status   = Bootable"));
    let detected = json(&["info", "--json"]);
    assert_eq!(detected["boot_status"], "bootable");
    assert!(detected["boot_detail"].as_str().unwrap().contains("ISO"));

    // The same image can contain a data volume outside the ISO boot path.
    let mut disc = Cursor::new(fs::read(&path).unwrap());
    RedSeaFormatter::format(&mut disc, 16, 0, 0).unwrap();
    fs::write(&path, disc.get_ref()).unwrap();
    let data = json(&["--offset", "0", "info", "--json"]);
    assert_eq!(data["boot_status"], "not_bootable");
    let optical = ["--offset", "0xB000", "info", "--json"];
    assert_eq!(json(&optical), detected);
    assert_eq!(
        json(&["volumes", "--json"]),
        serde_json::json!([row(0, &data), row(VOLUME_BYTE_OFFSET, &detected)])
    );
    let listing = run(&["volumes"]);
    let mut lines = listing.lines().skip(1);
    assert!(lines.next().unwrap().ends_with("Not bootable"));
    assert!(lines.next().unwrap().ends_with("Bootable"));
    assert_eq!(lines.next(), None);

    disc.get_mut()[20 * BLOCK + 28] ^= 1;
    fs::write(&path, disc.get_ref()).unwrap();
    let damaged = json(&optical);
    assert_eq!(damaged["boot_status"], "not_bootable");
    assert!(damaged["boot_detail"].as_str().unwrap().contains("catalog"));
    assert_eq!(damaged["unique_id"], detected["unique_id"]);
    assert!(run(&["--offset", "0xB000", "info"]).contains("boot_status   = Not bootable"));
    assert_eq!(
        json(&["volumes", "--json"]),
        serde_json::json!([row(0, &data), row(VOLUME_BYTE_OFFSET, &damaged)])
    );
}

#[test]
fn loader_extent_must_avoid_the_catalog_and_volume_descriptors() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source.iso");
    let output = temp.path().join("copy.iso");
    write_template(&source);
    let mut disc = fs::read(&source).unwrap();
    // An alternate catalog location leaves a free block immediately before it.
    let catalog_lba = 12u32;
    let catalog = catalog_lba as usize * BLOCK;
    disc.copy_within(20 * BLOCK..21 * BLOCK, catalog);
    disc[17 * BLOCK + 71..17 * BLOCK + 75].copy_from_slice(&catalog_lba.to_le_bytes());
    for (start, sectors) in [(12u32, 1u16), (11, 5), (15, 5), (16, 1), (19, 1)] {
        disc[catalog + 38..catalog + 40].copy_from_slice(&sectors.to_le_bytes());
        disc[catalog + 40..catalog + 44].copy_from_slice(&start.to_le_bytes());
        fs::write(&source, &disc).unwrap();
        let report = paladin_core::verify::verify_volume(&mut writable(&source));
        assert!(!report.ok && report.boot_checked);
        assert!(
            report.issues.iter().any(|issue| issue.code == "boot_record"
                && issue.message.contains("boot loader overlaps")),
            "loader block {start}, {sectors} sectors: {:?}",
            report.issues
        );
        let error = create_bootable_iso(&source, &output).unwrap_err();
        assert!(
            error.to_string().contains("boot loader overlaps"),
            "{error}"
        );
        assert!(!output.exists());
    }
    disc[catalog + 38..catalog + 40].copy_from_slice(&4u16.to_le_bytes());
    disc[catalog + 40..catalog + 44].copy_from_slice(&21u32.to_le_bytes());
    fs::write(&source, &disc).unwrap();
    assert!(paladin_core::verify::verify_volume(&mut writable(&source)).ok);
    create_bootable_iso(&source, &output).unwrap();
    assert_eq!(fs::read(output).unwrap(), disc);
}

#[test]
fn verify_checks_the_redsea_end_against_the_supplementary_descriptor() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("bootable.iso");
    write_template(&path);
    let mut disc = fs::read(&path).unwrap();
    let redsea_end = disc.len();
    let required_blocks = u32::try_from(redsea_end / BLOCK).unwrap();
    // Give the primary descriptor and the physical file an extra optical block.
    // The supplementary descriptor still exactly covers the RedSea volume.
    disc.resize(redsea_end + BLOCK, 0);
    both_u32(
        &mut disc[16 * BLOCK + 80..16 * BLOCK + 88],
        required_blocks + 1,
    );
    let verify = |disc: &[u8]| {
        fs::write(&path, disc).unwrap();
        let output = cli(&path, &["verify", "--json"]);
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        (output.status, report)
    };
    let (status, clean) = verify(&disc);
    assert!(status.success(), "{clean}");
    assert_eq!(clean["boot_checked"], true);
    assert_eq!(clean["issue_count"], 0);

    // An inconsistent big-endian length or a 1024-byte logical block makes
    // the supplementary descriptor's declared extent unusable.
    for (field, encoding) in [
        (84, (required_blocks - 1).to_be_bytes()),
        (128, [0, 4, 4, 0]),
    ] {
        let mut malformed = disc.clone();
        let offset = 18 * BLOCK + field;
        malformed[offset..offset + 4].copy_from_slice(&encoding);
        let (status, report) = verify(&malformed);
        assert!(!status.success(), "{report}");
        assert_eq!(report["issue_count"], 1, "{report}");
        let issue = &report["issues"][0];
        assert_eq!(issue["code"], "boot_record");
        assert!(
            issue["message"]
                .as_str()
                .unwrap()
                .contains("invalid block size or length in supplementary volume descriptor"),
            "{issue}"
        );
    }

    for declared_blocks in [required_blocks - 1, 22] {
        both_u32(&mut disc[18 * BLOCK + 80..18 * BLOCK + 88], declared_blocks);
        let (status, report) = verify(&disc);
        assert!(!status.success(), "{report}");
        assert_eq!(report["boot_checked"], true);
        assert_eq!(report["issue_count"], 1, "{report}");
        let issue = &report["issues"][0];
        assert_eq!(issue["code"], "boot_record");
        let message = issue["message"].as_str().unwrap();
        let declared_end = u64::from(declared_blocks) * 2048;
        assert!(
            message.contains(&format!(
                "RedSea volume ends at byte offset {redsea_end}, beyond the supplementary volume descriptor end at byte offset {declared_end}"
            )),
            "{message}"
        );
    }

    // The supplementary declaration can also be larger than the primary
    // declaration as long as both fit in the file and cover the volume.
    both_u32(&mut disc[16 * BLOCK + 80..16 * BLOCK + 88], required_blocks);
    both_u32(
        &mut disc[18 * BLOCK + 80..18 * BLOCK + 88],
        required_blocks + 1,
    );
    let (status, clean) = verify(&disc);
    assert!(status.success(), "{clean}");
    assert_eq!(clean["boot_checked"], true);

    let physical_end = disc.len();
    let declared_blocks = required_blocks + 2;
    let declared_end = u64::from(declared_blocks) * 2048;
    both_u32(&mut disc[18 * BLOCK + 80..18 * BLOCK + 88], declared_blocks);
    let (status, report) = verify(&disc);
    assert!(!status.success(), "{report}");
    assert_eq!(report["issue_count"], 1, "{report}");
    let issue = &report["issues"][0];
    assert_eq!(issue["code"], "boot_record");
    assert!(issue["message"].as_str().unwrap().contains(&format!(
        "supplementary volume descriptor ends at byte offset {declared_end}, beyond the ISO file length {physical_end}"
    )), "{issue}");
    let copy = tmp.path().join("copy.iso");
    assert!(create_bootable_iso(&path, &copy).is_err());
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
}

#[test]
fn bootable_builds_require_a_stable_template_and_can_retry_after_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("source.iso");
    write_template(&source);
    let alias = tmp.path().join("template-alias.iso");
    fs::hard_link(&source, &alias).unwrap();
    let original = fs::read(&source).unwrap();
    let project = tmp.path().join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("readme"), b"recipe content").unwrap();
    let recipe = BootRecipe::new(alias.clone(), None, project, "/Project".into());

    let outputs = tmp.path().join("outputs");
    fs::create_dir(&outputs).unwrap();
    let copy = outputs.join("copy.iso");
    let resized = outputs.join("resized.iso");
    let built = outputs.join("built.iso");
    fs::write(&built, b"previous output").unwrap();
    let editor = open_image_for_edit(&source).unwrap();
    for result in [
        create_bootable_iso(&alias, &copy),
        create_bootable_iso_with_capacity(&alias, &resized, 2),
        recipe.build(&built, true),
    ] {
        let err = result.unwrap_err();
        assert!(
            matches!(&err, RedSeaError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock),
            "{err}"
        );
    }
    assert_eq!(fs::read(&built).unwrap(), b"previous output");
    assert_eq!(fs::read_dir(&outputs).unwrap().count(), 1);
    {
        #[cfg(unix)]
        let _guard = CLI_CALLS.write().unwrap();
        drop(editor);
    }

    let _other_reader = open_image_for_stable_read(&source).unwrap();
    create_bootable_iso(&alias, &copy).unwrap();
    assert!(fs::read(copy).unwrap() == original);
    create_bootable_iso_with_capacity(&alias, &resized, 2).unwrap();
    assert_eq!(writable(&resized).boot().sects, 4096);
    recipe.build(&built, true).unwrap();
    assert_eq!(
        writable(&built).open("/Project/readme").unwrap(),
        b"recipe content"
    );
    assert!(fs::read(&source).unwrap() == original);
}

#[test]
fn enlarges_twice_through_a_bitmap_boundary_and_preserves_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("source.iso");
    let first = tmp.path().join("first.iso");
    let second = tmp.path().join("second.iso");
    write_template(&source);
    create_bootable_iso_with_capacity(&source, &first, 2).unwrap();
    let payload = vec![0x7d; MIB + MIB / 2];
    {
        let mut image = writable(&first);
        assert_eq!(image.boot().bitmap_sects, 1);
        // Trigger root relocation so the source's native descriptor root
        // hints no longer identify the live root for the next expansion.
        let root = image.boot().root_clus;
        for name in ["One", "Two", "Three", "Four", "Five"] {
            image.add_file(name.as_bytes(), name.as_bytes()).unwrap();
        }
        assert_ne!(image.boot().root_clus, root);
        image.add_file(b"custom.bin", &payload).unwrap();
        image.add_file(b"deleted.txt", b"old data").unwrap();
        image.delete(b"deleted.txt").unwrap();
    }
    create_bootable_iso_with_capacity(&first, &second, 8).unwrap();
    let mut image = writable(&second);
    assert_eq!(image.boot().sects, 8 * 2048);
    assert_eq!(image.boot().bitmap_sects, 4);
    assert_eq!(
        image.open("/0000Boot/0000Kernel.BIN.C").unwrap(),
        [0x42; BLOCK]
    );
    assert!(image.open("/custom.bin").unwrap() == payload);
    assert_eq!(image.stat("/0000Boot/EMPTY.TXT").unwrap().clus, -1);
    assert!(
        image
            .stat_including_deleted("/deleted.txt")
            .unwrap()
            .attr
            .is_deleted()
    );
    image.add_file(b"more.bin", &vec![0x6c; 4 * MIB]).unwrap();
    assert_eq!(image.stat("/more.bin").unwrap().size, 4 * 1024 * 1024);
}

#[test]
fn growth_refuses_to_expose_sectors_owned_by_an_existing_file_as_free() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("damaged.iso");
    let output = tmp.path().join("new.iso");
    write_template(&source);
    let mut original = fs::read(&source).unwrap();
    let mut image = RedSeaImage::mount(Cursor::new(&original), VOLUME_BYTE_OFFSET).unwrap();
    let cluster = image.stat("/0000Boot/0000Kernel.BIN.C").unwrap().clus;
    let bit =
        usize::try_from(cluster - image.boot().drv_offset - image.boot().bitmap_sects).unwrap();
    original[BOOT_OFFSET + 512 + bit / 8] &= !(1 << (bit % 8));
    fs::write(&source, &original).unwrap();
    let err = create_bootable_iso_with_capacity(&source, &output, 8).unwrap_err();
    assert!(err.to_string().contains("marked free"), "{err}");
    assert!(fs::read(&source).unwrap() == original);
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
}

// Compare names as stored on disk, including names outside ASCII.
fn assert_same_tree(source: &mut RedSeaImage<File>, copy: &mut RedSeaImage<File>) {
    let mut dirs = vec![(source.boot().root_clus, copy.boot().root_clus)];
    while let Some((old_dir, new_dir)) = dirs.pop() {
        let old = source.read_dir(old_dir).unwrap();
        let new = copy.read_dir(new_dir).unwrap();
        assert_eq!(old.len(), new.len());
        for (a, b) in old.iter().zip(&new) {
            assert_eq!(
                (&a.name, a.attr, a.size, a.datetime),
                (&b.name, b.attr, b.size, b.datetime)
            );
            if a.attr.is_deleted() || matches!(a.name.as_slice(), b"." | b"..") {
                continue;
            }
            if a.attr.is_dir() {
                dirs.push((a.clus, b.clus));
            } else {
                assert!(
                    source.read_file(a).unwrap() == copy.read_file(b).unwrap(),
                    "{:?}",
                    a.name
                );
            }
        }
    }
}

#[test]
fn all_distribution_files_survive_resize_with_original_metadata_and_contents() {
    let Some(source) = stock_iso::path(false) else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let output = tmp.path().join("larger.iso");
    let original = fs::read(&source).unwrap();
    create_bootable_iso_with_capacity(&source, &output, 64).unwrap();
    let mut first = RedSeaImage::mount(File::open(&source).unwrap(), VOLUME_BYTE_OFFSET).unwrap();
    let mut second = writable(&output);
    assert_eq!(second.boot().sects, 64 * 2048);
    assert_eq!(second.boot().unique_id, first.boot().unique_id);
    assert_same_tree(&mut first, &mut second);
    // This file is larger than the entire original distribution.
    let large = vec![0x3a; 20 * MIB];
    second.add_file(b"Additional.BIN", &large).unwrap();
    drop(second);
    assert!(writable(&output).open("/Additional.BIN").unwrap() == large);
    assert!(fs::read(&source).unwrap() == original);
}
