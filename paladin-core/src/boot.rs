//! Parsing of the RedSea boot sector / superblock (`CRedSeaBoot`).
//!
//! The boot sector occupies exactly one 512-byte sector at the start of a
//! RedSea volume. See §4 of `REDSEA-SPEC.md` for the full byte-by-byte
//! layout. This module parses that 512-byte blob into a validated Rust
//! struct, and rejects any input that fails the two signature checks.

use crate::error::{RedSeaError, Result};
use crate::util::read_i64_le;

/// On-disk size of the boot sector, in bytes.
pub const BOOT_SECTOR_SIZE: usize = 512;

/// Required signature byte at offset 3 (`MBR_PT_REDSEA`).
pub const BOOT_SIGNATURE: u8 = 0x88;

/// Required trailing signature at offset 510 (standard MBR sig).
pub const BOOT_SIGNATURE2: u16 = 0xAA55;

/// Bits addressable by a single 512-byte bitmap sector: 512 × 8.
const BITS_PER_BITMAP_SECTOR: i64 = 512 * 8;

/// A parsed RedSea boot sector.
///
/// [`Self::parse`] checks the two signatures and the declared volume
/// geometry. It skips the jump, reserved bytes and loader code. Booting
/// an optical image also depends on its separate El Torito boot image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootSector {
    /// Absolute sector number where the volume begins **on the medium it
    /// was formatted against**. This is the medium-relative location of
    /// the boot sector itself.
    ///
    /// The stock ISO embeds its boot sector at byte `0xB000` and records
    /// `drv_offset = 88`. Extracting that volume to a separate file puts
    /// the boot sector at byte zero while preserving its recorded offset.
    /// To locate an absolute cluster in either file, use
    /// `volume_byte_offset + (cluster - drv_offset) * 512`.
    pub drv_offset: i64,

    /// Total sectors in the volume.
    pub sects: i64,

    /// Absolute sector number of the root directory's first sector.
    pub root_clus: i64,

    /// Number of sectors consumed by the allocation bitmap.
    /// The bitmap begins at sector `drv_offset + 1`.
    pub bitmap_sects: i64,

    /// Opaque formatter-supplied identifier. TempleOS uses `GetTSC ^ Now`.
    /// Paladin folds a host clock reading into 64 bits, so identifiers can repeat.
    pub unique_id: i64,
}

impl BootSector {
    /// Absolute sector number of the first sector available for file or directory data.
    ///
    /// The allocation bitmap begins immediately after the boot sector and
    /// occupies `bitmap_sects` sectors on the original medium.
    ///
    /// ```text
    /// bitmap_base = drv_offset + bitmap_sects
    /// data_area   = bitmap_base + 1
    /// ```
    ///
    /// TempleOS calls `bitmap_base` its `data_area`. Bit zero in its bitmap
    /// reserves this final bitmap sector. Bit one represents the first data
    /// sector returned by this method. [`RedSeaImage::read_bitmap`](crate::RedSeaImage::read_bitmap)
    /// describes how to look up any represented sector.
    ///
    /// Uses saturating arithmetic so that a directly-constructed
    /// `BootSector` with pathological fields can't panic this method.
    /// Values obtained via [`parse`](Self::parse) are guaranteed not to
    /// overflow — parse validates all three fields simultaneously via
    /// `checked_*` before returning.
    #[must_use]
    pub fn data_area(&self) -> i64 {
        self.drv_offset
            .saturating_add(1)
            .saturating_add(self.bitmap_sects)
    }

    /// Exclusive end of the volume (one past the last usable sector).
    ///
    /// As with `data_area`: saturating on direct construction, exact on
    /// values that came through `parse`.
    #[must_use]
    pub fn volume_end(&self) -> i64 {
        self.drv_offset.saturating_add(self.sects)
    }

    /// Parse a 512-byte boot sector blob.
    ///
    /// # Errors
    ///
    /// - `ShortRead` if `bytes.len() < 512`
    /// - `BadSignature` if the byte at offset 3 is not `0x88`
    /// - `BadSignature2` if the word at offset 510 is not `0xAA55`
    /// - `InvalidField` if any individual field is negative or zero where
    ///   it must be positive
    /// - `InvariantViolation` if the fields are individually in range but
    ///   collectively describe a broken volume (root outside data area,
    ///   bitmap too small to cover all sectors, arithmetic overflow)
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < BOOT_SECTOR_SIZE {
            return Err(RedSeaError::ShortRead {
                expected: BOOT_SECTOR_SIZE,
                actual: bytes.len(),
            });
        }

        // Trailing-signature check first — cheapest reject for non-RedSea input.
        let sig2 = u16::from_le_bytes([bytes[510], bytes[511]]);
        if sig2 != BOOT_SIGNATURE2 {
            return Err(RedSeaError::BadSignature2 { got: sig2 });
        }

        let sig = bytes[3];
        if sig != BOOT_SIGNATURE {
            return Err(RedSeaError::BadSignature { got: sig });
        }

