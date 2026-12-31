//! Verify volume detection and boot sector parsing on the 2017-11-20 TempleOS ISO.
//!
//! The stock TempleOS ISO embeds a RedSea filesystem in an ISO 9660 disc.
//! The El Torito catalog directs the BIOS to load four 512-byte sectors
//! from optical block 21 (byte 0xA800). That loader reads the kernel from
//! the location embedded in its code. The RedSea boot sector at optical
//! block 22 (byte 0xB000) describes the filesystem and records
//! `drv_offset = 88` in 512-byte units.
//!
//! Stock ISO tests require the distribution when PALADIN_REQUIRE_ORACLES=1.
//! Ordinary workspace tests can run without the fixture.

// Integration tests compile separately and need their own Clippy settings.
#![warn(clippy::pedantic)]
#![allow(clippy::doc_markdown)]

#[path = "support/stock_iso.rs"]
mod stock_iso;

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use paladin_core::{BootSector, detect_volumes};

/// The stock TempleOS 5.03 boot sector starts at optical block 22.
/// Byte offset 0xB000 corresponds to RedSea sector 88 in 512-byte units.
/// The El Torito boot image occupies the preceding optical block at 0xA800.
const REDSEA_VOLUME_OFFSET_IN_ISO: u64 = 0xB000;

#[test]
fn discovers_redsea_volume_in_distribution_iso() {
    let Some(path) = stock_iso::path(true) else {
        eprintln!("TempleOS ISO unavailable, skipping volume discovery test");
        return;
    };
    let mut iso = File::open(path).expect("open ISO read-only");
    let volumes = detect_volumes(&mut iso).expect("scan ISO");
    assert_eq!(volumes.len(), 1);
    assert_eq!(volumes[0].byte_offset, REDSEA_VOLUME_OFFSET_IN_ISO);
    assert_eq!(volumes[0].boot.root_clus, 98);
}

#[test]
fn parses_templeos_iso_boot_sector() {
    let Some(iso_path) = stock_iso::path(true) else {
        eprintln!("TempleOS ISO unavailable, skipping boot sector test");
        return;
    };

    let mut f = File::open(&iso_path).expect("open ISO");
    f.seek(SeekFrom::Start(REDSEA_VOLUME_OFFSET_IN_ISO))
        .expect("seek");
    let mut boot = [0u8; 512];
    f.read_exact(&mut boot).expect("read boot sector");

    let bs = BootSector::parse(&boot).expect("parse boot sector");

    // Geometry invariants that must hold for any valid RedSea volume.
    assert!(bs.drv_offset >= 0, "drv_offset >= 0");
    assert!(bs.sects > 0, "sects > 0");
    assert!(bs.root_clus > 0, "root_clus > 0");
    assert!(bs.bitmap_sects >= 0, "bitmap_sects >= 0");
    assert!(
        bs.root_clus < bs.volume_end(),
        "root_clus must lie inside volume"
    );
    assert!(
        bs.data_area() <= bs.root_clus,
        "root_clus at or after data_area"
    );

    // The stock distribution fixes these sector counts and positions.
    assert_eq!(bs.drv_offset, 88, "drv_offset pinned");
    assert_eq!(bs.sects, 33792, "sects pinned");
    assert_eq!(bs.root_clus, 98, "root_clus pinned");
    assert_eq!(bs.bitmap_sects, 9, "bitmap_sects pinned");
    assert_eq!(
        bs.data_area(),
        98,
        "data_area pinned (root_clus sits exactly at data_area)"
    );
    assert_eq!(bs.volume_end(), 33880, "volume_end pinned");

    eprintln!(
        "TempleOS ISO boot sector OK: drv_offset={}, sects={}, root_clus={}, bitmap_sects={}, unique_id={:#018x}",
        bs.drv_offset,
        bs.sects,
        bs.root_clus,
        bs.bitmap_sects,
        u64::from_ne_bytes(bs.unique_id.to_ne_bytes()),
    );
}
