//! Compare the stock TempleOS ISO with an independent FAT32 extraction
//! made by the TempleOS installer. Each sample has a stored archive and
//! its expanded counterpart in the reference tree.
//!
//! Set PALADIN_REQUIRE_ORACLES=1 to fail on missing fixtures.

#![warn(clippy::pedantic)]
#![allow(clippy::doc_markdown)]

#[path = "support/stock_iso.rs"]
mod stock_iso;

use std::fs::File;

use paladin_core::RedSeaImage;

const REDSEA_VOLUME_OFFSET_IN_ISO: u64 = 0xB000;

fn read_oracle(relative: &str) -> Option<Vec<u8>> {
    let path = stock_iso::fixture_path::path("PALADIN_SRC_TERRY", "src-terry").join(relative);
    if !stock_iso::fixture_path::available(&path, path.is_file()) {
        return None;
    }
    Some(std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display())))
}

#[test]
fn lists_root_directory() {
    let Some(iso) = stock_iso::path(true) else {
        eprintln!("ISO not present; skipping");
        return;
    };
    let f = File::open(&iso).expect("open ISO");
    let mut img = RedSeaImage::mount(f, REDSEA_VOLUME_OFFSET_IN_ISO).expect("mount");

    let entries = img.root_dir().expect("read root dir");

    // Collect entry names for display and checks.
    let names: Vec<String> = entries
        .iter()
        .filter(|e| !e.attr.is_deleted())
        .map(|e| String::from_utf8_lossy(&e.name).into_owned())
        .collect();

    eprintln!("Root directory ({} live entries):", names.len());
    for (i, e) in entries.iter().enumerate() {
        let name = String::from_utf8_lossy(&e.name);
        let kind = if e.attr.is_dir() { "DIR " } else { "FILE" };
        let deleted = if e.attr.is_deleted() { " [DEL]" } else { "" };
        eprintln!(
            "  [{:2}] {} {:10} {} [{}]{}",
            i, kind, e.size, name, e.attr, deleted
        );
    }

    // Check the top-level names that identify the stock TempleOS layout.
    for expected in &[
        "Adam", "Apps", "Compiler", "Demo", "Doc", "Home", "Kernel", "Misc",
    ] {
        assert!(
            names.iter().any(|n| n == expected),
            "root dir missing expected folder {expected:?}"
        );
    }
}

#[test]
fn file_read_matches_fat32_oracle() {
    let Some(iso) = stock_iso::path(true) else {
        eprintln!("ISO not present; skipping");
        return;
    };

    // Compare stored files at the same paths in the RedSea volume and
    // FAT32 tree. Then expand each archive and compare the result with
    // the corresponding file without the .Z suffix.
    //
    // These examples cover the boot script, filesystem drivers, compression
    // routines and documentation across several directory levels.
    let oracles = [
        "Kernel/BlkDev/FileSysRedSea.HC.Z",
        "Kernel/BlkDev/FileSysFAT.HC.Z",
        "Kernel/BlkDev/DskFmt.HC.Z",
        "Kernel/BlkDev/DskClus.HC.Z",
        "Kernel/KMain.HC.Z",
        "Kernel/Compress.HC.Z",
        "StartOS.HC.Z",       // tiny file, root-level
        "PersonalMenu.DD.Z",  // larger .Z, root-level
        "Doc/RedSea.DD.Z",    // RedSea design notes
        "Adam/MakeAdam.HC.Z", // from Adam/ subtree
    ];

    let f = File::open(&iso).expect("open ISO");
    let mut img = RedSeaImage::mount(f, REDSEA_VOLUME_OFFSET_IN_ISO).expect("mount");

    for rel in oracles {
        let Some(expected) = read_oracle(rel) else {
            eprintln!("oracle missing for {rel}; skipping");
            continue;
        };
        // Use '/' in the image path on every host platform.
        let got = img.open(rel).unwrap_or_else(|e| panic!("open {rel}: {e}"));
        assert_eq!(
            got.len(),
            expected.len(),
            "size mismatch for {rel}: got {}, expected {}",
            got.len(),
            expected.len()
        );
        assert!(
            got == expected,
            "byte mismatch for {rel} (sizes match at {} bytes)",
            expected.len()
        );
        let expanded_name = rel.strip_suffix(".Z").unwrap();
        if let Some(expanded) = read_oracle(expanded_name) {
            let actual = paladin_core::compression::decompress(&got).unwrap();
            assert!(actual == expanded, "expanded bytes differ for {rel}");
            eprintln!("OK  {expanded_name} ({} expanded bytes)", expanded.len());
        }
        eprintln!("OK  {rel} ({} stored bytes)", got.len());
    }
}