        let drv_offset = read_i64_le(bytes, 8);
        let sects = read_i64_le(bytes, 16);
        let root_clus = read_i64_le(bytes, 24);
        let bitmap_sects = read_i64_le(bytes, 32);
        let unique_id = read_i64_le(bytes, 40);

        // Field sanity. The signature is fine; the arithmetic we derive from
        // these fields (data_area, volume_end, sector counts) must not be
        // allowed to go negative or overflow callers downstream.
        if drv_offset < 0 {
            return Err(RedSeaError::InvalidField {
                field: "drv_offset",
                value: drv_offset,
            });
        }
        if sects <= 0 {
            return Err(RedSeaError::InvalidField {
                field: "sects",
                value: sects,
            });
        }
        if bitmap_sects < 0 {
            return Err(RedSeaError::InvalidField {
                field: "bitmap_sects",
                value: bitmap_sects,
            });
        }
        if root_clus <= 0 {
            return Err(RedSeaError::InvalidField {
                field: "root_clus",
                value: root_clus,
            });
        }

        // Cross-field invariants. Each individual field is already in
        // range; these checks catch a volume whose fields are individually
        // sane but collectively describe a broken filesystem.
        //
        // All arithmetic uses checked_* because drv_offset + sects could
        // overflow i64 for a pathological volume (not ours, but we must
        // not trust input).
        let data_area = drv_offset
            .checked_add(1)
            .and_then(|v| v.checked_add(bitmap_sects))
            .ok_or_else(|| RedSeaError::InvariantViolation {
                message: format!(
                    "drv_offset + 1 + bitmap_sects overflows i64 (drv_offset={drv_offset}, bitmap_sects={bitmap_sects})"
                ),
            })?;
        let vol_end =
            drv_offset
                .checked_add(sects)
                .ok_or_else(|| RedSeaError::InvariantViolation {
                    message: format!(
                        "drv_offset + sects overflows i64 (drv_offset={drv_offset}, sects={sects})"
                    ),
                })?;

        // root_clus must live inside the data area [data_area, vol_end).
        if root_clus < data_area {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "root_clus {root_clus} precedes data_area {data_area} (drv_offset + 1 + bitmap_sects)"
                ),
            });
        }
        if root_clus >= vol_end {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "root_clus {root_clus} at or past volume_end {vol_end} (drv_offset + sects)"
                ),
            });
        }

        // Both formatters size the bitmap for the full declared sector count,
        // rounding up to a whole bitmap sector. Global bit zero addresses the
        // final bitmap sector. The first data sector has bit index one.
        // Check the declared capacity here before reading any bitmap contents.
        let bitmap_capacity_bits = bitmap_sects
            .checked_mul(BITS_PER_BITMAP_SECTOR)
            .ok_or_else(|| RedSeaError::InvariantViolation {
                message: format!("bitmap_sects * {BITS_PER_BITMAP_SECTOR} overflows i64 (bitmap_sects={bitmap_sects})"),
            })?;
        if bitmap_capacity_bits < sects {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "bitmap covers {bitmap_capacity_bits} bits, need {sects} for the volume"
                ),
            });
        }

        Ok(Self {
            drv_offset,
            sects,
            root_clus,
            bitmap_sects,
            unique_id,
        })
    }
}