#[test]
fn nonexistent_path_errors_cleanly() {
    let Some(iso) = stock_iso::path(true) else {
        return;
    };
    let f = File::open(&iso).expect("open ISO");
    let mut img = RedSeaImage::mount(f, REDSEA_VOLUME_OFFSET_IN_ISO).expect("mount");

    let err = img.open("/Kernel/BlkDev/Nonexistent.HC").unwrap_err();
    assert!(format!("{err}").contains("path not found"));

    // StartOS.HC.Z exists, but it is a regular file. Resolving another
    // component beneath it should fail with the same lookup error as
    // a missing leaf.
    let err = img.open("/StartOS.HC.Z/something").unwrap_err();
    assert!(format!("{err}").contains("path not found"));
}

#[test]
fn copies_templeos_blkdev_directory_on_expanded_in_memory_iso() {
    let Some(iso) = stock_iso::path(true) else {
        eprintln!("ISO not present; skipping directory copy oracle");
        return;
    };
    let mut bytes = std::fs::read(iso).expect("read ISO");
    let offset = usize::try_from(REDSEA_VOLUME_OFFSET_IN_ISO).unwrap();
    let boot = paladin_core::BootSector::parse(&bytes[offset..]).unwrap();
    // The stock RedSea volume is full. Its existing bitmap has room for
    // additional sectors, so extend only the private in-memory image.
    let new_sects = boot.bitmap_sects * 4096;
    assert!(new_sects > boot.sects);
    bytes.resize(offset + usize::try_from(new_sects).unwrap() * 512, 0);
    bytes[offset + 16..offset + 24].copy_from_slice(&new_sects.to_le_bytes());
    let mut img = RedSeaImage::mount(std::io::Cursor::new(bytes), REDSEA_VOLUME_OFFSET_IN_ISO)
        .expect("mount widened in-memory ISO");

    let source_parent = img.stat("/Kernel").unwrap();
    let dir = img.stat("/Kernel/BlkDev").unwrap();
    let original = img.stat("/Kernel/BlkDev/FileSysRedSea.HC.Z").unwrap();
    assert!(original.attr.is_compressed());
    let expected = img.read_file(&original).unwrap();
    let root = img.boot().root_clus;
    img.copy_dir_in(source_parent.clus, b"BlkDev", root, b"BlkDevCopy")
        .unwrap();
    let copied_dir = img.stat("/BlkDevCopy").unwrap();
    assert_ne!(dir.clus, copied_dir.clus);
    assert_eq!(dir.attr, copied_dir.attr);
    assert_eq!(dir.datetime, copied_dir.datetime);
    let copy = img.stat("/BlkDevCopy/FileSysRedSea.HC.Z").unwrap();
    assert_ne!(original.clus, copy.clus);
    assert_eq!(
        (original.attr, original.datetime, original.size),
        (copy.attr, copy.datetime, copy.size)
    );
    assert_eq!(img.read_file(&copy).unwrap(), expected);
    assert_eq!(
        img.open("/Kernel/BlkDev/FileSysRedSea.HC.Z").unwrap(),
        expected
    );
    if let Some(fat32_bytes) = read_oracle("Kernel/BlkDev/FileSysRedSea.HC.Z") {
        assert_eq!(expected, fat32_bytes);
    }
}

#[test]
fn converts_a_native_archive_on_a_full_in_memory_iso() {
    let Some(iso) = stock_iso::path(true) else {
        return;
    };
    let bytes = std::fs::read(iso).unwrap();
    let mut img =
        RedSeaImage::mount(std::io::Cursor::new(bytes), REDSEA_VOLUME_OFFSET_IN_ISO).unwrap();
    let root = img.boot().root_clus;
    let before = img.read_bitmap().unwrap();
    // StartOS expands from two sectors to three, but the ISO is full.
    let start = img.open("/StartOS.HC.Z").unwrap();
    assert!(img.decompress_file_in(root, b"StartOS.HC.Z").is_err());
    assert_eq!(img.open("/StartOS.HC.Z").unwrap(), start);
    assert!(img.stat("/StartOS.HC").is_err());

    // Both versions of PersonalNotes fit in its original single sector.
    let original = img.stat("/PersonalNotes.DD.Z").unwrap();
    let stored = img.read_file(&original).unwrap();
    img.decompress_file_in(root, &original.name).unwrap();
    let plain = img.open("/PersonalNotes.DD").unwrap();
    assert_eq!(
        plain,
        paladin_core::compression::decompress(&stored).unwrap()
    );
    if let Some(expected) = read_oracle("PersonalNotes.DD") {
        assert_eq!(plain, expected);
    }
    img.compress_file_in(root, b"PersonalNotes.DD").unwrap();
    assert_eq!(img.stat("/PersonalNotes.DD.Z").unwrap(), original);
    assert_eq!(img.open("/PersonalNotes.DD.Z").unwrap(), stored);
    assert_eq!(img.read_bitmap().unwrap(), before);
}