/// Quick probe: does `bytes` look like the start of a RedSea boot sector?
///
/// Returns `true` iff `bytes` is at least 512 bytes and satisfies BOTH
/// signature checks (byte at offset 3 is `0x88`, bytes at 510–511 are
/// `0x55 0xAA`). Does not validate any field semantics or cross-field
/// invariants — use `BootSector::parse` for that.
///
/// Intended for format-identification scenarios where a caller needs to
/// decide "is this RedSea or something else?" before committing to a
/// full mount: file-type detectors, CLI auto-detection, disk-image
/// browsers. Cheap, allocation-free, never errors.
#[must_use]
pub fn is_redsea_signature(bytes: &[u8]) -> bool {
    if bytes.len() < BOOT_SECTOR_SIZE {
        return false;
    }
    // Trailing-signature check first — cheapest reject for non-RedSea input.
    // Mirrors BootSector::parse's order so both paths fail fast on the same
    // signal for random input.
    let sig2 = u16::from_le_bytes([bytes[510], bytes[511]]);
    if sig2 != BOOT_SIGNATURE2 {
        return false;
    }
    bytes[3] == BOOT_SIGNATURE
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal valid boot sector for testing.
    fn synth_boot(drv_offset: i64, sects: i64, root_clus: i64, bitmap_sects: i64) -> [u8; 512] {
        let mut b = [0u8; 512];
        b[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]); // x86 jmp/nop (not validated)
        b[3] = BOOT_SIGNATURE;
        b[8..16].copy_from_slice(&drv_offset.to_le_bytes());
        b[16..24].copy_from_slice(&sects.to_le_bytes());
        b[24..32].copy_from_slice(&root_clus.to_le_bytes());
        b[32..40].copy_from_slice(&bitmap_sects.to_le_bytes());
        b[40..48].copy_from_slice(&0x0123_4567_89AB_CDEF_i64.to_le_bytes());
        b[510..512].copy_from_slice(&BOOT_SIGNATURE2.to_le_bytes());
        b
    }

    #[test]
    fn parses_minimal_valid_boot_sector() {
        // sects=16000, bitmap_sects=4 → bitmap covers 4*4096=16384 ≥ 16000.
        // drv_offset=0, bitmap_sects=4 → data_area=5. root_clus=5 (at data_area).
        let b = synth_boot(0, 16_000, 5, 4);
        let bs = BootSector::parse(&b).expect("should parse");
        assert_eq!(bs.drv_offset, 0);
        assert_eq!(bs.sects, 16_000);
        assert_eq!(bs.root_clus, 5);
        assert_eq!(bs.bitmap_sects, 4);
        assert_eq!(bs.data_area(), 5); // drv_offset + 1 + bitmap_sects
        assert_eq!(bs.volume_end(), 16_000);
    }

    #[test]
    fn rejects_short_buffer() {
        let err = BootSector::parse(&[0u8; 100]).unwrap_err();
        assert!(matches!(
            err,
            RedSeaError::ShortRead {
                expected: 512,
                actual: 100
            }
        ));
    }

    #[test]
    fn rejects_wrong_signature_byte() {
        let mut b = synth_boot(0, 16_000, 5, 4);
        b[3] = 0x0B; // FAT32 type, not RedSea
        let err = BootSector::parse(&b).unwrap_err();
        assert!(matches!(err, RedSeaError::BadSignature { got: 0x0B }));
    }

    #[test]
    fn rejects_wrong_trailing_signature() {
        let mut b = synth_boot(0, 16_000, 5, 4);
        b[510] = 0x00;
        b[511] = 0x00;
        let err = BootSector::parse(&b).unwrap_err();
        assert!(matches!(err, RedSeaError::BadSignature2 { got: 0x0000 }));
    }

    #[test]
    fn rejects_zero_sects() {
        let b = synth_boot(0, 0, 5, 4);
        let err = BootSector::parse(&b).unwrap_err();
        assert!(matches!(
            err,
            RedSeaError::InvalidField { field: "sects", .. }
        ));
    }

    #[test]
    fn rejects_negative_drv_offset() {
        let b = synth_boot(-1, 16_000, 5, 4);
        let err = BootSector::parse(&b).unwrap_err();
        assert!(matches!(
            err,
            RedSeaError::InvalidField {
                field: "drv_offset",
                ..
            }
        ));
    }

    #[test]
    fn rejects_root_clus_before_data_area() {
        // data_area = 0 + 1 + 4 = 5. root_clus = 3 is before it.
        let b = synth_boot(0, 16_000, 3, 4);
        let err = BootSector::parse(&b).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message } if message.contains("precedes data_area")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_root_clus_past_volume_end() {
        // vol_end = 0 + 16000 = 16000. root_clus = 16000 is at vol_end.
        let b = synth_boot(0, 16_000, 16_000, 4);
        let err = BootSector::parse(&b).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message } if message.contains("volume_end")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_bitmap_too_small() {
        // sects=16385, bitmap_sects=4 → 16384 bits < 16385 sects.
        let b = synth_boot(0, 16_385, 5, 4);
        let err = BootSector::parse(&b).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message } if message.contains("bitmap covers")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn detects_redsea_signature() {
        let b = synth_boot(0, 16_000, 5, 4);
        assert!(is_redsea_signature(&b));
    }

    #[test]
    fn rejects_short_input_in_detection() {
        assert!(!is_redsea_signature(&[0u8; 100]));
        assert!(!is_redsea_signature(&[]));
    }

    #[test]
    fn detection_rejects_all_zero_buffer() {
        // A 512-byte buffer of zeros passes the length check but fails
        // both signature checks; must reject cleanly without panicking.
        let b = [0u8; 512];
        assert!(!is_redsea_signature(&b));
    }

    #[test]
    fn detection_rejects_wrong_signatures() {
        // Wrong offset-3 signature.
        let mut b = synth_boot(0, 16_000, 5, 4);
        b[3] = 0x0B;
        assert!(!is_redsea_signature(&b));
        // Wrong trailing signature.
        let mut b = synth_boot(0, 16_000, 5, 4);
        b[510] = 0;
        b[511] = 0;
        assert!(!is_redsea_signature(&b));
    }

    #[test]
    fn detection_is_lighter_than_parse() {
        // A boot sector with valid signatures but insane field values:
        // detection accepts, parse rejects. This is the whole point of
        // splitting them — detection is a "could this be RedSea?" probe.
        let mut b = synth_boot(0, 16_000, 5, 4);
        // Corrupt root_clus to something impossible (past volume_end).
        b[24..32].copy_from_slice(&i64::MAX.to_le_bytes());
        assert!(is_redsea_signature(&b), "signatures still match");
        assert!(
            BootSector::parse(&b).is_err(),
            "parse catches the broken field"
        );
    }
}