#[test]
fn stat_returns_correct_entries() {
    let Some(iso) = stock_iso::path(true) else {
        return;
    };
    let f = File::open(&iso).expect("open ISO");
    let mut img = RedSeaImage::mount(f, REDSEA_VOLUME_OFFSET_IN_ISO).expect("mount");

    // Compare stat metadata with the known stored archive size.
    let entry = img
        .stat("/Kernel/BlkDev/FileSysRedSea.HC.Z")
        .expect("stat file");
    assert!(!entry.attr.is_dir());
    assert!(entry.attr.is_compressed());
    assert_eq!(entry.size, 6502);
    assert_eq!(entry.name, b"FileSysRedSea.HC.Z");

    // A named directory returns its entry from the parent directory.
    let entry = img.stat("/Kernel/BlkDev").expect("stat dir");
    assert!(entry.attr.is_dir());
    assert_eq!(entry.name, b"BlkDev");

    // Root metadata comes from slot zero and includes its allocated size.
    let entry = img.stat("/").expect("stat root");
    assert!(entry.attr.is_dir());
    assert_eq!(entry.clus, img.boot().root_clus);
    assert_eq!(entry.name, b".");
    assert!(
        entry.size > 0,
        "root self-entry size is total dir bytes, must be positive"
    );

    assert!(img.stat("/does/not/exist").is_err());
    // An image lookup cannot ascend through a parent link.
    assert!(img.stat("/Kernel/..").is_err());
}

#[test]
fn bitmap_marks_known_sectors_allocated() {
    let Some(iso) = stock_iso::path(true) else {
        return;
    };
    let f = File::open(&iso).expect("open ISO");
    let mut img = RedSeaImage::mount(f, REDSEA_VOLUME_OFFSET_IN_ISO).expect("mount");

    // Copy the geometry before borrowing the image for bitmap reads.
    let boot = *img.boot();
    let bitmap_sects = usize::try_from(boot.bitmap_sects).unwrap();

    let bitmap = img.read_bitmap().expect("read bitmap");

    assert_eq!(
        bitmap.len(),
        bitmap_sects * 512,
        "bitmap length must equal bitmap_sects * 512"
    );
    // The stock TempleOS ISO has nine 512-byte bitmap sectors.
    assert_eq!(bitmap.len(), 4608);

    let bitmap2 = img.read_bitmap().expect("read bitmap second time");
    assert_eq!(bitmap, bitmap2, "bitmap reads must be idempotent");

    // Bit zero maps to the last bitmap sector. The boot sector and
    // earlier bitmap sectors have no bits. Paladin's boot.data_area()
    // points one sector beyond the bitmap origin.
    let bitmap_origin = boot.drv_offset + boot.bitmap_sects;
    let is_set = |absolute_sector: i64| -> bool {
        let bit_idx = absolute_sector - bitmap_origin;
        assert!(
            bit_idx >= 0,
            "sector {absolute_sector} precedes bitmap origin {bitmap_origin}"
        );
        let idx = usize::try_from(bit_idx).unwrap();
        assert!(idx < bitmap.len() * 8, "bit {idx} out of bitmap range");
        let byte = bitmap[idx / 8];
        (byte >> (idx % 8)) & 1 == 1
    };

    // RedSeaFmt reserves bit zero before allocating any file data.
    // On the stock ISO this protects absolute sector 97.
    assert!(
        is_set(bitmap_origin),
        "last bitmap sector ({bitmap_origin}) must be allocated"
    );

    // The stock root starts at sector 98, the first sector after
    // the bitmap. That first root sector corresponds to bit one.
    assert!(
        is_set(boot.root_clus),
        "root directory sector ({}) must be allocated",
        boot.root_clus
    );

    // The stock volume has 33,783 set bits including the last bitmap
    // sector. The unused padding bits contribute nothing to the expected count.
    let set_bits: i64 = bitmap.iter().map(|&b| i64::from(b.count_ones())).sum();
    let expected_set_bits = boot.volume_end() - bitmap_origin;
    assert_eq!(
        set_bits, expected_set_bits,
        "expected {expected_set_bits} allocated sectors on the stock ISO, found {set_bits}"
    );
}
