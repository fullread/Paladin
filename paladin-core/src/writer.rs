//! Writer for RedSea volumes.
//!
//! The formatter and writer use the same bitmap origin as the TempleOS
//! kernel. See the allocation bitmap mapping below and `REDSEA-SPEC.md`
//! §§3–6 for the volume layout.
//!
//! ## Operations
//!
//! - **[`RedSeaFormatter::format`]** writes the boot signature last so a
//!   fresh volume becomes recognizable only after its metadata is in place.
//!   During an in-place reformat, the old signature can remain valid while
//!   the formatter overwrites the bitmap and root directory.
//!
//! - **[`RedSeaImage::add_file`] / [`RedSeaImage::add_file_in`]** allocate
//!   a contiguous run of sectors for each file and grow the parent directory
//!   on demand.
//!
//! - **[`RedSeaImage::mkdir`] / [`RedSeaImage::mkdir_in`]** create a
//!   one-sector directory with a `..` record pointing to its parent.
//!
//! - **`RedSeaImage::delete` / `delete_in`** tombstone a file entry.
//!   `rmdir_in` soft-deletes an empty directory and `rmdir_recursive_in`
//!   soft-deletes a subtree.
//!
//! - **`RedSeaImage::rename_in` / `rename_in_place` / `move_in`**
//!   rename or move files and directories. `rename_in` preserves a
//!   tombstone and `rename_in_place` edits the existing name. Moving
//!   a directory between parents updates its `..` link.
//!
//! - **[`RedSeaImage::copy_dir_in`]** copies a live subtree to fresh
//!   allocations in the same image. It stages writes in a temporary journal
//!   and publishes the destination entry last.
//!
//! ## Root directory layout
//!
//! The TempleOS formatter `RedSeaFmt` reserves bitmap bit 0 and allocates the root
//! at bit 1. Paladin calculates the same starting cluster directly.
//! The first two records are `.` and `..`, both pointing to the root.
//! TempleOS directory enumeration uses slot 1 for the parent cluster
//! before returning any ordinary entries.
//!
//! ## Allocation bitmap mapping
//!
//! Each bitmap sector stores 4096 allocation bits in 512 bytes, least
//! significant bit first within each byte. For an absolute sector `S`
//! with `bitmap_base <= S < drv_offset + sects`, the mapping uses integer division.
//!
//! ```text
//! bitmap_base    = drv_offset + bitmap_sects
//! i              = S - bitmap_base
//! bitmap_sector  = drv_offset + 1 + i / 4096
//! bit_in_sector  = i % 4096
//! byte_in_sector = bit_in_sector / 8
//! mask           = 1 << (bit_in_sector % 8)
//! ```
//!
//! For example, global bit 4096 represents sector `bitmap_base + 4096`.
//! To set it on disk, set bit 0 of byte 0 in the second bitmap sector
//! (`drv_offset + 2`). In the full buffer returned by
//! [`RedSeaImage::read_bitmap`], the same update is `bitmap[512] |= 0x01`.
//!
//! Bit zero reserves the final bitmap sector at `bitmap_base`. The boot
//! sector and earlier bitmap sectors precede the represented range.
//! Bit one represents the first sector available for file or directory data.
//! The allocator considers bits from one through `drv_offset + sects - bitmap_base - 1`.
//! Any remaining bits are padding.
//!
//! On a freshly formatted Paladin volume, the one-sector root directory
//! occupies the first data sector. The formatter sets bits zero and one,
//! giving the first bitmap byte the value `0x03`. All later bytes are zero.
//!
//! ## Layout produced by `RedSeaFormatter::format`
//!
//! ```text
//! sector drv_offset                          : boot sector (512 bytes)
//! sectors drv_offset+1 .. drv_offset+bitmap_sects
//!                    (inclusive on both ends): allocation bitmap
//! sector drv_offset+1+bitmap_sects           : root directory (one
//!                                              sector with `.` at slot 0,
//!                                              `..` at slot 1, and a
//!                                              zero-name terminator at slot 2)
//! remaining sectors                          : unallocated free space
//! ```

use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::slice;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::attr::raw as attr_raw;
use crate::boot::{BOOT_SECTOR_SIZE, BOOT_SIGNATURE, BOOT_SIGNATURE2};
use crate::dir::{
    CLUS_OFFSET, DATETIME_OFFSET, DIR_ENTRY_SIZE, DIR_FILENAME_LEN, DirEntry, NAME_OFFSET,
    SIZE_OFFSET,
};
use crate::error::{RedSeaError, Result};
use crate::fs::{RedSeaImage, SECTOR_SIZE};

mod convert;
mod copy;
#[cfg(test)]
mod image_file_tests;
mod import;
mod ownership;
mod remove;

pub use convert::{ConvertedFile, FileConversion};
use ownership::DirectoryWrite;

/// Bits addressable by a single 512-byte bitmap sector (512 × 8).
const BITS_PER_BITMAP_SECTOR: i64 = 512 * 8;

/// The on-disk size field is signed. The fixed 512-byte sector size fits in `i64`.
#[allow(clippy::cast_possible_wrap)]
const SECTOR_SIZE_I64: i64 = SECTOR_SIZE as i64;

/// Resolved geometry for a format operation.
///
/// `drv_offset` and `total_sects` are caller-supplied. The bitmap follows the
/// boot sector and the root follows the bitmap. The formatter derives all
/// positions and the clock-based volume identifier once per format.
#[derive(Debug, Clone, Copy)]
struct FormatGeometry {
    drv_offset: i64,
    total_sects: i64,
    bitmap_sects: i64,
    root_clus: i64,
    unique_id: i64,
}

/// Physical location of a non-root directory's entry in its live parent.
struct ParentRecord {
    parent: i64,
    sector: i64,
    offset: usize,
}

struct RenameTarget {
    entry: DirEntry,
    slot: usize,
    next_slot: usize,
}

/// Zero-state type for format operations.
///
/// Use `RedSeaFormatter::format` to initialize a fresh volume in any
/// seekable write target.
pub struct RedSeaFormatter;

impl RedSeaFormatter {
    /// Create a standalone RedSea image of `total_sects` 512-byte sectors.
    /// With `replace`, publish over an existing regular file after formatting succeeds.
    ///
    /// # Errors
    /// Returns an error for invalid geometry, an unavailable destination, or an I/O failure.
    pub fn create_image_file(
        destination: &std::path::Path,
        total_sects: i64,
        replace: bool,
    ) -> Result<()> {
        let geometry = Self::compute_geometry(total_sects, 0)?;
        let bytes = u64::try_from(total_sects)
            .ok()
            .and_then(|sectors| sectors.checked_mul(SECTOR_SIZE as u64))
            .ok_or(RedSeaError::InvalidField {
                field: "total_sects",
                value: total_sects,
            })?;
        crate::iso::publish_image(destination, replace, |file, _, _| {
            file.set_len(bytes)?;
            #[cfg(test)]
            let file = &mut image_file_tests::staging_writer(file);
            Self::format_geometry(file, &geometry, 0)
        })
    }

    /// Format a RedSea volume directly in `source`.
    ///
    /// `total_sects` gives the volume size in 512-byte sectors. `drv_offset`
    /// is the boot sector's number on the original medium. It sets the
    /// numbering used for absolute cluster addresses in filesystem records.
    /// `volume_byte_offset` gives the boot sector's byte position in `source`.
    ///
    /// For a new standalone volume both offsets are usually zero. The stock
    /// TempleOS ISO records `drv_offset = 88` and its RedSea boot sector
    /// sits at byte `0xB000`. A detached copy of the same volume retains
    /// sector number 88 but starts at byte zero in its new file.
    ///
    /// Paladin locates a recorded cluster using
    /// `volume_byte_offset + (cluster - drv_offset) * 512`.
    ///
    /// ## Source size requirements
    ///
    /// The formatter issues these writes in order.
    ///
    /// 1. Write `bitmap_sects` bitmap sectors starting at `volume_byte_offset + 512`.
    /// 2. Write one root directory sector at `volume_byte_offset + (1 + bitmap_sects) * 512`.
    /// 3. Write one boot sector at `volume_byte_offset`, with byte 3 zero.
    /// 4. Write the RedSea signature byte at `volume_byte_offset + 3`.
    ///
    /// The written metadata ends at `volume_byte_offset + (2 + bitmap_sects) * 512`.
    /// The formatter leaves sectors beyond the root untouched. To make the entire
    /// volume readable, provide at least `volume_byte_offset + total_sects * 512`
    /// bytes in the backing storage.
    ///
    /// Existing content in `source` at the written regions is overwritten.
    ///
    /// ## Interrupted formatting
    ///
    /// **Fresh volume.** On a blank target, byte 3 starts at zero. The
    /// boot-sector write supplies the trailing signature (`55 AA` at bytes
    /// 510–511) and leaves byte 3 zero. Detection and mounting require both
    /// signatures, so they reject the incomplete volume until the final write
    /// sets byte 3 to `0x88`, after the bitmap, root and boot fields are in place.
    ///
    /// **Existing RedSea volume.** The old boot sector stays in place during
    /// the bitmap and root writes. An interruption here can leave the old
    /// signatures and geometry intact, so mounting can still succeed. The new
    /// bitmap may already mark live files' sectors free, or the new empty root
    /// may have replaced the old directory. In-place formatting has no rollback.
    /// Once the boot-sector write clears byte 3, mounting fails until the final
    /// signature write.
    ///
    /// These stages describe writes accepted by `source`. Persistence across
    /// power loss depends on the backing store. For a standalone image,
    /// [`Self::create_image_file`] with `replace` formats a temporary file and
    /// publishes it over the destination after formatting succeeds.
    ///
    /// # Errors
    ///
    /// - `InvalidField` if `total_sects` or `drv_offset` are negative,
    ///   or if `total_sects` is zero
    /// - `InvariantViolation` if the requested geometry overflows i64,
    ///   or if `total_sects` is too small to hold the required metadata
    ///   (at minimum: one boot sector + one bitmap sector + one root
    ///   directory sector = 3 sectors)
    /// - `Io` on seek/write failure (e.g., source too small)
    pub fn format<RW: Write + Seek>(
        source: &mut RW,
        total_sects: i64,
        drv_offset: i64,
        volume_byte_offset: u64,
    ) -> Result<()> {
        let geom = Self::compute_geometry(total_sects, drv_offset)?;
        Self::format_geometry(source, &geom, volume_byte_offset)
    }

    fn format_geometry<RW: Write + Seek>(
        source: &mut RW,
        geom: &FormatGeometry,
        volume_byte_offset: u64,
    ) -> Result<()> {
        // These writes can replace old metadata while the old boot sector is still valid.
        Self::write_bitmap(source, geom, volume_byte_offset)?;
        Self::write_root_directory(source, geom, volume_byte_offset)?;
        // A partial boot-sector write clears the old signature only if it reaches byte 3.
        Self::write_boot_sector_sigless(source, geom, volume_byte_offset)?;
        // Publish the completed boot sector by setting byte 3 to 0x88.
        Self::write_boot_signature(source, volume_byte_offset)?;
        Ok(())
    }

    /// Validate inputs and derive the volume's layout in one place.
    ///
    /// Invalid geometry is rejected before the first write.
    fn compute_geometry(total_sects: i64, drv_offset: i64) -> Result<FormatGeometry> {
        if drv_offset < 0 {
            return Err(RedSeaError::InvalidField {
                field: "drv_offset",
                value: drv_offset,
            });
        }
        if total_sects <= 0 {
            return Err(RedSeaError::InvalidField {
                field: "total_sects",
                value: total_sects,
            });
        }

        // Reserve one bitmap sector per 4096 volume sectors. The bit origin
        // is the final bitmap sector, so some bits at the end are unused.
        let bitmap_sects = total_sects
            .checked_add(BITS_PER_BITMAP_SECTOR - 1)
            .map(|v| v / BITS_PER_BITMAP_SECTOR)
            .ok_or_else(|| RedSeaError::InvariantViolation {
                message: format!(
                    "total_sects {total_sects} + {} overflows i64",
                    BITS_PER_BITMAP_SECTOR - 1
                ),
            })?;

        // data_area = drv_offset + 1 + bitmap_sects, with overflow checks.
        let data_area = drv_offset
            .checked_add(1)
            .and_then(|v| v.checked_add(bitmap_sects))
            .ok_or_else(|| RedSeaError::InvariantViolation {
                message: format!(
                    "drv_offset {drv_offset} + 1 + bitmap_sects {bitmap_sects} overflows i64"
                ),
            })?;
        let vol_end =
            drv_offset
                .checked_add(total_sects)
                .ok_or_else(|| RedSeaError::InvariantViolation {
                    message: format!(
                        "drv_offset {drv_offset} + total_sects {total_sects} overflows i64"
                    ),
                })?;

        // The root requires at least one sector after the bitmap.
        if data_area >= vol_end {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "total_sects {total_sects} too small: need at least {} sectors \
                     (boot + {bitmap_sects} bitmap + 1 root = data_area {data_area}, \
                     vol_end {vol_end})",
                    data_area - drv_offset + 1
                ),
            });
        }

        Ok(FormatGeometry {
            drv_offset,
            total_sects,
            bitmap_sects,
            root_clus: data_area,
            unique_id: compute_unique_id(),
        })
    }

    /// Write the allocation bitmap immediately after the boot sector.
    ///
    /// Bit N tracks sector `drv_offset + bitmap_sects + N`. The last bitmap
    /// sector and the initial root occupy bits 0 and 1 respectively, so the
    /// first byte is `0x03` and every other byte is zero.
    fn write_bitmap<RW: Write + Seek>(
        source: &mut RW,
        geom: &FormatGeometry,
        volume_byte_offset: u64,
    ) -> Result<()> {
        // Clear even a large bitmap in bounded chunks. The first two bits
        // reserve the last bitmap sector and the root directory.
        let mut buffer = [0u8; 8192];
        buffer[0] = 0b11;
        let sectors = u64::try_from(geom.bitmap_sects).map_err(|_| RedSeaError::InvalidField {
            field: "bitmap_sects",
            value: geom.bitmap_sects,
        })?;
        let mut remaining = sectors * SECTOR_SIZE as u64;
        let bitmap_byte_offset = volume_byte_offset
            .checked_add(SECTOR_SIZE as u64)
            .ok_or_else(|| RedSeaError::InvariantViolation {
                message: "bitmap byte offset overflow".into(),
            })?;
        source.seek(SeekFrom::Start(bitmap_byte_offset))?;
        while remaining > 0 {
            let len =
                usize::try_from(remaining.min(buffer.len() as u64)).expect("bounded by buffer");
            source.write_all(&buffer[..len])?;
            buffer[0] = 0;
            remaining -= len as u64;
        }
        Ok(())
    }

    /// Write the one-sector root with a self-record and a self-pointing parent link.
    fn write_root_directory<RW: Write + Seek>(
        source: &mut RW,
        geom: &FormatGeometry,
        volume_byte_offset: u64,
    ) -> Result<()> {
        let root_sector = build_subdir_sector(b".", geom.root_clus, geom.root_clus);

        let root_rel_sector = geom.root_clus.checked_sub(geom.drv_offset).ok_or_else(|| {
            RedSeaError::InvariantViolation {
                message: "root_clus - drv_offset underflow".into(),
            }
        })?;
        let root_rel_u64 =
            u64::try_from(root_rel_sector).map_err(|_| RedSeaError::InvariantViolation {
                message: "root offset negative".into(),
            })?;
        let root_byte_offset = root_rel_u64
            .checked_mul(SECTOR_SIZE as u64)
            .and_then(|b| b.checked_add(volume_byte_offset))
            .ok_or_else(|| RedSeaError::InvariantViolation {
                message: "root byte offset overflow".into(),
            })?;
        source.seek(SeekFrom::Start(root_byte_offset))?;
        source.write_all(&root_sector)?;
        Ok(())
    }

    /// Write the 512-byte boot sector with byte 3 zero and its trailing
    /// signature in place. On a reformat, this is the first write that
    /// reaches the old boot sector.
    fn write_boot_sector_sigless<RW: Write + Seek>(
        source: &mut RW,
        geom: &FormatGeometry,
        volume_byte_offset: u64,
    ) -> Result<()> {
        let boot_sector = build_boot_sector_sigless(
            geom.drv_offset,
            geom.total_sects,
            geom.root_clus,
            geom.bitmap_sects,
            geom.unique_id,
        );
        source.seek(SeekFrom::Start(volume_byte_offset))?;
        source.write_all(&boot_sector)?;
        Ok(())
    }

    /// Write the required `0x88` at byte 3 after the rest of the volume
    /// metadata has been written. See [`Self::format`] for interruption behavior.
    fn write_boot_signature<RW: Write + Seek>(
        source: &mut RW,
        volume_byte_offset: u64,
    ) -> Result<()> {
        let sig_byte_offset =
            volume_byte_offset
                .checked_add(3)
                .ok_or_else(|| RedSeaError::InvariantViolation {
                    message: "volume_byte_offset + 3 overflows u64".into(),
                })?;
        source.seek(SeekFrom::Start(sig_byte_offset))?;
        source.write_all(&[BOOT_SIGNATURE])?;
        Ok(())
    }
}

/// Build the RedSea boot record with its geometry, identifier and trailing
/// `55 AA` signature. The formatter leaves the initial jump and loader bytes
/// empty. [`RedSeaFormatter::format`] publishes the RedSea signature in byte 3
/// with a separate write.
fn build_boot_sector_sigless(
    drv_offset: i64,
    total_sects: i64,
    root_clus: i64,
    bitmap_sects: i64,
    unique_id: i64,
) -> [u8; BOOT_SECTOR_SIZE] {
    let mut buf = [0u8; BOOT_SECTOR_SIZE];
    // Leave byte 3 clear until all metadata writes have succeeded.
    buf[8..16].copy_from_slice(&drv_offset.to_le_bytes());
    buf[16..24].copy_from_slice(&total_sects.to_le_bytes());
    buf[24..32].copy_from_slice(&root_clus.to_le_bytes());
    buf[32..40].copy_from_slice(&bitmap_sects.to_le_bytes());
    buf[40..48].copy_from_slice(&unique_id.to_le_bytes());
    buf[510..512].copy_from_slice(&BOOT_SIGNATURE2.to_le_bytes());
    buf
}

/// Fold a host clock reading into an opaque 64-bit volume identifier.
/// Two formats can produce the same identifier.
fn compute_unique_id() -> i64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos());
    // XOR the high and low halves of the nanosecond count. The on-disk
    // signed field preserves the resulting 64-bit pattern.
    let lo = (nanos & 0xFFFF_FFFF_FFFF_FFFF) as u64;
    let hi = ((nanos >> 64) & 0xFFFF_FFFF_FFFF_FFFF) as u64;
    (lo ^ hi).cast_signed()
}

/// File and directory operations on a writable RedSea volume.
impl<RW: Read + Write + Seek> RedSeaImage<RW> {
    /// Add a file to the root directory. Shortcut for
    /// `add_file_in(root_clus, name, content)`; see `add_file_in` for
    /// full semantics.
    ///
    /// # Errors
    ///
    /// See `add_file_in`.
    pub fn add_file(&mut self, name: &[u8], content: &[u8]) -> Result<()> {
        self.add_file_in(self.boot().root_clus, name, content)
    }

    /// Add a file to the directory at `parent_clus`.
    ///
    /// Stores `content` byte-for-byte. A native archive filename such as
    /// `Main.HC.Z` marks those bytes as an already encoded archive with the
    /// `COMPRESSED` attribute. To encode expanded input during insertion,
    /// use [`Self::add_compressed_file_in_with_parent`].
    ///
    /// A full parent directory grows in place when the next sector is free.
    /// Otherwise the writer relocates it and updates the enclosing entry, or
    /// the boot sector's root pointer if the root itself moved.
    /// To keep using the parent after insertion, obtain its updated cluster
    /// with [`Self::add_file_in_with_parent`].
    /// Growth and insertion are staged together. If a failed commit extended
    /// a short backing, rollback restores existing bytes and metadata, but
    /// the underlying `Write + Seek` interface cannot truncate the unused tail.
    ///
    /// Allocates `max(1, ceil(content.len() / 512))` contiguous sectors,
    /// writes the stored bytes and zero padding, reserves the sectors in the
    /// bitmap, then appends the record. An empty file records size zero and
    /// owns one sector in Paladin. TempleOS disk repair counts zero sectors
    /// for a zero-byte file and can clear that allocation bit.
    ///
    /// ## Write order
    ///
    /// The writer stores the content, reserves its sectors in the bitmap,
    /// then publishes the directory entry. The writer prepares the record
    /// with its first name byte held at zero and clears the successor.
    /// If the successor is in the next sector, it is cleared there first.
    /// The final sector write changes only the entry's first name byte.
    ///
    /// On a direct append, an I/O error after allocation can leave space
    /// reserved without a visible file. If the final directory write
    /// accepts the first name byte before failing, the complete file entry
    /// is already visible. Inspect the directory before retrying.
    ///
    /// ## Size limits
    ///
    /// The content must fit in a single free run after any parent growth.
    /// Fragmentation can prevent allocation even when the volume has enough
    /// free sectors in total.
    ///
    /// ## Duplicate check scope
    ///
    /// Duplicates are checked within the `parent_clus` directory only.
    /// Files with the same name in different directories are legal.
    ///
    /// ## Filename restrictions
    ///
    /// Names must be 1–37 bytes accepted by TempleOS's filename bitmap.
    /// This includes `~` and all bytes from 0x80 through 0xFF. The names
    /// `.` and `..` are reserved for structural directory records.
    ///
    /// # Errors
    ///
    /// Rejects invalid names, live duplicates, conflicting sector ownership,
    /// insufficient contiguous space and arithmetic overflow. Propagates
    /// errors reading or writing the backing storage.
    pub fn add_file_in(&mut self, parent_clus: i64, name: &[u8], content: &[u8]) -> Result<()> {
        self.add_file_in_with_parent(parent_clus, name, content)
            .map(|_| ())
    }

    /// Add a file and return the parent's cluster after any relocation.
    /// If the directory must grow, stage growth and insertion together so an
    /// allocation failure leaves the parent at its original cluster.
    ///
    /// # Errors
    /// See [`Self::add_file_in`] for allocation and I/O errors.
    pub fn add_file_in_with_parent(
        &mut self,
        parent_clus: i64,
        name: &[u8],
        content: &[u8],
    ) -> Result<i64> {
        validate_new_filename(name)?;
        let slot = self.next_creation_slot(parent_clus, name)?;
        if self.append_needs_growth(parent_clus, slot)? {
            return self.with_staged_growth(|img| {
                let parent = img.grow_dir(parent_clus)?;
                img.insert_file_at_slot(parent, slot, name, content)?;
                Ok(parent)
            });
        }
        self.insert_file_at_slot(parent_clus, slot, name, content)?;
        Ok(parent_clus)
    }

    /// Compress the expanded bytes and create a file with the RedSea
    /// `COMPRESSED` attribute. Returns the parent's cluster after any growth.
    /// Use [`crate::compression::z_filename`] to generate a native archive name.
    ///
    /// # Errors
    /// Requires a TempleOS .Z filename. Encoding errors and the allocation,
    /// collision and I/O errors from [`Self::add_file_in`] are propagated.
    pub fn add_compressed_file_in_with_parent(
        &mut self,
        parent_clus: i64,
        name: &[u8],
        expanded: &[u8],
    ) -> Result<i64> {
        validate_new_filename(name)?;
        if !crate::compression::has_z_suffix(name) {
            return Err(RedSeaError::InvariantViolation {
                message:
                    "a compressed file needs a native archive name such as Main.HC.Z or README..Z"
                        .into(),
            });
        }
        let archive = crate::compression::compress(expanded)?;
        self.add_file_in_with_parent(parent_clus, name, &archive)
    }

    fn next_creation_slot(&mut self, parent_clus: i64, name: &[u8]) -> Result<usize> {
        let entries = self.read_dir(parent_clus)?;
        if entries
            .iter()
            .any(|e| !e.attr.is_deleted() && e.name == name)
        {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "entry {:?} already exists in directory at cluster {parent_clus}",
                    String::from_utf8_lossy(name)
                ),
            });
        }
        // read_dir skips slot zero and includes tombstones.
        Ok(entries.len() + 1)
    }

    fn insert_file_at_slot(
        &mut self,
        parent_clus: i64,
        first_free_slot: usize,
        name: &[u8],
        content: &[u8],
    ) -> Result<()> {
        self.insert_file_with(
            parent_clus,
            first_free_slot,
            name,
            content.len() as u64,
            |img, sector| img.write_sectors(sector, &pad_to_sector_multiple(content)),
        )
    }

    fn insert_file_with(
        &mut self,
        parent_clus: i64,
        first_free_slot: usize,
        name: &[u8],
        size: u64,
        write_content: impl FnOnce(&mut Self, i64) -> Result<()>,
    ) -> Result<()> {
        let (target_sector, slot_offset_in_sector) =
            self.locate_dir_slot(parent_clus, first_free_slot)?;

        // Even an empty file owns a sector. Reads of an empty file return
        // immediately without accessing that allocation.
        let sector_count =
            usize::try_from(size.div_ceil(SECTOR_SIZE as u64).max(1)).map_err(|_| {
                RedSeaError::InvariantViolation {
                    message: format!(
                        "file requires more sectors than this host can address ({size} bytes)"
                    ),
                }
            })?;

        // ---- Find a free contiguous run in the bitmap ----
        let mut bitmap = self.read_bitmap()?;
        let (first_bit, allocation) = self.find_free_contiguous_run(&bitmap, sector_count)?;
        let allocated_first_sector = allocation.start;

        // ---- Build the new dir entry (in-memory only) ----
        let content_size_i64 =
            i64::try_from(size).map_err(|_| RedSeaError::InvariantViolation {
                message: format!("content length {size} doesn't fit in i64"),
            })?;
        let mut attributes = attr_raw::ARCHIVE | attr_raw::CONTIGUOUS;
        if crate::compression::has_z_suffix(name) {
            attributes |= attr_raw::COMPRESSED;
        }
        let new_entry =
            build_dir_entry_with_attr(attributes, name, allocated_first_sector, content_size_i64);

        // The bitmap may mark a live sector free. Check the entire parent
        // extent, including extension sectors, before writing content.
        // The entry, bitmap and content writes must also be disjoint.
        let content_end_sector = allocation.end;
        let (parent_first, parent_end) = self.directory_extent(parent_clus)?;
        // Half-open overlap: [a, b) ∩ [c, d) non-empty iff a < d AND c < b.
        if allocated_first_sector < parent_end && parent_first < content_end_sector {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "bitmap returned content range [{allocated_first_sector}, \
                     {content_end_sector}) that overlaps parent directory extent \
                     [{parent_first}, {parent_end}); bitmap likely corrupted"
                ),
            });
        }
        let (bitmap_write_start_sector, bitmap_write_end_sector) =
            bitmap_write_range(self.boot().drv_offset, first_bit, sector_count)?;
        if target_sector >= bitmap_write_start_sector && target_sector < bitmap_write_end_sector {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "internal error: dir-entry target sector {target_sector} \
                     overlaps bitmap write range [{bitmap_write_start_sector}, \
                     {bitmap_write_end_sector})"
                ),
            });
        }
        if allocation.contains(&target_sector) {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "internal error: dir-entry target sector {target_sector} \
                     overlaps content write range [{allocated_first_sector}, \
                     {content_end_sector})"
                ),
            });
        }

        // ---- Step 1: write content ----
        self.check_append_ownership(
            parent_clus,
            target_sector,
            slot_offset_in_sector,
            slice::from_ref(&allocation),
        )?;
        write_content(self, allocated_first_sector)?;

        // ---- Step 2: update bitmap ----
        // Write only the bitmap sectors containing the allocated bits.
        let (committed_start, committed_end) =
            self.commit_bitmap_range(&mut bitmap, first_bit, sector_count, set_bit)?;
        // Confirm the write covered exactly the range checked above.
        debug_assert_eq!(committed_start, bitmap_write_start_sector);
        debug_assert_eq!(committed_end, bitmap_write_end_sector);

        // ---- Step 3: write dir entry (commit) ----
        self.write_appended_entry(target_sector, slot_offset_in_sector, &new_entry)?;

        Ok(())
    }

    /// Create a subdirectory in the root directory. Shortcut for
    /// `mkdir_in(root_clus, name)`; see `mkdir_in` for full semantics.
    /// Returns the new subdirectory's cluster.
    ///
    /// # Errors
    ///
    /// See `mkdir_in`.
    pub fn mkdir(&mut self, name: &[u8]) -> Result<i64> {
        self.mkdir_in(self.boot().root_clus, name)
    }

    /// Create a subdirectory in the directory at `parent_clus`.
    ///
    /// A new directory occupies one sector. Its eight slots hold a self-record,
    /// a parent link, up to five children and a terminator. The parent grows
    /// on demand as described in [`Self::add_file_in`].
    /// As in [`Self::add_file_in`], a failed commit on an extendible short
    /// backing can leave unreferenced bytes after its original end.
    ///
    /// Returns the new subdirectory's cluster (same value that will
    /// appear as `clus` in the parent's new directory entry). Use
    /// [`Self::mkdir_in_with_parent`] to retain the updated parent as well.
    ///
    /// ## Layout of the new subdirectory
    ///
    /// Both structural records have the `DIR` and `CONTIGUOUS` attributes.
    ///
    /// - Slot 0 contains the directory's own name, its cluster and size 512.
    /// - Slot 1 contains `..`, the live parent cluster and size zero. Native
    ///   relocation can leave this stored parent cluster stale.
    /// - Slots 2–7 start zero-filled. The first empty name ends the listing.
    ///
    /// ## Write order
    ///
    /// The writer fills the new directory sector, marks it allocated, then
    /// publishes its parent entry. If the parent has room, this is a direct
    /// append. An I/O error can leave an unreferenced allocation or a visible
    /// entry, as described in [`Self::add_file_in`].
    ///
    /// ## Directory names
    ///
    /// A valid name must be free in `parent_clus`. Ordinary directory
    /// names cannot begin with a dot because TempleOS skips those
    /// directories during recursive enumeration and disk checking.
    ///
    /// # Errors
    ///
    /// Rejects invalid names, live duplicates, conflicting sector ownership,
    /// insufficient space and arithmetic overflow. Propagates I/O errors.
    pub fn mkdir_in(&mut self, parent_clus: i64, name: &[u8]) -> Result<i64> {
        self.mkdir_in_with_parent(parent_clus, name)
            .map(|(_, child)| child)
    }

    /// Create a directory and return `(updated_parent_cluster, child_cluster)`.
    /// Growth and creation are staged together when the parent is full.
    ///
    /// # Errors
    /// See [`Self::mkdir_in`] for allocation and I/O errors.
    pub fn mkdir_in_with_parent(&mut self, parent_clus: i64, name: &[u8]) -> Result<(i64, i64)> {
        validate_destination_name(name, true)?;
        let slot = self.next_creation_slot(parent_clus, name)?;
        if self.append_needs_growth(parent_clus, slot)? {
            return self.with_staged_growth(|img| {
                let parent = img.grow_dir(parent_clus)?;
                let child = img.insert_folder_at_slot(parent, slot, name)?;
                Ok((parent, child))
            });
        }
        let child = self.insert_folder_at_slot(parent_clus, slot, name)?;
        Ok((parent_clus, child))
    }

    fn insert_folder_at_slot(
        &mut self,
        parent_clus: i64,
        first_free_slot: usize,
        name: &[u8],
    ) -> Result<i64> {
        let (target_sector, slot_offset_in_sector) =
            self.locate_dir_slot(parent_clus, first_free_slot)?;

        // ---- Allocate one sector for the subdir ----
        let mut bitmap = self.read_bitmap()?;
        let (first_bit, allocation) = self.find_free_contiguous_run(&bitmap, 1)?;
        let allocated_sector = allocation.start;

        // ---- Build the subdir body + parent entry (in-memory) ----
        let subdir_body = build_subdir_sector(name, allocated_sector, parent_clus);
        let parent_entry = build_dir_entry_with_attr(
            attr_raw::DIR | attr_raw::CONTIGUOUS,
            name,
            allocated_sector,
            SECTOR_SIZE_I64,
        );

        // Check the entire parent extent. The bitmap can incorrectly mark
        // any sector of a multi-sector directory as free.
        let (parent_first, parent_end) = self.directory_extent(parent_clus)?;
        // Half-open overlap: [a, b) ∩ [c, d) non-empty iff a < d AND c < b.
        if allocated_sector < parent_end && parent_first < allocation.end {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "bitmap returned subdir sector {allocated_sector} that overlaps \
                     parent directory extent [{parent_first}, {parent_end}); \
                     bitmap likely corrupted"
                ),
            });
        }
        let (bitmap_write_start_sector, bitmap_write_end_sector) =
            bitmap_write_range(self.boot().drv_offset, first_bit, 1)?;
        if target_sector >= bitmap_write_start_sector && target_sector < bitmap_write_end_sector {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "internal error: parent-entry target sector {target_sector} \
                     overlaps bitmap write range [{bitmap_write_start_sector}, \
                     {bitmap_write_end_sector})"
                ),
            });
        }
        if allocation.contains(&target_sector) {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "internal error: parent-entry target sector {target_sector} \
                     coincides with subdir content sector {allocated_sector}"
                ),
            });
        }

        // ---- Step 1: write subdir body ----
        self.check_append_ownership(
            parent_clus,
            target_sector,
            slot_offset_in_sector,
            slice::from_ref(&allocation),
        )?;
        self.write_sectors(allocated_sector, &subdir_body)?;

        // ---- Step 2: update bitmap ----
        let (committed_start, committed_end) =
            self.commit_bitmap_range(&mut bitmap, first_bit, 1, set_bit)?;
        debug_assert_eq!(committed_start, bitmap_write_start_sector);
        debug_assert_eq!(committed_end, bitmap_write_end_sector);

        // ---- Step 3: write parent dir entry (commit) ----
        self.write_appended_entry(target_sector, slot_offset_in_sector, &parent_entry)?;

        Ok(allocated_sector)
    }

    /// Soft-delete a file in the root directory. Shortcut for
    /// `delete_in(root_clus, name)`; see `delete_in` for full semantics.
    ///
    /// # Errors
    ///
    /// See `delete_in`.
    pub fn delete(&mut self, name: &[u8]) -> Result<()> {
        self.delete_in(self.boot().root_clus, name)
    }

    /// Soft-delete an empty directory in the root.
    ///
    /// Convenience wrapper. See [`Self::rmdir_in`] for the full
    /// contract.
    ///
    /// # Errors
    ///
    /// See `rmdir_in`.
    pub fn rmdir(&mut self, name: &[u8]) -> Result<()> {
        self.rmdir_in(self.boot().root_clus, name)
    }

    /// Rename a file or directory in the root and retain its old record as a tombstone.
    ///
    /// Convenience wrapper. See [`Self::rename_in`] for the full contract.
    ///
    /// # Errors
    ///
    /// See `rename_in`.
    pub fn rename(&mut self, old_name: &[u8], new_name: &[u8]) -> Result<()> {
        self.rename_in(self.boot().root_clus, old_name, new_name)
    }

    /// Rename a file or directory in the root by overwriting its name.
    ///
    /// See [`Self::rename_in_place`] for the in-place operation or
    /// [`Self::rename`] to retain the old name in a deleted record.
    ///
    /// # Errors
    ///
    /// See `rename_in_place`.
    pub fn rename_place(&mut self, old_name: &[u8], new_name: &[u8]) -> Result<()> {
        self.rename_in_place(self.boot().root_clus, old_name, new_name)
    }

    /// Soft-delete a file in the directory at `parent_clus`.
    ///
    /// Sets `DELETED` in the first live entry matching `name` with a single
    /// read-modify-write of its parent sector. The record retains its other
    /// attributes, name bytes, starting cluster, size and modification time.
    /// [`Self::read_dir`] exposes that record. Default path lookup skips it.
    ///
    /// Paladin retains the file data and its bitmap allocation. New entries
    /// are appended, so a later file can reuse the name in a different slot.
    /// TempleOS sets the same flag, then releases the file's sectors for
    /// reuse. Its `RedSeaDirNew` can independently overwrite the deleted slot
    /// with a new entry of any valid name. See `REDSEA-SPEC.md` §6.2.
    ///
    /// Use [`Self::rmdir_in`] for an empty directory or
    /// [`Self::rmdir_recursive_in`] for a directory and its descendants.
    ///
    /// # Errors
    ///
    /// Rejects invalid names, missing entries, directory targets and record sectors
    /// that the live parent does not exclusively own. Propagates read and write errors.
    pub fn delete_in(&mut self, parent_clus: i64, name: &[u8]) -> Result<()> {
        // ---- Input validation ----
        validate_filename(name)?;

        // A deleted record can precede a live file with the same name.
        let parent_entries = self.read_dir(parent_clus)?;
        let (slot_in_vec, target_entry) = parent_entries
            .iter()
            .enumerate()
            .find(|(_, e)| e.name == name && !e.attr.is_deleted())
            .ok_or_else(|| RedSeaError::InvariantViolation {
                message: format!(
                    "entry {:?} not found in directory at cluster {parent_clus}",
                    String::from_utf8_lossy(name)
                ),
            })?;

        if target_entry.attr.is_dir() {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "cannot delete directory {:?} via delete_in: use rmdir_in for an \
                     empty directory or rmdir_recursive_in for a subtree",
                    String::from_utf8_lossy(name)
                ),
            });
        }

        let slot_idx = slot_in_vec + 1;
        let (target_sector, slot_offset_in_sector) = self.locate_dir_slot(parent_clus, slot_idx)?;
        let record = DirectoryWrite::new(parent_clus, target_sector, 1)?;
        self.check_allocation_ownership(&[], &mut [record])?;

        // Only the DELETED bit changes in the 64-byte record.
        let mut sector_buf = self.read_sectors(target_sector, 1)?;
        let attr_bytes_start = slot_offset_in_sector;
        let old_attr = u16::from_le_bytes([
            sector_buf[attr_bytes_start],
            sector_buf[attr_bytes_start + 1],
        ]);
        // The attributes should still match the entry returned by `read_dir`.
        debug_assert_eq!(
            old_attr,
            target_entry.attr.raw(),
            "attr byte drift between read_dir and delete_in RMW"
        );
        let new_attr = old_attr | attr_raw::DELETED;
        sector_buf[attr_bytes_start..attr_bytes_start + 2].copy_from_slice(&new_attr.to_le_bytes());
        self.write_sectors(target_sector, &sector_buf)?;

        Ok(())
    }

    /// Soft-delete a named empty directory in the directory at `parent_clus`.
    ///
    /// Sets `DELETED` in the target's parent entry. The directory body and
    /// its bitmap allocation are preserved, as for file deletion in [`Self::delete_in`].
    /// The boot root has no parent entry to delete.
    ///
    /// A directory is empty when it has no live children besides the structural
    /// `..` entry. Deleted child records do not prevent removal. To remove a
    /// subtree, use [`Self::rmdir_recursive_in`], which marks descendants first.
    ///
    /// # Errors
    ///
    /// Rejects invalid names, missing or nonempty directories, file targets,
    /// and record sectors that the live parent does not exclusively own.
    /// Propagates directory read and sector I/O errors.
    pub fn rmdir_in(&mut self, parent_clus: i64, name: &[u8]) -> Result<()> {
        // ---- Input validation ----
        validate_filename(name)?;

        // ---- Find the live target entry in the parent ----
        let parent_entries = self.read_dir(parent_clus)?;
        let (slot_in_vec, target_entry) = parent_entries
            .iter()
            .enumerate()
            .find(|(_, e)| e.name == name && !e.attr.is_deleted())
            .ok_or_else(|| RedSeaError::InvariantViolation {
                message: format!(
                    "entry {:?} not found in directory at cluster {parent_clus}",
                    String::from_utf8_lossy(name)
                ),
            })?;
        let target = target_entry.clone();

        // ---- Verify target is a directory ----
        if !target.attr.is_dir() {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "cannot rmdir non-directory {:?}: use delete_in for files",
                    String::from_utf8_lossy(name)
                ),
            });
        }

        // ---- Verify the directory is empty ----
        // read_dir skips the self-entry. Exclude the parent link and deleted slots.
        let children = self.read_dir(target.clus)?;
        let live_child_count = children
            .iter()
            .filter(|e| !e.attr.is_deleted() && e.name.as_slice() != b"..")
            .count();
        if live_child_count > 0 {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "cannot rmdir {:?}: directory contains {live_child_count} \
                     live entries; delete them first",
                    String::from_utf8_lossy(name)
                ),
            });
        }

        let slot_idx = slot_in_vec + 1;
        let (target_sector, slot_offset) = self.locate_dir_slot(parent_clus, slot_idx)?;
        let record = DirectoryWrite::new(parent_clus, target_sector, 1)?;
        self.check_allocation_ownership(&[], &mut [record])?;
        let mut sector_buf = self.read_sectors(target_sector, 1)?;
        let old_attr = u16::from_le_bytes([sector_buf[slot_offset], sector_buf[slot_offset + 1]]);
        debug_assert_eq!(
            old_attr,
            target.attr.raw(),
            "attr byte drift between read_dir and rmdir_in RMW"
        );
        let new_attr = old_attr | attr_raw::DELETED;
        sector_buf[slot_offset..slot_offset + 2].copy_from_slice(&new_attr.to_le_bytes());
        self.write_sectors(target_sector, &sector_buf)?;

        Ok(())
    }

    /// Count live children of a directory, excluding the `..` pseudo-entry.
    ///
    /// The GUI deletion dialog uses the same emptiness rule as [`Self::rmdir_in`].
    /// Deleted records remain available through [`Self::read_dir`].
    ///
    /// # Errors
    ///
    /// Propagates directory read errors, including invalid clusters and I/O failures.
    pub fn count_live_children(&mut self, dir_clus: i64) -> Result<usize> {
        let entries = self.read_dir(dir_clus)?;
        Ok(entries
            .iter()
            .filter(|e| !e.attr.is_deleted() && e.name.as_slice() != b"..")
            .count())
    }

    /// Recursively soft-delete a directory in the root.
    /// Convenience wrapper for [`Self::rmdir_recursive_in`].
    ///
    /// # Errors
    /// See `rmdir_recursive_in`.
    pub fn rmdir_recursive(&mut self, name: &[u8]) -> Result<()> {
        self.rmdir_recursive_in(self.boot().root_clus, name)
    }

    /// Rename a file or directory by overwriting its existing name.
    ///
    /// Keeps the same slot and allocation. For a directory, the parent record
    /// and the directory's own name in slot zero are staged together. A failed
    /// write or flush triggers rollback. After successful rollback the original
    /// name can be used to retry. If rollback fails, the mount blocks further
    /// writes. RedSea has no journal for recovery after power loss.
    ///
    /// An unchanged, valid filename is a no-op in a live parent. Directory destinations must
    /// start with a byte other than `.`. Use [`Self::rename_in`] to retain
    /// the original name in a tombstone.
    ///
    /// # Errors
    /// - `InvariantViolation` for a structural source name, invalid destination
    ///   name, missing target, name collision, or a record without exclusive live ownership
    /// - Propagates I/O errors from sector reads/writes
    pub fn rename_in_place(
        &mut self,
        parent_clus: i64,
        old_name: &[u8],
        new_name: &[u8],
    ) -> Result<()> {
        let Some(target) = self.rename_target(parent_clus, old_name, new_name)? else {
            self.live_directory_path(parent_clus)?;
            return Ok(());
        };
        self.with_staged_writes(|staged| {
            let (sector, offset) = staged.locate_dir_slot(parent_clus, target.slot)?;
            staged.check_move_source(parent_clus, sector, &target.entry)?;
            let mut bytes = staged.read_sectors(sector, 1)?;
            let slot = &mut bytes[offset..offset + DIR_ENTRY_SIZE];
            if DirEntry::parse(slot)? != target.entry {
                return Err(RedSeaError::InvariantViolation {
                    message: format!("rename source record changed in directory {parent_clus}"),
                });
            }
            set_record_name(slot, new_name);
            staged.write_sectors(sector, &bytes)?;
            if target.entry.attr.is_dir() {
                staged.update_dir_slots_0_and_1(target.entry.clus, Some(new_name), None)?;
            }
            Ok(())
        })
    }

    /// Rename a live file or directory and retain the old record as a tombstone.
    /// The new record references the same content. Renaming a directory also
    /// updates its self-entry. Directory destinations cannot begin with a dot.
    /// An unchanged, valid name is a no-op.
    ///
    /// Parent growth and all record changes are staged together, with the
    /// same rollback behavior as [`Self::move_between_dirs`]. A successful
    /// rename can relocate a full parent. Call [`Self::rename_in_with_parent`]
    /// to obtain the parent's current cluster.
    ///
    /// # Errors
    /// Rejects invalid names, a missing source, a live destination name
    /// collision or insufficient space for growth. Propagates I/O errors.
    pub fn rename_in(&mut self, parent_clus: i64, old_name: &[u8], new_name: &[u8]) -> Result<()> {
        self.rename_in_with_parent(parent_clus, old_name, new_name)
            .map(|_| ())
    }

    /// Rename with the tombstone and rollback behavior of [`Self::rename_in`].
    /// Returns the parent cluster to use for subsequent edits, including when
    /// appending the new record relocates the directory.
    ///
    /// # Errors
    /// Propagates the same errors as [`Self::rename_in`].
    pub fn rename_in_with_parent(
        &mut self,
        parent_clus: i64,
        old_name: &[u8],
        new_name: &[u8],
    ) -> Result<i64> {
        let Some(target) = self.rename_target(parent_clus, old_name, new_name)? else {
            return Ok(parent_clus);
        };
        self.with_staged_growth(|staged| staged.rename_entry(parent_clus, &target, new_name))
    }

    /// Resolve the live record and check its destination before either rename
    /// implementation touches the directory or grows its parent.
    fn rename_target(
        &mut self,
        parent: i64,
        old_name: &[u8],
        new_name: &[u8],
    ) -> Result<Option<RenameTarget>> {
        validate_nonstructural_name(old_name)?;
        validate_renamed_filename(old_name, new_name)?;
        let unchanged = old_name == new_name;
        if unchanged && !new_name.starts_with(b".") {
            return Ok(None);
        }

        let mut entries = self.read_dir(parent)?;
        let index = entries
            .iter()
            .position(|e| !e.attr.is_deleted() && e.name == old_name);
        // Even an unchanged dotted name needs a lookup to distinguish a file
        // from an existing directory. Neither case should write any bytes.
        validate_directory_prefix(new_name, index.is_some_and(|i| entries[i].attr.is_dir()))?;
        if unchanged {
            return Ok(None);
        }
        let index = index.ok_or_else(|| RedSeaError::InvariantViolation {
            message: format!(
                "entry {:?} not found in directory at cluster {parent}",
                String::from_utf8_lossy(old_name)
            ),
        })?;
        if entries[index].attr.is_dir()
            && (entries[index].clus == parent || entries[index].clus == self.boot().root_clus)
        {
            return Err(RedSeaError::InvariantViolation {
                message: format!("child directory in {parent} points to its parent or the root"),
            });
        }
        if entries
            .iter()
            .any(|e| !e.attr.is_deleted() && e.name == new_name)
        {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "entry {:?} already exists in directory at cluster {parent}",
                    String::from_utf8_lossy(new_name)
                ),
            });
        }
        Ok(Some(RenameTarget {
            slot: index + 1,
            next_slot: entries.len() + 1,
            entry: entries.swap_remove(index),
        }))
    }

    fn rename_entry(
        &mut self,
        mut parent_clus: i64,
        target: &RenameTarget,
        new_name: &[u8],
    ) -> Result<i64> {
        let (source_sector, _) = self.locate_dir_slot(parent_clus, target.slot)?;
        self.check_move_source(parent_clus, source_sector, &target.entry)?;
        // Slot indices survive relocation because growth preserves record order.
        if self.append_needs_growth(parent_clus, target.next_slot)? {
            parent_clus = self.grow_dir(parent_clus)?;
        }

        // Keep the original cluster, size, attributes and timestamp.
        let new_entry = build_renamed_entry(&target.entry, new_name);

        // Stage the destination entry before marking the original deleted.
        let (new_sector, new_offset) = self.locate_dir_slot(parent_clus, target.next_slot)?;
        self.check_append_ownership(parent_clus, new_sector, new_offset, &[])?;
        self.write_appended_entry(new_sector, new_offset, &new_entry)?;

        if target.entry.attr.is_dir() {
            self.update_dir_slots_0_and_1(target.entry.clus, Some(new_name), None)?;
        }

        // Step 2: tombstone the old entry. Same RMW pattern as delete_in.
        let (old_sector, old_offset) = self.locate_dir_slot(parent_clus, target.slot)?;
        let mut sector_buf = self.read_sectors(old_sector, 1)?;
        let old_attr = u16::from_le_bytes([sector_buf[old_offset], sector_buf[old_offset + 1]]);
        // Confirm the attributes still match the source entry before deletion.
        debug_assert_eq!(
            old_attr,
            target.entry.attr.raw(),
            "attr byte drift between read_dir and rename_in tombstone RMW"
        );
        let committed_attr = old_attr | attr_raw::DELETED;
        sector_buf[old_offset..old_offset + 2].copy_from_slice(&committed_attr.to_le_bytes());
        self.write_sectors(old_sector, &sector_buf)?;

        Ok(parent_clus)
    }

    /// Move a file or directory and optionally change its name.
    ///
    /// Within the same directory this delegates to [`Self::rename_in`].
    /// Across parents the writer appends the destination record and marks
    /// the original deleted. File data and the moved directory's contents
    /// remain at their original clusters. The destination parent may grow
    /// or relocate. Use [`Self::move_between_dirs`] to obtain its updated
    /// cluster and for details on rollback after an I/O failure.
    ///
    /// For directory moves, the writer updates `..` in slot 1 to point to
    /// the destination parent and updates the self-record in slot 0 if the
    /// name changed. Children keep their parent links because the moved
    /// directory itself retains its cluster.
    ///
    /// # Errors
    ///
    /// Cross-parent moves require a live source, reachable parents and an
    /// unused destination name. A directory destination name cannot begin
    /// with a dot. The writer rejects moves into the source directory or any
    /// of its descendants by following live entries from the root, even if
    /// stored `..` links are stale. Invalid ancestry, conflicting ownership,
    /// insufficient space or I/O failures also prevent the move.
    pub fn move_in(
        &mut self,
        src_parent_clus: i64,
        src_name: &[u8],
        dst_parent_clus: i64,
        dst_name: &[u8],
    ) -> Result<()> {
        if src_parent_clus == dst_parent_clus {
            return self.rename_in(src_parent_clus, src_name, dst_name);
        }
        self.move_between_dirs(src_parent_clus, src_name, dst_parent_clus, dst_name)?;
        Ok(())
    }

    /// Move an entry between distinct directories, returning the destination's
    /// cluster after the move. A full destination may have to relocate to grow.
    /// Callers holding directory handles can use this result to refresh them.
    ///
    /// Planning leaves the underlying image untouched. If a commit write or
    /// flush fails, the writer attempts to restore the original sectors. After
    /// successful rollback the original directory handles remain valid for a
    /// retry. An expandable backing may retain an unreferenced tail beyond
    /// its previous length. When the backing store cannot report its length,
    /// every sector to be changed must already be readable. If rollback also
    /// fails, the error reports both failures and further writes through this
    /// mount are blocked. RedSea has no journal for recovery after power loss.
    ///
    /// # Errors
    /// Returns an error for identical parents, or for any cross-directory
    /// move failure described by [`Self::move_in`].
    pub fn move_between_dirs(
        &mut self,
        src_parent_clus: i64,
        src_name: &[u8],
        dst_parent_clus: i64,
        dst_name: &[u8],
    ) -> Result<i64> {
        if src_parent_clus == dst_parent_clus {
            return Err(RedSeaError::InvariantViolation {
                message: "cross-directory move requires distinct parents".into(),
            });
        }
        validate_nonstructural_name(src_name)?;
        validate_new_filename(dst_name)?;

        self.with_staged_growth(|staged| {
            staged.move_entry(src_parent_clus, src_name, dst_parent_clus, dst_name)
        })
    }

    fn move_entry(
        &mut self,
        src_parent_clus: i64,
        src_name: &[u8],
        dst_parent_clus: i64,
        dst_name: &[u8],
    ) -> Result<i64> {
        // Find the source entry.
        let src_entries = self.read_dir(src_parent_clus)?;
        let src_idx = src_entries
            .iter()
            .position(|e| e.name == src_name && !e.attr.is_deleted())
            .ok_or_else(|| RedSeaError::InvariantViolation {
                message: format!(
                    "entry {:?} not found in directory at cluster {src_parent_clus}",
                    String::from_utf8_lossy(src_name)
                ),
            })?;
        let target = src_entries[src_idx].clone();
        validate_directory_prefix(dst_name, target.attr.is_dir())?;
        let src_slot_idx = src_idx + 1;

        // Only a directory has a self-record and parent link to update.
        let target_is_dir = target.attr.is_dir();
        let target_clus = target.clus;

        let cycle_error = || RedSeaError::InvariantViolation {
            message: format!(
                "cannot move directory {:?} into itself or its descendant \
                 at cluster {dst_parent_clus} (would create cycle)",
                String::from_utf8_lossy(src_name)
            ),
        };
        if target_is_dir && self.is_ancestor_or_self(dst_parent_clus, target_clus)? {
            return Err(cycle_error());
        }

        // Check for a live name collision in the destination directory.
        let dst_entries = self.read_dir(dst_parent_clus)?;
        if dst_entries
            .iter()
            .any(|e| e.name == dst_name && !e.attr.is_deleted())
        {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "entry {:?} already exists in directory at cluster {dst_parent_clus}",
                    String::from_utf8_lossy(dst_name)
                ),
            });
        }

        // A relocated source's old sector can still look like the original directory.
        // Establish ownership before destination growth can reclaim that sector.
        let (src_sector, src_offset) = self.locate_dir_slot(src_parent_clus, src_slot_idx)?;
        self.check_move_source(src_parent_clus, src_sector, &target)?;

        // Only the destination needs an additional slot. Its cluster can
        // change during growth, so use the returned cluster for all links.
        let dst_first_free = dst_entries.len() + 1;
        let mut dst_parent_clus = dst_parent_clus;
        if self.append_needs_growth(dst_parent_clus, dst_first_free)? {
            dst_parent_clus = self.grow_dir(dst_parent_clus)?;
        }

        // Build new entry with preserved attr/clus/size/datetime.
        let new_entry = build_renamed_entry(&target, dst_name);

        // Stage the new entry at its destination.
        let (dst_sector, dst_offset) = self.locate_dir_slot(dst_parent_clus, dst_first_free)?;
        self.check_append_ownership(dst_parent_clus, dst_sector, dst_offset, &[])?;
        self.write_appended_entry(dst_sector, dst_offset, &new_entry)?;

        // The parent link and self-name share the moved directory's first
        // sector. Record both changes together before tombstoning the source.
        if target_is_dir {
            let rename = if src_name == dst_name {
                None
            } else {
                Some(dst_name)
            };
            self.update_dir_slots_0_and_1(target_clus, rename, Some(dst_parent_clus))?;
        }

        // Tombstone the original entry, retaining its other metadata.
        let mut sector_buf = self.read_sectors(src_sector, 1)?;
        let old_attr = u16::from_le_bytes([sector_buf[src_offset], sector_buf[src_offset + 1]]);
        // Confirm the source attributes before marking the record deleted.
        debug_assert_eq!(
            old_attr,
            target.attr.raw(),
            "attr byte drift between read_dir and move_in tombstone RMW"
        );
        let committed_attr = old_attr | attr_raw::DELETED;
        sector_buf[src_offset..src_offset + 2].copy_from_slice(&committed_attr.to_le_bytes());
        self.write_sectors(src_sector, &sector_buf)?;

        Ok(dst_parent_clus)
    }
    /// Set or clear bits `[first_bit, first_bit + count)` in `bitmap` and write
    /// the minimal range of bitmap sectors containing a changed bit
    /// back to disk. Returns `(bitmap_write_start_sector,
    /// bitmap_write_end_sector)` as a half-open range `[start, end)` —
    /// the absolute sector range touched, so callers can do collision
    /// checks against the returned range.
    ///
    /// A run that stays within one 4096-bit bitmap sector writes one
    /// sector. A run that crosses the 4096-bit boundary writes two or
    /// more, always contiguous.
    ///
    /// `count` must be ≥ 1.
    fn commit_bitmap_range(
        &mut self,
        bitmap: &mut [u8],
        first_bit: usize,
        count: usize,
        update_bit: fn(&mut [u8], usize),
    ) -> Result<(i64, i64)> {
        if count == 0 {
            return Err(RedSeaError::InvariantViolation {
                message: "commit_bitmap_range called with count=0".into(),
            });
        }
        let (bitmap_write_start_sector, bitmap_write_end_sector) =
            bitmap_write_range(self.boot().drv_offset, first_bit, count)?;
        for offset in 0..count {
            update_bit(bitmap, first_bit + offset);
        }
        let first_bitmap_sector_idx = first_bit / (SECTOR_SIZE * 8);
        let affected_bitmap_bytes_start = first_bitmap_sector_idx * SECTOR_SIZE;
        let last_bit = first_bit + count - 1;
        let last_bitmap_sector_idx = last_bit / (SECTOR_SIZE * 8);
        let bitmap_sectors_touched = last_bitmap_sector_idx - first_bitmap_sector_idx + 1;
        let affected_bitmap_bytes_end =
            affected_bitmap_bytes_start + bitmap_sectors_touched * SECTOR_SIZE;
        self.write_sectors(
            bitmap_write_start_sector,
            &bitmap[affected_bitmap_bytes_start..affected_bitmap_bytes_end],
        )?;
        Ok((bitmap_write_start_sector, bitmap_write_end_sector))
    }

    /// Native directory enumeration ends at the first zero name. Appending
    /// must leave room for a successor even when a legacy directory was packed
    /// all the way to the end of its extent.
    fn append_needs_growth(&mut self, parent: i64, slot: usize) -> Result<bool> {
        Ok(slot >= self.directory_capacity(parent)?.saturating_sub(1))
    }

    /// Publish an entry at the current end marker with a reserved successor.
    /// A directory scan stops at the first zero name byte, even if other
    /// bytes in that slot and the following slots are stale.
    fn write_appended_entry(
        &mut self,
        sector: i64,
        offset: usize,
        entry: &[u8; DIR_ENTRY_SIZE],
    ) -> Result<()> {
        let mut body = self.read_sectors(sector, 1)?;
        let next = offset + DIR_ENTRY_SIZE;
        body[offset..next].copy_from_slice(entry);
        // Keep the old end marker visible until the entry and successor
        // are complete, even if a sector write stops after a byte prefix.
        let first_name_byte = offset + NAME_OFFSET;
        body[first_name_byte] = 0;
        if next < SECTOR_SIZE {
            body[next..next + DIR_ENTRY_SIZE].fill(0);
        } else {
            let mut tail = self.read_sectors(sector + 1, 1)?;
            if tail[..DIR_ENTRY_SIZE].iter().any(|&byte| byte != 0) {
                tail[..DIR_ENTRY_SIZE].fill(0);
                self.write_sectors(sector + 1, &tail)?;
            }
        }
        self.write_sectors(sector, &body)?;
        body[first_name_byte] = entry[NAME_OFFSET];
        self.write_sectors(sector, &body)
    }

    /// Compute the absolute sector and byte-within-sector offset where
    /// slot index `slot_idx` lives in the directory starting at
    /// `parent_clus`. Also checks that the slot is within the
    /// directory's currently-allocated size — fails with
    /// "directory full" if not.
    ///
    /// Slot N is at byte offset N * DIR_ENTRY_SIZE within the directory
    /// body; which sector and offset-within-sector that lands on is a
    /// simple div/mod.
    fn locate_dir_slot(&mut self, parent_clus: i64, slot_idx: usize) -> Result<(i64, usize)> {
        let dir_first_sector = self.read_sectors(parent_clus, 1)?;
        let dir_self = DirEntry::parse(&dir_first_sector)?;
        let dir_size_usz =
            usize::try_from(dir_self.size).map_err(|_| RedSeaError::InvariantViolation {
                message: format!(
                    "directory self-entry size {} doesn't fit in usize",
                    dir_self.size
                ),
            })?;
        let max_slots = dir_size_usz / DIR_ENTRY_SIZE;
        if slot_idx >= max_slots {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "directory at cluster {parent_clus} full ({slot_idx} slots used, \
                     {max_slots} max)"
                ),
            });
        }

        let slot_byte_off = slot_idx.checked_mul(DIR_ENTRY_SIZE).ok_or_else(|| {
            RedSeaError::InvariantViolation {
                message: format!("slot {slot_idx} * {DIR_ENTRY_SIZE} overflows usize"),
            }
        })?;
        let slot_sector_idx_usz = slot_byte_off / SECTOR_SIZE;
        let slot_offset_in_sector = slot_byte_off % SECTOR_SIZE;
        let slot_sector_idx_i64 =
            i64::try_from(slot_sector_idx_usz).map_err(|_| RedSeaError::InvariantViolation {
                message: format!("slot sector index {slot_sector_idx_usz} doesn't fit in i64"),
            })?;
        let target_sector = parent_clus
            .checked_add(slot_sector_idx_i64)
            .ok_or_else(|| RedSeaError::InvariantViolation {
                message: format!(
                    "parent_clus {parent_clus} + slot sector idx {slot_sector_idx_i64} \
                     overflows i64"
                ),
            })?;
        Ok((target_sector, slot_offset_in_sector))
    }

    /// Rewrite a directory's self-name and/or parent cluster in one sector.
    /// A stale cluster in a native `..` record is valid.
    fn update_dir_slots_0_and_1(
        &mut self,
        dir_clus: i64,
        new_name: Option<&[u8]>,
        new_dotdot_clus: Option<i64>,
    ) -> Result<()> {
        self.validate_data_cluster(dir_clus, "child directory")?;
        let mut first_sector = self.read_sectors(dir_clus, 1)?;
        Self::validate_parent_slot(dir_clus, &first_sector)?;
        if let Some(parent_clus) = new_dotdot_clus {
            set_parent_cluster(&mut first_sector, parent_clus);
        }
        if let Some(name) = new_name {
            set_record_name(&mut first_sector, name);
        }
        self.write_sectors(dir_clus, &first_sector)
    }

    /// Test membership in the destination's unique live path before any growth
    /// can change the cluster numbers involved in the move.
    fn is_ancestor_or_self(&mut self, dir_clus: i64, target_clus: i64) -> Result<bool> {
        if dir_clus == target_clus || target_clus == self.boot().root_clus {
            return Ok(true);
        }
        Ok(self
            .live_directory_path(dir_clus)?
            .iter()
            .any(|entry| entry.clus == target_clus))
    }

    /// Return the number of slots currently allocated in the directory
    /// at `parent_clus` (i.e., `size / DIR_ENTRY_SIZE`). Used by
    /// `add_file_in` / `mkdir_in` to decide whether a directory has
    /// room for one more entry without having to parse "dir full"
    /// error messages.
    ///
    /// Native directories occupy whole sectors. When inspecting an irregular
    /// size, count only complete 64-byte slots within the declared capacity.
    fn directory_capacity(&mut self, parent_clus: i64) -> Result<usize> {
        let dir_first_sector = self.read_sectors(parent_clus, 1)?;
        let dir_self = DirEntry::parse(&dir_first_sector)?;
        let dir_size_usz =
            usize::try_from(dir_self.size).map_err(|_| RedSeaError::InvariantViolation {
                message: format!(
                    "directory self-entry size {} doesn't fit in usize",
                    dir_self.size
                ),
            })?;
        Ok(dir_size_usz / DIR_ENTRY_SIZE)
    }

    /// Return the absolute sector range `[first, end)` currently
    /// occupied by the directory at `parent_clus`, derived from the
    /// directory's own self-entry size.
    ///
    /// Check allocations against the entire parent directory in case the
    /// bitmap incorrectly marks one of its sectors free.
    ///
    /// TempleOS creates directories in whole sectors. For an irregular stored
    /// size, Paladin reserves the same extent it reads: round up to sectors,
    /// with a minimum of one for the self-record. A declared size of 513 bytes
    /// covers two sectors for collision checks.
    fn directory_extent(&mut self, parent_clus: i64) -> Result<(i64, i64)> {
        let dir_first_sector = self.read_sectors(parent_clus, 1)?;
        let dir_self = DirEntry::parse(&dir_first_sector)?;
        if dir_self.size < 0 {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "directory at cluster {parent_clus} has negative size {} \
                     (volume corrupt?)",
                    dir_self.size
                ),
            });
        }
        let size_usz =
            usize::try_from(dir_self.size).map_err(|_| RedSeaError::InvariantViolation {
                message: format!("directory size {} doesn't fit in usize", dir_self.size),
            })?;
        // Match the reader's rounded sector count. Even with an irregular
        // zero capacity, the self-record occupies one sector.
        let sector_count_usz = size_usz.div_ceil(SECTOR_SIZE).max(1);
        let sector_count =
            i64::try_from(sector_count_usz).map_err(|_| RedSeaError::InvariantViolation {
                message: format!("directory sector count {sector_count_usz} doesn't fit in i64"),
            })?;
        let end = parent_clus.checked_add(sector_count).ok_or_else(|| {
            RedSeaError::InvariantViolation {
                message: format!(
                    "parent_clus {parent_clus} + sector_count {sector_count} \
                     overflows i64"
                ),
            }
        })?;
        Ok((parent_clus, end))
    }

    /// Grow the directory at `parent_clus` by one sector in place. The next
    /// sector must be inside the volume, marked free, and free of live owners.
    /// [`Self::grow_dir`] handles relocation when the directory reaches the
    /// volume end or the next bitmap bit is set.
    ///
    /// ## Staging and publication
    ///
    /// Public operations stage growth with the rest of the edit. Commit
    /// replays the staged changes in order.
    ///
    /// 1. Zero the new sector so its first slot terminates the listing.
    /// 2. Reserve the sector in the bitmap.
    /// 3. Increase the self-entry's size and refresh a subdirectory's `..`.
    /// 4. For a subdirectory, update its size in the live parent record.
    ///
    /// A staging failure discards the edit. If a commit write or flush fails,
    /// successful rollback restores the original metadata and directory handles.
    /// An extended backing may retain an unused tail. See [`Self::move_between_dirs`]
    /// for the recovery contract.
    ///
    /// Power loss during publication or a failed rollback can leave the new
    /// sector allocated outside the recorded extent or the parent size stale.
    /// TempleOS disk checking uses the parent size to account for sectors.
    ///
    /// # Errors
    ///
    /// - `InvariantViolation` for a blocked sector, invalid directory links,
    ///   conflicting ownership, or a size or address overflow.
    /// - Propagates read/write errors from the underlying source.
    #[allow(clippy::too_many_lines)]
    fn try_extend_dir_in_place(&mut self, parent_clus: i64) -> Result<()> {
        // ---- Read current dir self-entry ----
        let dir_first_sector = self.read_sectors(parent_clus, 1)?;
        let dir_self = DirEntry::parse(&dir_first_sector)?;
        let current_size_i64 = dir_self.size;
        if current_size_i64 < 0 {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "directory at cluster {parent_clus} has negative size \
                     {current_size_i64}; cannot extend"
                ),
            });
        }
        // Round up as the reader does. For example, a 513-byte directory
        // occupies two sectors. A zero-size directory still has a header sector.
        let current_size_usz =
            usize::try_from(current_size_i64).map_err(|_| RedSeaError::InvariantViolation {
                message: format!("directory size {current_size_i64} doesn't fit in usize"),
            })?;
        let current_sector_count_usz = current_size_usz.div_ceil(SECTOR_SIZE).max(1);
        let current_sector_count_i64 = i64::try_from(current_sector_count_usz).map_err(|_| {
            RedSeaError::InvariantViolation {
                message: format!("dir sector count {current_sector_count_usz} doesn't fit in i64"),
            }
        })?;
        let next_sector = parent_clus
            .checked_add(current_sector_count_i64)
            .ok_or_else(|| RedSeaError::InvariantViolation {
                message: format!(
                    "parent_clus {parent_clus} + sector count {current_sector_count_i64} \
                     overflows i64"
                ),
            })?;

        // ---- Volume-end check ----
        let volume_end = self.boot().volume_end();
        if next_sector >= volume_end {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "directory at cluster {parent_clus} cannot extend in place: \
                     next sector {next_sector} is at or past volume_end {volume_end}"
                ),
            });
        }

        // ---- Bitmap check: is next_sector free? ----
        // The final bitmap sector is the origin of bitmap addresses.
        let mut bitmap = self.read_bitmap()?;
        let bit_offset_base = self.bitmap_offset_base()?;
        let next_sector_bit = next_sector.checked_sub(bit_offset_base).ok_or_else(|| {
            RedSeaError::InvariantViolation {
                message: format!(
                    "next_sector {next_sector} - bit_offset_base {bit_offset_base} \
                     underflows (sector is in pre-bitmap reserved region, unexpected)"
                ),
            }
        })?;
        let next_bit_usz =
            usize::try_from(next_sector_bit).map_err(|_| RedSeaError::InvariantViolation {
                message: format!("next_sector_bit {next_sector_bit} doesn't fit in usize"),
            })?;
        let byte_idx = next_bit_usz / 8;
        let bit_in_byte = next_bit_usz % 8;
        if byte_idx >= bitmap.len() {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "bitmap byte index {byte_idx} out of range (len {})",
                    bitmap.len()
                ),
            });
        }
        let bit_set = (bitmap[byte_idx] >> bit_in_byte) & 1 == 1;
        if bit_set {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "directory at cluster {parent_clus} cannot extend in place: \
                     next sector {next_sector} is already allocated; caller \
                     should fall back to relocation via `grow_dir`"
                ),
            });
        }

        // ---- Compute new size (in bytes) ----
        let new_size_i64 = current_size_i64
            .checked_add(SECTOR_SIZE_I64)
            .ok_or_else(|| RedSeaError::InvariantViolation {
                message: "new dir size overflows i64".into(),
            })?;

        let enclosing = if parent_clus == self.boot().root_clus {
            None
        } else {
            Some(self.growth_parent_record(parent_clus, &dir_first_sector)?)
        };

        // ---- Step 1: zero the new sector ----
        let mut metadata = vec![DirectoryWrite::new(parent_clus, parent_clus, 1)?];
        if let Some(record) = &enclosing {
            metadata.push(DirectoryWrite::new(record.parent, record.sector, 1)?);
        }
        self.check_allocation_ownership(
            slice::from_ref(&(next_sector..next_sector + 1)),
            &mut metadata,
        )?;
        let zeros = [0u8; SECTOR_SIZE];
        self.write_sectors(next_sector, &zeros)?;

        // ---- Step 2: flip bitmap bit for new sector ----
        let (_committed_start, _committed_end) =
            self.commit_bitmap_range(&mut bitmap, next_bit_usz, 1, set_bit)?;

        // ---- Step 3: RMW self-entry size in dir's first sector ----
        let mut first_sector_buf = dir_first_sector;
        first_sector_buf[SIZE_OFFSET..SIZE_OFFSET + 8].copy_from_slice(&new_size_i64.to_le_bytes());
        if let Some(record) = &enclosing {
            set_parent_cluster(&mut first_sector_buf, record.parent);
        }
        self.write_sectors(parent_clus, &first_sector_buf)?;

        // ---- Step 4: RMW parent's entry size (subdirs only) ----
        if let Some(record) = enclosing {
            let mut sector = self.read_sectors(record.sector, 1)?;
            let size_start = record.offset + SIZE_OFFSET;
            sector[size_start..size_start + 8].copy_from_slice(&new_size_i64.to_le_bytes());
            self.write_sectors(record.sector, &sector)?;
        }

        Ok(())
    }

    /// Grow the directory by one sector. Return its cluster after growth,
    /// which can change if the next sector is occupied or beyond the volume.
    /// Callers must use the returned cluster to access the updated directory.
    ///
    /// # Errors
    ///
    /// Propagates I/O errors, inconsistent metadata and allocation failures
    /// when neither in-place extension nor relocation can provide space.
    fn grow_dir(&mut self, dir_clus: i64) -> Result<i64> {
        // Try in-place first.
        match self.try_extend_dir_in_place(dir_clus) {
            Ok(()) => Ok(dir_clus),
            Err(RedSeaError::InvariantViolation { message })
                if message.contains("cannot extend in place") =>
            {
                // Root relocation updates the boot record instead of a parent entry.
                if dir_clus == self.boot().root_clus {
                    self.relocate_root_and_grow()
                } else {
                    self.relocate_dir_and_grow(dir_clus)
                }
            }
            Err(other) => Err(other),
        }
    }

    /// Resolve the enclosing record through the live tree before repairing slot 1.
    fn growth_parent_record(&mut self, child: i64, first_sector: &[u8]) -> Result<ParentRecord> {
        Self::validate_parent_slot(child, first_sector)?;
        let (parent, slot) = self.live_parent_slot(child)?;
        let (sector, offset) = self.locate_dir_slot(parent, slot)?;
        Ok(ParentRecord {
            parent,
            sector,
            offset,
        })
    }

    /// Prepare all immediate children's parent links from the original sectors.
    /// Once they pass validation, reserve and write the new directory before
    /// publishing any child link to it. Root and subdirectory growth share this order.
    fn write_relocated_directory(
        &mut self,
        bitmap: &mut [u8],
        new_first_bit: usize,
        new_parent_clus: i64,
        new_body: &[u8],
        children: &[DirEntry],
    ) -> Result<()> {
        let mut child_updates = Vec::new();
        for child in children.iter().filter(|entry| entry.is_live_child_dir()) {
            self.validate_data_cluster(child.clus, "child directory")?;
            let mut child_first = self.read_sectors(child.clus, 1)?;
            Self::validate_parent_slot(child.clus, &child_first)?;
            set_parent_cluster(&mut child_first, new_parent_clus);
            child_updates.push((child.clus, child_first));
        }

        self.commit_bitmap_range(bitmap, new_first_bit, new_body.len() / SECTOR_SIZE, set_bit)?;
        self.write_sectors(new_parent_clus, new_body)?;
        for (cluster, first_sector) in child_updates {
            self.write_sectors(cluster, &first_sector)?;
        }
        Ok(())
    }

    /// Find a free contiguous run and verify ownership of the old extent,
    /// new allocation, enclosing record and child links. Returns `(new_first_bit,
    /// new_first_sector, old_first_bit)` for reservation and release.
    ///
    /// `enclosing` identifies the live parent record of a subdirectory.
    /// The root has no enclosing record. Compare extents independently of
    /// the bitmap in case a live sector's allocation bit is clear.
    ///
    /// # Errors
    ///
    /// - Propagates from `find_free_contiguous_run` if no free run
    ///   of the required length exists (volume too fragmented).
    /// - `InvariantViolation` if new extent overlaps `[dir_clus,
    ///   dir_clus + old_sector_count)`.
    /// - `InvariantViolation` if new extent overlaps the parent's
    ///   computed extent for a subdirectory.
    /// - `InvariantViolation` for competing live ownership of rewritten sectors or size overflow.
    fn find_and_validate_relocation_target(
        &mut self,
        bitmap: &[u8],
        ext: &GrowExtent,
        dir_clus: i64,
        enclosing: Option<&ParentRecord>,
        children: &[DirEntry],
    ) -> Result<(usize, i64, usize)> {
        let (new_first_bit, allocation) =
            self.find_free_contiguous_run(bitmap, ext.new_sector_count_usz)?;
        let new_first_sector = allocation.start;
        let new_end_sector = allocation.end;

        // Keep the original directory intact until the new extent is published.
        let old_end_sector = dir_clus
            .checked_add(ext.old_sector_count_i64)
            .ok_or_else(|| RedSeaError::InvariantViolation {
                message: "old extent end overflow".into(),
            })?;
        if new_first_sector < old_end_sector && dir_clus < new_end_sector {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "directory relocation range [{new_first_sector}, {new_end_sector}) \
                     overlaps the old directory extent [{dir_clus}, {old_end_sector}), \
                     indicating a likely allocation bitmap error"
                ),
            });
        }

        // Only subdirectories have an enclosing parent extent.
        if let Some(record) = enclosing {
            let (parent_first, parent_end) = self.directory_extent(record.parent)?;
            if new_first_sector < parent_end && parent_first < new_end_sector {
                return Err(RedSeaError::InvariantViolation {
                    message: format!(
                        "directory relocation range [{new_first_sector}, {new_end_sector}) \
                         overlaps parent extent [{parent_first}, {parent_end}), \
                         indicating a likely allocation bitmap error"
                    ),
                });
            }
        }

        // Both extents must remain reserved while parent and child pointers
        // are being switched. Validate the old allocation before any write.
        let bit_base = self.bitmap_offset_base()?;
        let old_first_bit =
            usize::try_from(dir_clus - bit_base).map_err(|_| RedSeaError::InvariantViolation {
                message: format!("directory cluster {dir_clus} outside bitmap"),
            })?;
        let old_end_bit = usize::try_from(old_end_sector - bit_base).map_err(|_| {
            RedSeaError::InvariantViolation {
                message: format!("directory end {old_end_sector} outside bitmap"),
            }
        })?;
        if !(old_first_bit..old_end_bit).all(|bit| {
            bitmap
                .get(bit / 8)
                .is_some_and(|byte| byte & (1 << (bit % 8)) != 0)
        }) {
            return Err(RedSeaError::InvariantViolation {
                message: format!("directory at cluster {dir_clus} includes unallocated sectors"),
            });
        }
        let mut metadata = vec![DirectoryWrite::new(
            dir_clus,
            dir_clus,
            ext.old_sector_count_i64,
        )?];
        if let Some(record) = enclosing {
            metadata.push(DirectoryWrite::new(record.parent, record.sector, 1)?);
        }
        for child in children.iter().filter(|entry| entry.is_live_child_dir()) {
            metadata.push(DirectoryWrite::new(child.clus, child.clus, 1)?);
        }
        self.check_allocation_ownership(&[allocation], &mut metadata)?;
        Ok((new_first_bit, new_first_sector, old_first_bit))
    }

    /// Relocate the directory at `dir_clus` to a free contiguous run
    /// of `current_sector_count + 1` sectors. Returns the directory's
    /// new cluster.
    ///
    /// Used when the next sector is allocated or beyond the volume.
    ///
    /// ## Staging order
    ///
    /// 1. Reject the root, which uses [`Self::relocate_root_and_grow`].
    /// 2. Read the self-entry size and locate the enclosing record from the boot root.
    /// 3. Read the list of children, find a free run, and check sector ownership.
    /// 4. Read the old body.
    /// 5. Build new body: old + one zero sector, with patched
    ///    self-entry (cluster and size) and the live parent cluster in slot 1.
    /// 6. Validate and prepare each immediate child's slot-1 parent link.
    /// 7. Reserve the new extent, write the new body, then write the child links.
    /// 8. Update parent's entry for this dir (clus + size).
    /// 9. Release the old extent.
    ///
    /// ## `..` cascade depth
    ///
    /// Only immediate subdirectories need a new `..` link. More distant
    /// descendants still have the same parent clusters.
    ///
    /// ## Publication and recovery
    ///
    /// Public operations commit the staged writes in order, releasing the old
    /// extent only after the parent record and every immediate child's `..`
    /// point to the new copy. A staging failure discards the changes. A commit
    /// or flush error triggers rollback as described in [`Self::move_between_dirs`].
    /// Power loss during publication or a failed rollback can leave both extents
    /// allocated and some child links pointing to the old copy.
    ///
    /// ## Errors
    ///
    /// - `InvariantViolation` if `dir_clus` is the root cluster.
    /// - `InvariantViolation` if the directory or a live directory child has
    ///   an invalid self record or lacks a live `..` record in slot 1.
    /// - `InvariantViolation` if no free contiguous run of the
    ///   required size exists (volume full / too fragmented).
    /// - `InvariantViolation` (defensive) if the new location would
    ///   overlap either the old extent or the parent's extent. Both
    ///   indicate bitmap corruption.
    /// - Propagates read/write I/O errors.
    fn relocate_dir_and_grow(&mut self, dir_clus: i64) -> Result<i64> {
        let root_clus = self.boot().root_clus;
        if dir_clus == root_clus {
            return Err(RedSeaError::InvariantViolation {
                message: "root directory relocation requires updating root_clus \
                          in the boot sector"
                    .into(),
            });
        }

        // Read the directory's size and verify its enclosing record before allocating.
        let dir_first_sector = self.read_sectors(dir_clus, 1)?;
        let dir_self = DirEntry::parse(&dir_first_sector)?;
        let current_size_i64 = dir_self.size;
        if current_size_i64 < 0 {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "directory at cluster {dir_clus} has negative size \
                     {current_size_i64}; cannot relocate"
                ),
            });
        }

        let enclosing = self.growth_parent_record(dir_clus, &dir_first_sector)?;

        // ---- Compute old + new extents ----
        let ext = compute_grow_extent(current_size_i64)?;

        // ---- Find free run + run pre-flight overlap checks ----
        let mut bitmap = self.read_bitmap()?;
        let children = self.read_dir(dir_clus)?;
        let (new_first_bit, new_first_sector, old_first_bit) = self
            .find_and_validate_relocation_target(
                &bitmap,
                &ext,
                dir_clus,
                Some(&enclosing),
                &children,
            )?;

        // ---- Read old body ----
        let old_body = self.read_sectors(dir_clus, ext.old_sector_count_usz)?;

        // ---- Build new body + write it at the new location ----
        let mut new_body = build_relocated_body(
            &old_body,
            ext.new_sector_count_usz,
            new_first_sector,
            ext.new_size_bytes,
        );
        set_parent_cluster(&mut new_body, enclosing.parent);
        self.write_relocated_directory(
            &mut bitmap,
            new_first_bit,
            new_first_sector,
            &new_body,
            &children,
        )?;

        // ---- Step 8: update parent's entry for this dir ----
        // Both `clus` and `size` fields change. Name, attr, datetime
        // are preserved — this is a move-with-grow, not a rename.
        let mut parent_sector_buf = self.read_sectors(enclosing.sector, 1)?;
        let clus_start = enclosing.offset + CLUS_OFFSET;
        let size_start = enclosing.offset + SIZE_OFFSET;
        parent_sector_buf[clus_start..clus_start + 8]
            .copy_from_slice(&new_first_sector.to_le_bytes());
        parent_sector_buf[size_start..size_start + 8]
            .copy_from_slice(&ext.new_size_bytes.to_le_bytes());
        self.write_sectors(enclosing.sector, &parent_sector_buf)?;

        self.commit_bitmap_range(
            &mut bitmap,
            old_first_bit,
            ext.old_sector_count_usz,
            clear_bit,
        )?;

        Ok(new_first_sector)
    }

    /// Rewrite the boot sector's `root_clus` field and update the
    /// in-memory cache during root relocation.
    ///
    /// The `root_clus` field lives at byte offset 24 of the boot
    /// sector (see `boot::parse`). Writes are sector-granular, so we
    /// RMW the entire boot sector, patching only the 8 bytes at offset
    /// 24. All other boot-sector fields (signature bytes, drv_offset,
    /// sects, bitmap_sects, unique_id) are preserved from the read.
    ///
    /// Subsequent steps of the staged edit use the updated root cluster.
    /// The mounted image adopts the staged boot cache when commit succeeds.
    ///
    /// # Errors
    ///
    /// Propagates I/O errors from the boot-sector read/write.
    fn update_boot_root_clus(&mut self, new_root_clus: i64) -> Result<()> {
        // root_clus field is at byte offset 24 (see boot::parse).
        const ROOT_CLUS_OFFSET: usize = 24;
        let boot_sector_idx = self.boot().drv_offset;
        let mut boot_buf = self.read_sectors(boot_sector_idx, 1)?;
        boot_buf[ROOT_CLUS_OFFSET..ROOT_CLUS_OFFSET + 8]
            .copy_from_slice(&new_root_clus.to_le_bytes());
        self.write_sectors(boot_sector_idx, &boot_buf)?;
        // Update the in-memory cache so subsequent operations see the
        // new root without needing to remount.
        self.boot_mut().root_clus = new_root_clus;
        Ok(())
    }

    /// Relocate the root directory to a free contiguous run of
    /// `current_sector_count + 1` sectors. Returns root's new cluster.
    ///
    /// Root growth uses the same allocation and child-link checks as
    /// [`Self::relocate_dir_and_grow`]. The root has no enclosing directory,
    /// so [`Self::update_boot_root_clus`] publishes its new cluster in the
    /// boot record and the staged mount's cache.
    ///
    /// ## `..` cascade
    ///
    /// Update the self-pointing `..` in root slot 1 when present and
    /// the `..` record of each live immediate subdirectory. Grandchildren
    /// still point to the same immediate parent.
    ///
    /// ## Publication and recovery
    ///
    /// Commit reserves the new root before publishing child links, then
    /// switches the boot pointer before releasing the old root. Staging
    /// and rollback follow [`Self::relocate_dir_and_grow`]. Power loss during
    /// publication or a failed rollback can leave both extents allocated.
    ///
    /// # Errors
    ///
    /// - `InvariantViolation` if root's self-entry has negative size.
    /// - `InvariantViolation` if an immediate live directory child has an
    ///   invalid self record or lacks a live `..` record in slot 1.
    /// - `InvariantViolation` if no free contiguous run of required
    ///   size exists.
    /// - `InvariantViolation` (defensive) if the new location overlaps
    ///   root's old extent — indicates bitmap corruption.
    /// - Propagates I/O errors and arithmetic-overflow errors from
    ///   helpers.
    fn relocate_root_and_grow(&mut self) -> Result<i64> {
        let old_root_clus = self.boot().root_clus;

        // ---- Read root's first sector to get size ----
        let root_first_sector = self.read_sectors(old_root_clus, 1)?;
        let root_self = DirEntry::parse(&root_first_sector)?;
        let current_size_i64 = root_self.size;
        if current_size_i64 < 0 {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "root directory at cluster {old_root_clus} has negative \
                     size {current_size_i64}; cannot relocate"
                ),
            });
        }

        // ---- Compute old + new extents ----
        let ext = compute_grow_extent(current_size_i64)?;

        // ---- Find free run + pre-flight overlap check (no parent) ----
        let mut bitmap = self.read_bitmap()?;
        let children = self.read_dir(old_root_clus)?;
        let (new_first_bit, new_first_sector, old_first_bit) = self
            .find_and_validate_relocation_target(
                &bitmap,
                &ext,
                old_root_clus,
                None, // root has no parent
                &children,
            )?;

        // ---- Read old body ----
        let old_body = self.read_sectors(old_root_clus, ext.old_sector_count_usz)?;

        // ---- Build new body + write it at the new location ----
        let mut new_body = build_relocated_body(
            &old_body,
            ext.new_sector_count_usz,
            new_first_sector,
            ext.new_size_bytes,
        );
        // Older Paladin images can have an ordinary child in slot 1.
        // Only a live `..` record needs its cluster changed here.
        if children
            .first()
            .is_some_and(|e| e.name == b".." && e.attr.is_dir() && !e.attr.is_deleted())
        {
            set_parent_cluster(&mut new_body, new_first_sector);
        }
        self.write_relocated_directory(
            &mut bitmap,
            new_first_bit,
            new_first_sector,
            &new_body,
            &children,
        )?;

        // The boot record locates the root. Retain both allocations until
        // it points to the new directory.
        self.update_boot_root_clus(new_first_sector)?;

        self.commit_bitmap_range(
            &mut bitmap,
            old_first_bit,
            ext.old_sector_count_usz,
            clear_bit,
        )?;

        Ok(new_first_sector)
    }

    /// Return the absolute sector represented by global bitmap bit zero.
    ///
    /// The bitmap spans `drv_offset + 1` through `drv_offset + bitmap_sects`
    /// inclusive. Bit zero reserves that final bitmap sector. Bit N represents
    /// sector `drv_offset + bitmap_sects + N`. On the stock ISO, bit zero
    /// represents sector 97 and bit one represents sector 98, the first data
    /// sector and the start of the root directory.
    ///
    /// # Errors
    ///
    /// `InvariantViolation` if `drv_offset + bitmap_sects` overflows
    /// `i64`. Defensive — `BootSector::parse` already validates both
    /// fields are non-negative.
    fn bitmap_offset_base(&self) -> Result<i64> {
        self.boot()
            .drv_offset
            .checked_add(self.boot().bitmap_sects)
            .ok_or_else(|| RedSeaError::InvariantViolation {
                message: format!(
                    "drv_offset {} + bitmap_sects {} overflows i64",
                    self.boot().drv_offset,
                    self.boot().bitmap_sects
                ),
            })
    }

    /// Find the first clear bitmap run large enough for the request. Return
    /// its starting bitmap bit and the half-open range of absolute sectors.
    /// Reject runs outside the data area or overlapping the root directory.
    /// Before writing, callers also check ownership through live directory
    /// entries. Conversion may reuse sectors owned by its source file.
    fn find_free_contiguous_run(
        &mut self,
        bitmap: &[u8],
        required_count: usize,
    ) -> Result<(usize, Range<i64>)> {
        if required_count == 0 {
            return Err(RedSeaError::InvariantViolation {
                message: "find_free_contiguous_run called with required_count=0".into(),
            });
        }
        let first_bit = find_first_clear_run(bitmap, required_count).ok_or_else(|| {
            RedSeaError::InvariantViolation {
                message: format!(
                    "volume full or too fragmented: no free contiguous run of \
                     {required_count} sector(s) available"
                ),
            }
        })?;
        let first_bit_i64 =
            i64::try_from(first_bit).map_err(|_| RedSeaError::InvariantViolation {
                message: format!("bitmap free bit {first_bit} doesn't fit in i64"),
            })?;
        // Add the bit index to the last bitmap sector to get the absolute sector.
        let bit_offset_base = self.bitmap_offset_base()?;
        let first_sector = bit_offset_base.checked_add(first_bit_i64).ok_or_else(|| {
            RedSeaError::InvariantViolation {
                message: format!(
                    "bit_offset_base {bit_offset_base} + bit {first_bit_i64} overflows i64"
                ),
            }
        })?;
        let required_count_i64 =
            i64::try_from(required_count).map_err(|_| RedSeaError::InvariantViolation {
                message: format!("required_count {required_count} doesn't fit in i64"),
            })?;
        let run_end = first_sector
            .checked_add(required_count_i64)
            .ok_or_else(|| RedSeaError::InvariantViolation {
                message: format!(
                    "first_sector {first_sector} + required_count {required_count_i64} \
                     overflows i64"
                ),
            })?;

        // Defensive: run must start at or after the data area.
        if first_sector < self.boot().data_area() {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "bitmap returned run starting at sector {first_sector} in reserved \
                     region (data_area={})",
                    self.boot().data_area()
                ),
            });
        }
        // Read the root's current size before each allocation. A corrupt
        // bitmap can mark any sector of a multi-sector root free.
        let root_clus = self.boot().root_clus;
        let root_first_sector = self.read_sectors(root_clus, 1)?;
        let root_self = DirEntry::parse(&root_first_sector)?;
        if root_self.size < 0 {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "root self-entry has negative size {} (volume corrupt?)",
                    root_self.size
                ),
            });
        }
        // Protect the entire extent read by Paladin, including a partial final
        // sector or the header sector of an irregular zero-size directory.
        let root_size_usz =
            usize::try_from(root_self.size).map_err(|_| RedSeaError::InvariantViolation {
                message: format!("root size {} doesn't fit in usize", root_self.size),
            })?;
        let root_sector_count_usz = root_size_usz.div_ceil(SECTOR_SIZE).max(1);
        let root_sector_count =
            i64::try_from(root_sector_count_usz).map_err(|_| RedSeaError::InvariantViolation {
                message: format!("root sector count {root_sector_count_usz} doesn't fit in i64"),
            })?;
        let root_end = root_clus.checked_add(root_sector_count).ok_or_else(|| {
            RedSeaError::InvariantViolation {
                message: format!(
                    "root_clus {root_clus} + sector_count {root_sector_count} \
                     overflows i64"
                ),
            }
        })?;
        // Half-open range overlap: [a, b) ∩ [c, d) non-empty iff a < d AND c < b.
        if first_sector < root_end && root_clus < run_end {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "bitmap run [{first_sector}, {run_end}) overlaps root directory \
                     extent [{root_clus}, {root_end}); bitmap likely corrupted"
                ),
            });
        }
        // Defensive: run must not extend past volume_end.
        if run_end > self.boot().volume_end() {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "volume full: free run [{first_sector}, {run_end}) extends past \
                     volume_end {}",
                    self.boot().volume_end()
                ),
            });
        }
        Ok((first_bit, first_sector..run_end))
    }
}

/// Structural entries describe the directory itself and its parent. They
/// can never be user-selected sources or destinations of a mutation.
fn validate_nonstructural_name(name: &[u8]) -> Result<()> {
    if matches!(name, b"." | b"..") {
        return Err(RedSeaError::InvariantViolation {
            message: "cannot modify a structural directory entry (. or ..)".into(),
        });
    }
    Ok(())
}

/// Check the on-disk component shape, including for existing non-native names.
fn validate_filename(name: &[u8]) -> Result<()> {
    validate_nonstructural_name(name)?;
    if name.is_empty() {
        return Err(RedSeaError::InvariantViolation {
            message: "filename must not be empty".into(),
        });
    }
    let max_name_len = DIR_FILENAME_LEN - 1; // leave room for null terminator
    if name.len() > max_name_len {
        return Err(RedSeaError::InvariantViolation {
            message: format!(
                "filename length {} exceeds max {max_name_len} bytes",
                name.len()
            ),
        });
    }
    for (i, &b) in name.iter().enumerate() {
        if b == 0 {
            return Err(RedSeaError::InvariantViolation {
                message: format!("filename contains null byte at position {i}"),
            });
        }
        if b == b'/' {
            return Err(RedSeaError::InvariantViolation {
                message: format!("filename contains '/' at position {i}"),
            });
        }
    }
    Ok(())
}

/// Check newly authored names against `char_bmp_filename` in the stock
/// TempleOS kernel's `StrA.HC`. Each bit represents one filename byte.
fn validate_new_filename(name: &[u8]) -> Result<()> {
    const NATIVE_FILENAME_BITS: [u32; 8] = [
        0,
        0x03FF_73FB,
        0xEFFF_FFFF,
        0x6FFF_FFFF,
        u32::MAX,
        u32::MAX,
        u32::MAX,
        u32::MAX,
    ];
    validate_filename(name)?;
    for (i, &byte) in name.iter().enumerate() {
        if NATIVE_FILENAME_BITS[usize::from(byte / 32)] & (1 << (byte % 32)) == 0 {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "TempleOS filenames cannot contain '{}' (0x{byte:02X} at byte {i})",
                    byte.escape_ascii()
                ),
            });
        }
    }
    Ok(())
}

/// An unchanged record can keep its legacy spelling.
fn validate_renamed_filename(original: &[u8], destination: &[u8]) -> Result<()> {
    if original == destination {
        validate_filename(destination)
    } else {
        validate_new_filename(destination)
    }
}

pub(crate) fn validate_destination_name(name: &[u8], is_dir: bool) -> Result<()> {
    validate_new_filename(name)?;
    validate_directory_prefix(name, is_dir)
}

/// TempleOS omits leading-dot directories from the recursive enumeration
/// used by its disk checker. Apply this check only to destination names.
fn validate_directory_prefix(name: &[u8], is_dir: bool) -> Result<()> {
    if is_dir && name.starts_with(b".") {
        return Err(RedSeaError::InvariantViolation {
            message: format!(
                "directory name {:?} cannot start with a dot because TempleOS disk checking skips these directories",
                String::from_utf8_lossy(name)
            ),
        });
    }
    Ok(())
}

/// Build a 64-byte directory entry with explicit attributes and zero datetime.
fn build_dir_entry_with_attr(attr: u16, name: &[u8], clus: i64, size: i64) -> [u8; DIR_ENTRY_SIZE] {
    debug_assert!(name.len() < DIR_FILENAME_LEN);
    let mut entry = [0u8; DIR_ENTRY_SIZE];
    entry[0..2].copy_from_slice(&attr.to_le_bytes());
    entry[NAME_OFFSET..NAME_OFFSET + name.len()].copy_from_slice(name);
    // name[NAME_OFFSET + name.len()..NAME_OFFSET + DIR_FILENAME_LEN] stays
    // zero (null-terminated padding from the initial array zero-fill).
    entry[CLUS_OFFSET..CLUS_OFFSET + 8].copy_from_slice(&clus.to_le_bytes());
    entry[SIZE_OFFSET..SIZE_OFFSET + 8].copy_from_slice(&size.to_le_bytes());
    // Explicitly write zeros to the datetime field. Redundant with the
    // initial array zero-fill, but documents structural intent: we know
    // there's a datetime field here, we know where it lives, and we are
    // deliberately writing zeros (not leaving the bytes unspecified).
    entry[DATETIME_OFFSET..DATETIME_OFFSET + 8].copy_from_slice(&[0u8; 8]);
    entry
}

/// Install a validated name and clear any padding left by a longer old name.
fn set_record_name(record: &mut [u8], name: &[u8]) {
    let field = &mut record[NAME_OFFSET..NAME_OFFSET + DIR_FILENAME_LEN];
    field.fill(0);
    field[..name.len()].copy_from_slice(name);
}

/// Build a new record for a rename or move. Preserve the source cluster,
/// attributes, size and timestamp, changing only the name.
fn build_renamed_entry(src: &DirEntry, new_name: &[u8]) -> [u8; DIR_ENTRY_SIZE] {
    debug_assert!(new_name.len() < DIR_FILENAME_LEN);
    let mut entry = [0u8; DIR_ENTRY_SIZE];
    entry[0..2].copy_from_slice(&src.attr.raw().to_le_bytes());
    entry[NAME_OFFSET..NAME_OFFSET + new_name.len()].copy_from_slice(new_name);
    entry[CLUS_OFFSET..CLUS_OFFSET + 8].copy_from_slice(&src.clus.to_le_bytes());
    entry[SIZE_OFFSET..SIZE_OFFSET + 8].copy_from_slice(&src.size.to_le_bytes());
    entry[DATETIME_OFFSET..DATETIME_OFFSET + 8].copy_from_slice(&src.datetime);
    entry
}

/// Build the first sector of a new root or subdirectory.
///
/// Slot 0 records `self_clus` and the initial size of one sector. Its
/// name is `.` for root and the directory name for a subdirectory.
/// Slot 1 holds `..` with `parent_clus` and size zero. Root points to
/// itself. Both entries have `DIR | CONTIGUOUS` attributes, and the
/// remainder of the sector is zero.
fn build_subdir_sector(self_name: &[u8], self_clus: i64, parent_clus: i64) -> [u8; SECTOR_SIZE] {
    let mut sector = [0u8; SECTOR_SIZE];
    let dir_attr = attr_raw::DIR | attr_raw::CONTIGUOUS;

    // Slot 0: self-entry. Size = one sector (subdir's current size on disk).
    // The fixed 512-byte sector size fits in the signed directory size field.
    let size_i64 =
        i64::try_from(SECTOR_SIZE).expect("SECTOR_SIZE doesn't fit in i64 (impossible on 64-bit)");
    let self_entry = build_dir_entry_with_attr(dir_attr, self_name, self_clus, size_i64);
    sector[0..DIR_ENTRY_SIZE].copy_from_slice(&self_entry);

    // Slot 1: `..` parent pointer. Size = 0 (structural, not traversed
    // as data).
    let dotdot = build_dir_entry_with_attr(dir_attr, b"..", parent_clus, 0);
    sector[DIR_ENTRY_SIZE..2 * DIR_ENTRY_SIZE].copy_from_slice(&dotdot);

    sector
}

/// Find the first contiguous run of `required` clear bits in `bitmap`,
/// returning the starting bit index. Returns `None` if no such run
/// exists.
///
/// Skip fully allocated bytes. A set bit breaks a run, including one
/// that started in a preceding byte. Callers must request at least one bit.
fn find_first_clear_run(bitmap: &[u8], required: usize) -> Option<usize> {
    debug_assert!(required > 0, "find_first_clear_run requires required > 0");
    let mut run_start: Option<usize> = None;
    let mut run_len: usize = 0;
    for (byte_idx, &byte) in bitmap.iter().enumerate() {
        if byte == 0xFF {
            // Whole byte is set: resets any in-progress run.
            run_start = None;
            run_len = 0;
            continue;
        }
        // At least one clear bit in this byte. Walk bits 0..8.
        for bit in 0..8 {
            let abs_bit = byte_idx * 8 + bit;
            let is_clear = (byte >> bit) & 1 == 0;
            if is_clear {
                if run_start.is_none() {
                    run_start = Some(abs_bit);
                    run_len = 1;
                } else {
                    run_len += 1;
                }
                if run_len >= required {
                    return run_start;
                }
            } else {
                run_start = None;
                run_len = 0;
            }
        }
    }
    None
}

/// Zero-pad `content` to a multiple of `SECTOR_SIZE` bytes, returning
/// an owned buffer. Empty input produces a single zero-filled sector.
///
/// The `write_sectors` primitive requires sector-aligned lengths, so
/// any content written to a volume must pass through this padding
/// step. The tail bytes (padding) are always zero — see
/// `add_file_zeroes_padding_in_content_sector` for the rationale.
fn pad_to_sector_multiple(content: &[u8]) -> Vec<u8> {
    let padded_len = content.len().div_ceil(SECTOR_SIZE).max(1) * SECTOR_SIZE;
    let mut buf = vec![0u8; padded_len];
    buf[..content.len()].copy_from_slice(content);
    buf
}

/// Set the bit at absolute index `bit` in `bitmap`. Panics if `bit` is
/// out of range — caller is responsible for range-checking via
/// `find_first_clear_run` or equivalent.
fn set_bit(bitmap: &mut [u8], bit: usize) {
    bitmap[bit / 8] |= 1u8 << (bit % 8);
}

/// Clear the bit at absolute index `bit` in `bitmap`. Panics if `bit`
/// is out of range. Directory relocation releases the old extent only
/// after publishing the new location.
fn clear_bit(bitmap: &mut [u8], bit: usize) {
    bitmap[bit / 8] &= !(1u8 << (bit % 8));
}

/// Sizes and byte count for a directory being grown by one sector.
/// Produced by `compute_grow_extent` from the directory's
/// current self-entry size.
#[derive(Debug, Clone, Copy)]
struct GrowExtent {
    old_sector_count_usz: usize,
    old_sector_count_i64: i64,
    new_sector_count_usz: usize,
    new_size_bytes: i64,
}

/// Compute sector counts and the new size for a directory relocation.
/// Round up the existing size to a whole number of sectors and reserve
/// at least one sector for the self-record. A 513-byte directory already
/// occupies two sectors and grows to three.
fn compute_grow_extent(current_size_i64: i64) -> Result<GrowExtent> {
    let current_size_usz =
        usize::try_from(current_size_i64).map_err(|_| RedSeaError::InvariantViolation {
            message: format!("dir size {current_size_i64} doesn't fit in usize"),
        })?;
    let old_sector_count_usz = current_size_usz.div_ceil(SECTOR_SIZE).max(1);
    let new_sector_count_usz = old_sector_count_usz + 1;
    let old_sector_count_i64 =
        i64::try_from(old_sector_count_usz).map_err(|_| RedSeaError::InvariantViolation {
            message: format!("old sector count {old_sector_count_usz} doesn't fit in i64"),
        })?;
    let new_sector_count_i64 =
        i64::try_from(new_sector_count_usz).map_err(|_| RedSeaError::InvariantViolation {
            message: format!("new sector count {new_sector_count_usz} doesn't fit in i64"),
        })?;
    let new_size_bytes = new_sector_count_i64
        .checked_mul(SECTOR_SIZE_I64)
        .ok_or_else(|| RedSeaError::InvariantViolation {
            message: "new size overflows i64".into(),
        })?;
    Ok(GrowExtent {
        old_sector_count_usz,
        old_sector_count_i64,
        new_sector_count_usz,
        new_size_bytes,
    })
}

/// Set the cluster field of the directory body's slot-1 parent record.
fn set_parent_cluster(body: &mut [u8], parent: i64) {
    let offset = DIR_ENTRY_SIZE + CLUS_OFFSET;
    body[offset..offset + 8].copy_from_slice(&parent.to_le_bytes());
}

/// Build a directory body for relocation.
///
/// Copies `old_body` into a buffer sized to `new_sector_count * SECTOR_SIZE`,
/// with the trailing bytes zero-padded (those become the new empty
/// sector(s) past the old extent). Patches the self-entry at slot 0
/// so its `clus` field points at `new_first_sector` and its `size`
/// field reports `new_size`.
///
/// The caller updates the parent link in slot 1 separately. All other
/// records and the remaining self-entry fields retain their original bytes.
fn build_relocated_body(
    old_body: &[u8],
    new_sector_count: usize,
    new_first_sector: i64,
    new_size: i64,
) -> Vec<u8> {
    let mut new_body = Vec::with_capacity(new_sector_count * SECTOR_SIZE);
    new_body.extend_from_slice(old_body);
    new_body.resize(new_sector_count * SECTOR_SIZE, 0);
    new_body[CLUS_OFFSET..CLUS_OFFSET + 8].copy_from_slice(&new_first_sector.to_le_bytes());
    new_body[SIZE_OFFSET..SIZE_OFFSET + 8].copy_from_slice(&new_size.to_le_bytes());
    new_body
}

/// Compute the half-open sector range written by `commit_bitmap_range`.
/// Check this range for collisions before changing any sectors.
///
/// `count` must be ≥ 1.
fn bitmap_write_range(drv_offset: i64, first_bit: usize, count: usize) -> Result<(i64, i64)> {
    if count == 0 {
        return Err(RedSeaError::InvariantViolation {
            message: "bitmap_write_range called with count=0".into(),
        });
    }
    let first_bitmap_sector_idx = first_bit / (SECTOR_SIZE * 8);
    let last_bit = first_bit + count - 1;
    let last_bitmap_sector_idx = last_bit / (SECTOR_SIZE * 8);
    let bitmap_sectors_touched = last_bitmap_sector_idx - first_bitmap_sector_idx + 1;
    let bitmap_start =
        drv_offset
            .checked_add(1)
            .ok_or_else(|| RedSeaError::InvariantViolation {
                message: format!("drv_offset {drv_offset} + 1 overflows i64"),
            })?;
    let first_bitmap_sector_idx_i64 =
        i64::try_from(first_bitmap_sector_idx).map_err(|_| RedSeaError::InvariantViolation {
            message: format!(
                "first_bitmap_sector_idx {first_bitmap_sector_idx} doesn't fit in i64"
            ),
        })?;
    let bitmap_write_start_sector = bitmap_start
        .checked_add(first_bitmap_sector_idx_i64)
        .ok_or_else(|| RedSeaError::InvariantViolation {
            message: format!(
                "bitmap_start {bitmap_start} + sector idx {first_bitmap_sector_idx_i64} \
                 overflows i64"
            ),
        })?;
    let bitmap_sectors_touched_i64 =
        i64::try_from(bitmap_sectors_touched).map_err(|_| RedSeaError::InvariantViolation {
            message: format!("bitmap_sectors_touched {bitmap_sectors_touched} doesn't fit in i64"),
        })?;
    let bitmap_write_end_sector = bitmap_write_start_sector
        .checked_add(bitmap_sectors_touched_i64)
        .ok_or_else(|| RedSeaError::InvariantViolation {
            message: "bitmap write range end overflow".into(),
        })?;
    Ok((bitmap_write_start_sector, bitmap_write_end_sector))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::RedSeaImage;
    use std::io::Cursor;

    fn root_children<R: Read + Seek>(img: &mut RedSeaImage<R>) -> Vec<DirEntry> {
        let mut entries = img.root_dir().unwrap().into_iter();
        let parent = entries
            .next()
            .expect("formatted root contains a parent record");
        assert_eq!(parent.name, b"..");
        assert!(parent.attr.is_dir());
        assert!(!parent.attr.is_deleted());
        assert_eq!(parent.clus, img.boot().root_clus);
        entries.collect()
    }

    #[test]
    fn format_produces_mountable_volume() {
        // Smallest plausible volume: 16 sectors total.
        // bitmap_sects = ceil(16/4096) = 1
        // data_area = 0 + 1 + 1 = 2
        // root_clus = 2; volume_end = 16.
        let mut buf = Cursor::new(vec![0u8; 16 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 16, 0, 0).expect("format");

        let data = buf.into_inner();
        let img = RedSeaImage::mount(Cursor::new(data), 0).expect("mount");
        assert_eq!(img.boot().drv_offset, 0);
        assert_eq!(img.boot().sects, 16);
        assert_eq!(img.boot().bitmap_sects, 1);
        assert_eq!(img.boot().root_clus, 2);
        assert_eq!(img.boot().data_area(), 2);
        assert_eq!(img.boot().volume_end(), 16);
    }

    #[test]
    fn formatted_root_is_empty_and_has_correct_self_entry() {
        let mut buf = Cursor::new(vec![0u8; 16 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 16, 0, 0).unwrap();

        let data = buf.into_inner();
        let mut img = RedSeaImage::mount(Cursor::new(data), 0).unwrap();

        let entries = root_children(&mut img);
        assert!(entries.is_empty(), "fresh format has no children");

        let root = img.stat("/").expect("stat root");
        assert!(root.attr.is_dir(), "root is a directory");
        assert!(root.attr.is_contiguous(), "root is contiguous");
        assert!(!root.attr.is_deleted(), "root is not deleted");
        assert_eq!(root.name, b".", "root self-entry named '.'");
        assert_eq!(root.clus, 2, "root_clus matches");
        assert_eq!(
            root.size,
            i64::try_from(SECTOR_SIZE).unwrap(),
            "root size is one sector"
        );
    }

    #[test]
    fn format_larger_volume_needs_two_bitmap_sectors() {
        // 8192 sectors needs ceil(8192/4096) = 2 bitmap sectors.
        // drv_offset=0, bitmap_sects=2, data_area=3, root_clus=3.
        let mut buf = Cursor::new(vec![0u8; 8192 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 8192, 0, 0).expect("format");

        let data = buf.into_inner();
        let img = RedSeaImage::mount(Cursor::new(data), 0).expect("mount");
        assert_eq!(img.boot().sects, 8192);
        assert_eq!(img.boot().bitmap_sects, 2);
        assert_eq!(img.boot().root_clus, 3);
        assert_eq!(img.boot().data_area(), 3);
    }

    #[test]
    fn format_with_nonzero_drv_offset() {
        // Simulate an ISO-embedded volume at drv_offset=88 (like the
        // Paladin ISO at 0xB000). total_sects=64, bitmap_sects=1,
        // data_area = 88 + 1 + 1 = 90, root_clus=90.
        // Source buffer needs to hold from volume_byte_offset onward;
        // total volume bytes = 64 * 512 = 32768.
        let mut buf = Cursor::new(vec![0u8; 88 * SECTOR_SIZE + 64 * SECTOR_SIZE]);
        let volume_byte_offset = 88u64 * SECTOR_SIZE as u64;
        RedSeaFormatter::format(&mut buf, 64, 88, volume_byte_offset).expect("format");

        let data = buf.into_inner();
        let img = RedSeaImage::mount(Cursor::new(data), volume_byte_offset).expect("mount");
        assert_eq!(img.boot().drv_offset, 88);
        assert_eq!(img.boot().sects, 64);
        assert_eq!(img.boot().root_clus, 90);
        assert_eq!(img.boot().data_area(), 90);
        assert_eq!(img.boot().volume_end(), 152);
    }

    #[test]
    fn format_with_cosmetic_drv_offset_and_zero_volume_byte_offset() {
        // Model an extracted volume. Its boot sector sits at byte zero of
        // this source, and the stored cluster addresses retain the numbering
        // of the original medium beginning at sector 88. Reading the root
        // checks the translation in addition to the boot fields themselves.
        let mut buf = Cursor::new(vec![0u8; 64 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 64, 88, 0).expect("format");

        let data = buf.into_inner();
        let mut img = RedSeaImage::mount(Cursor::new(data), 0).expect("mount");
        // On-disk addresses start at sector 88 of the original medium.
        assert_eq!(img.boot().drv_offset, 88);
        // In the extracted volume, that sector starts at byte zero.
        assert_eq!(img.boot().root_clus, 90);
        assert_eq!(img.boot().data_area(), 90);

        // Prove the root is actually readable at the computed location.
        // This catches a writer bug where root_byte_offset was computed
        // wrong for the unusual drv_offset/volume_byte_offset combination.
        let root = img.stat("/").expect("stat root via cosmetic drv_offset");
        assert!(root.attr.is_dir());
        assert_eq!(root.name, b".");
        assert_eq!(root.clus, 90);
        let entries = root_children(&mut img);
        assert_eq!(entries, []);
    }

    #[test]
    fn formatted_bitmap_has_exactly_the_right_bits_set() {
        // The only set bits in a fresh bitmap represent the final bitmap
        // sector and the root directory, regardless of the bitmap's size.
        // The larger bitmap crosses a write-chunk boundary. Fill the backing
        // bytes first so a skipped clear also fails the test.
        for (sectors, bitmap_sectors) in [(16, 1), (17 * 4096, 17)] {
            let mut buf = Cursor::new(vec![0xff; (2 + bitmap_sectors) * SECTOR_SIZE]);
            RedSeaFormatter::format(&mut buf, sectors, 0, 0).unwrap();
            let mut img = RedSeaImage::mount(buf, 0).unwrap();
            let bitmap = img.read_bitmap().expect("read bitmap");
            assert_eq!(bitmap.len(), bitmap_sectors * SECTOR_SIZE);
            assert_eq!(bitmap[0], 0b11);
            assert!(bitmap[1..].iter().all(|&byte| byte == 0));
        }
    }

    #[test]
    fn formatted_bitmap_with_drv_offset_uses_correct_bit_indices() {
        // drv_offset=88, sects=64, bitmap_sects=1, root_clus=90.
        // Bits 0, 1, 2 in the bitmap should be set (corresponding to
        // sectors 88, 89, 90). Every other byte must be zero.
        let mut buf = Cursor::new(vec![0u8; 88 * SECTOR_SIZE + 64 * SECTOR_SIZE]);
        let vbo = 88u64 * SECTOR_SIZE as u64;
        RedSeaFormatter::format(&mut buf, 64, 88, vbo).unwrap();

        let data = buf.into_inner();
        let mut img = RedSeaImage::mount(Cursor::new(data), vbo).unwrap();
        let bitmap = img.read_bitmap().expect("read bitmap");

        // With drv_offset=88 and bitmap_sects=1, bits 0 and 1 represent
        // the bitmap and root at sectors 89 and 90. Sector 88 precedes bit 0.
        assert_eq!(
            bitmap[0], 0b0000_0011,
            "byte 0 has bits 0, 1 set (sectors 89, 90)"
        );
        for (i, &b) in bitmap.iter().enumerate().skip(1) {
            assert_eq!(b, 0, "byte {i} must be zero, got {b:#010b}");
        }
    }

    #[test]
    fn format_rejects_negative_drv_offset() {
        let mut buf = Cursor::new(vec![0u8; 16 * SECTOR_SIZE]);
        let err = RedSeaFormatter::format(&mut buf, 16, -1, 0).unwrap_err();
        assert!(
            matches!(
                &err,
                RedSeaError::InvalidField {
                    field: "drv_offset",
                    value: -1
                }
            ),
            "expected drv_offset rejection, got {err}"
        );
    }

    #[test]
    fn format_rejects_zero_total_sects() {
        let mut buf = Cursor::new(vec![0u8; 16 * SECTOR_SIZE]);
        let err = RedSeaFormatter::format(&mut buf, 0, 0, 0).unwrap_err();
        assert!(
            matches!(
                &err,
                RedSeaError::InvalidField {
                    field: "total_sects",
                    value: 0
                }
            ),
            "expected total_sects rejection, got {err}"
        );
    }

    #[test]
    fn format_rejects_volume_too_small_to_hold_root() {
        // total_sects=2: data_area = 0 + 1 + 1 = 2, vol_end = 2.
        // data_area >= vol_end → reject (no room for root). This is a
        // cross-field invariant violation (total_sects is itself valid
        // as a positive integer — it's the combination of fields that
        // fails), so we expect InvariantViolation, not InvalidField.
        let mut buf = Cursor::new(vec![0u8; 2 * SECTOR_SIZE]);
        let err = RedSeaFormatter::format(&mut buf, 2, 0, 0).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("too small")),
            "expected too-small rejection, got {err}"
        );
    }

    #[test]
    fn format_output_passes_all_reader_slot_zero_checks() {
        // A fresh root must pass read_dir's slot-zero validation.
        let mut buf = Cursor::new(vec![0u8; 16 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 16, 0, 0).unwrap();
        let data = buf.into_inner();
        let mut img = RedSeaImage::mount(Cursor::new(data), 0).unwrap();
        let entries = img.read_dir(2).expect("slot 0 passes reader validation");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, b"..");
        assert_eq!(entries[0].clus, 2);
        let sector = img.read_sectors(2, 1).unwrap();
        assert!(sector[2 * DIR_ENTRY_SIZE..].iter().all(|&byte| byte == 0));
    }

    #[test]
    fn format_does_not_write_outside_declared_regions() {
        // The writer's docstring promises three specific regions are
        // touched: boot sector, bitmap, root. Everything else in source
        // is untouched. Verify by filling source with a distinctive
        // non-zero pattern, formatting, and checking that bytes outside
        // the three declared regions retain the pattern.
        //
        // Layout for total_sects=16, drv_offset=0:
        //   bytes 0..512     : boot sector  (written)
        //   bytes 512..1024  : bitmap       (written)
        //   bytes 1024..1536 : root         (written)
        //   bytes 1536..8192 : data area    (must NOT be touched)
        const SENTINEL: u8 = 0xA5;
        let mut source = vec![SENTINEL; 16 * SECTOR_SIZE];
        let mut buf = Cursor::new(&mut source);
        RedSeaFormatter::format(&mut buf, 16, 0, 0).expect("format");

        // Bytes 0..1536 are the three declared regions and may contain
        // anything. Bytes 1536..8192 must still be the sentinel.
        for (i, &b) in source.iter().enumerate().skip(3 * SECTOR_SIZE) {
            assert_eq!(
                b, SENTINEL,
                "byte {i} in data area was modified by format (0x{b:02X} vs sentinel 0x{SENTINEL:02X})"
            );
        }
    }

    #[test]
    fn format_rejects_total_sects_overflowing_bitmap_computation() {
        // total_sects = i64::MAX triggers overflow on `total_sects +
        // (BITS_PER_BITMAP_SECTOR - 1)` inside compute_geometry.
        // Expect InvariantViolation with an overflow message.
        let mut buf = Cursor::new(vec![0u8; 16 * SECTOR_SIZE]);
        let err = RedSeaFormatter::format(&mut buf, i64::MAX, 0, 0).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("overflows i64")),
            "expected overflow rejection, got {err}"
        );
    }

    #[test]
    fn format_rejects_drv_offset_plus_total_sects_overflow() {
        // drv_offset near i64::MAX with a sane total_sects triggers
        // overflow on `drv_offset + total_sects` (the vol_end
        // computation) in compute_geometry. Before that, it also
        // overflows `drv_offset + 1 + bitmap_sects`, so we'll hit
        // that one first. Either InvariantViolation path is correct.
        let mut buf = Cursor::new(vec![0u8; 16 * SECTOR_SIZE]);
        let err = RedSeaFormatter::format(&mut buf, 10, i64::MAX - 5, 0).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("overflows i64")),
            "expected overflow rejection, got {err}"
        );
    }

    #[test]
    fn format_writes_boot_signature_last() {
        // The boot-sector buffer already has 55 AA with byte 3 zero.
        // The completed fresh volume has 0x88 at byte 3.
        let sigless = build_boot_sector_sigless(0, 16, 2, 1, 0x1234_5678);
        assert_eq!(sigless[3], 0, "sigless boot has no signature byte");
        // Other fields should be set correctly though:
        assert_eq!(
            sigless[510..512],
            BOOT_SIGNATURE2.to_le_bytes(),
            "trailing MBR signature still present in sigless boot"
        );
        assert_eq!(
            i64::from_le_bytes(sigless[16..24].try_into().unwrap()),
            16,
            "total_sects field still correct in sigless boot"
        );

        // After format, the signature is committed.
        let mut buf = Cursor::new(vec![0u8; 16 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 16, 0, 0).unwrap();
        let data = buf.into_inner();
        assert_eq!(
            data[3], BOOT_SIGNATURE,
            "after format, boot signature byte is set"
        );
    }

    // File creation

    /// The 16-sector volume reserves sector 0 for the boot record, 1 for the
    /// bitmap and 2 for the root. Slots 0 and 1 hold structural records and a
    /// terminator must follow the last child, leaving room for five children.
    fn fresh_small_volume() -> Cursor<Vec<u8>> {
        let mut buf = Cursor::new(vec![0u8; 16 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 16, 0, 0).expect("format");
        buf.set_position(0);
        buf
    }

    #[test]
    fn add_file_roundtrip_single_file() {
        // Read the new file through the same mount.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).expect("mount");
        img.add_file(b"hello.txt", b"Hello, Paladin!")
            .expect("add_file");

        // read_dir sees the new entry with correct attrs and size.
        let entries = root_children(&mut img);
        assert_eq!(entries.len(), 1, "root has exactly 1 child");
        let e = &entries[0];
        assert_eq!(e.name, b"hello.txt");
        assert!(!e.attr.is_dir());
        assert!(e.attr.is_contiguous());
        assert!(!e.attr.is_deleted());
        assert_eq!(e.size, 15, "content length 15 bytes");

        // open() reads the file via full stat path — verifies the whole
        // read path works on a writer-produced volume, not just read_dir.
        let content = img.open("/hello.txt").expect("open");
        assert_eq!(content, b"Hello, Paladin!");
    }

    #[test]
    fn add_file_multi_sector_run_in_one_bitmap_sector_writes_one_bitmap_sector() {
        // On this 8192-sector volume the four data sectors occupy bits
        // 2 through 5, all within the first of two bitmap sectors.
        // The second bitmap sector must remain unchanged.
        let mut buf = Cursor::new(vec![0u8; 8192 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 8192, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();

        let bitmap_sect_1_before = img.read_sectors(2, 1).expect("read bitmap sect 1 before");

        let content = vec![b'Q'; 4 * SECTOR_SIZE];
        img.add_file(b"four.bin", &content).expect("add 4-sector");

        let bitmap_sect_1_after = img.read_sectors(2, 1).expect("read bitmap sect 1 after");
        assert_eq!(
            bitmap_sect_1_before, bitmap_sect_1_after,
            "multi-sector run within one bitmap sector must not touch other bitmap sectors"
        );

        // Bits 0 and 1 were set during format. Allocation sets bits 2 through 5.
        let bitmap_sect_0_after = img.read_sectors(1, 1).expect("read bitmap sect 0");
        assert_eq!(
            bitmap_sect_0_after[0], 0b0011_1111,
            "bits 0-5 set (boundary, root, 4 content sectors)"
        );
    }

    #[test]
    fn add_file_rejects_content_exceeding_free_space() {
        // The boot sector, bitmap and root occupy three of the 16 sectors.
        // The largest possible allocation spans sectors 3 through 15.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        // 14 full sectors = 7168 bytes, exceeds the 13 free data sectors.
        let too_big = vec![b'X'; 14 * SECTOR_SIZE];
        let err = img.add_file(b"huge.bin", &too_big).unwrap_err();
        // The error can come via either path: "no free contiguous run"
        // (if bit scan fails to find N consecutive clear bits) or
        // "extends past volume_end" (if scan succeeds but run spills
        // past the real volume extent — happens when bitmap tail has
        // zero bits beyond volume_end due to bitmap_sects rounding up).
        // Both are semantically "volume full / doesn't fit."
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("no free contiguous run")
                    || message.contains("extends past volume_end")),
            "expected volume-full rejection for oversized content, got {err}"
        );
    }

    #[test]
    fn add_file_rejects_duplicate_name() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"dupe.txt", b"first").expect("first add");
        let err = img.add_file(b"dupe.txt", b"second").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("already exists")),
            "expected dup rejection, got {err}"
        );
        // First file must be intact — failed second add shouldn't have
        // mutated anything observable via the reader.
        let content = img.open("/dupe.txt").expect("first file still readable");
        assert_eq!(content, b"first");
    }

    #[test]
    fn add_file_rejects_invalid_filenames() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        assert!(img.add_file(b"", b"x").is_err(), "empty name");
        // Too long: 38 bytes (max is DIR_FILENAME_LEN - 1 = 37)
        assert!(
            img.add_file(&[b'a'; DIR_FILENAME_LEN], b"x").is_err(),
            "38-byte name"
        );
        assert!(img.add_file(b"bad\0name", b"x").is_err(), "null byte");
        assert!(img.add_file(b"foo/bar", b"x").is_err(), "slash");
    }

    #[test]
    fn add_file_writes_boundary_sizes() {
        // Zero-length file: allowed. Content sector is written as all
        // zeros (write_sectors requires a full sector's worth), but the
        // reader's read_file short-circuits on entry.size=0, so no bytes
        // are returned. This is the same behavior the reader gives for
        // any zero-size entry, regardless of clus.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"empty", &[]).expect("zero-length file");
        let content = img.open("/empty").expect("read empty file");
        assert!(content.is_empty(), "zero-length file reads as empty");

        // An exact sector requires no padding.
        let full_sector = vec![b'X'; SECTOR_SIZE];
        img.add_file(b"full", &full_sector)
            .expect("sector-sized file");
        let content = img.open("/full").expect("read sector-sized file");
        assert_eq!(content, full_sector);

        // 37-byte filename (the max).
        let long_name = [b'n'; DIR_FILENAME_LEN - 1];
        img.add_file(&long_name, b"ok")
            .expect("max-length filename");
        let p = format!("/{}", std::str::from_utf8(&long_name).unwrap());
        let content = img.open(&p).expect("read long-name file");
        assert_eq!(content, b"ok");
    }

    #[test]
    fn add_file_allocates_first_free_sector() {
        // On a 16-sector, drv_offset=0, bitmap_sects=1 volume, the first
        // three sectors (0/boot, 1/bitmap, 2/root) are pre-allocated.
        // The first add_file must allocate sector 3 (bit 2 in the bitmap).
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"first", b"abc").expect("add");
        let entries = root_children(&mut img);
        assert_eq!(entries[0].clus, 3, "first file lands at sector 3");

        // Second add must land at sector 4, preserving on-disk order.
        img.add_file(b"second", b"def").expect("add");
        let entries = root_children(&mut img);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].clus, 3, "first file still at sector 3");
        assert_eq!(entries[1].clus, 4, "second file at sector 4");
    }

    #[test]
    fn add_file_populates_bitmap() {
        // After add, the allocated sector's bit in the bitmap must be
        // set. This verifies the allocation bits reached disk.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"one", b"x").unwrap();
        let bitmap = img.read_bitmap().expect("read bitmap");
        // The first file occupies sector 3, represented by bit 2. Bits 0
        // and 1 already reserve the bitmap and root.
        assert_eq!(bitmap[0], 0b0000_0111, "byte 0 shows 3 set bits");
        for (i, &b) in bitmap.iter().enumerate().skip(1) {
            assert_eq!(b, 0, "byte {i} must stay zero, got {b:#010b}");
        }

        // two adds → bits 0,1 (format) + 2,3 (two files). Byte 0 = 0b0000_1111.
        img.add_file(b"two", b"y").unwrap();
        let bitmap = img.read_bitmap().unwrap();
        assert_eq!(bitmap[0], 0b0000_1111, "byte 0 shows 4 allocated bits");
    }

    #[test]
    fn add_file_preserves_boot_sector() {
        // add_file must never touch the boot sector. Capture it before
        // and after; compare byte-for-byte.
        //
        // We grab the boot sector bytes via read_sectors(0, 1). That's a
        // legal low-level primitive call — read_sectors doesn't enforce
        // data_area (that's what read_file/read_dir do), so using it to
        // peek at cluster 0 (the boot sector, under drv_offset=0) works.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let boot_before = img.read_sectors(0, 1).expect("read boot before");
        img.add_file(b"probe.txt", b"some bytes").unwrap();
        let boot_after = img.read_sectors(0, 1).expect("read boot after");
        assert_eq!(boot_before, boot_after, "boot sector untouched by add_file");
    }

    #[test]
    fn add_file_preserves_root_self_entry() {
        // add_file writes the new child into a free slot, not slot 0.
        // The self-entry (slot 0) must remain intact — same attr, same
        // name, same clus, same size. Verify via stat("/") which reads
        // slot 0 directly and sanity-checks it.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let self_before = img.stat("/").expect("stat root before");
        img.add_file(b"first", b"abc").unwrap();
        let self_after = img.stat("/").expect("stat root after");
        assert_eq!(
            self_before.attr.raw(),
            self_after.attr.raw(),
            "root attr unchanged"
        );
        assert_eq!(self_before.name, self_after.name, "root name unchanged");
        assert_eq!(self_before.clus, self_after.clus, "root clus unchanged");
        assert_eq!(self_before.size, self_after.size, "root size unchanged");
    }

    #[test]
    fn add_file_fills_root_then_relocates_it() {
        // Two structural slots and the end marker leave room for five children.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let root_before = img.boot().root_clus;
        for i in 0..5 {
            let name = [b'f', b'0' + u8::try_from(i).unwrap()];
            img.add_file(&name, b"x").expect("add within capacity");
        }
        assert_eq!(img.boot().root_clus, root_before);
        // The sixth entry needs a new sector for the terminator.
        img.add_file(b"f5", b"y").expect("relocate root");

        // Root's cluster changed.
        let root_after = img.boot().root_clus;
        assert_ne!(root_after, root_before, "root was relocated");

        // All 6 files accessible via the new root.
        for i in 0..5 {
            let path = format!("/f{i}");
            assert_eq!(img.open(&path).unwrap(), b"x", "{path} survived relocation");
        }
        assert_eq!(img.open("/f5").unwrap(), b"y", "/f5 added post-relocation");
    }

    #[test]
    fn add_file_writes_exact_dir_entry_layout() {
        // Check field offsets directly so a matching parser error cannot mask
        // a malformed record.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"ABC", b"xy").expect("add");
        // On the test volume, the new entry lands in root_clus (sector 2),
        // at slot 2 (byte offset 128 within the root sector).
        let root_sector = img.read_sectors(2, 1).expect("read root");
        let entry = &root_sector[2 * DIR_ENTRY_SIZE..3 * DIR_ENTRY_SIZE];

        // attr: ARCHIVE | CONTIGUOUS = 0x0020 | 0x0800 = 0x0820
        let expected_attr = attr_raw::ARCHIVE | attr_raw::CONTIGUOUS;
        assert_eq!(
            u16::from_le_bytes([entry[0], entry[1]]),
            expected_attr,
            "attr bytes"
        );

        // name: "ABC" + null terminator, rest zero
        assert_eq!(&entry[NAME_OFFSET..NAME_OFFSET + 3], b"ABC", "name bytes");
        assert_eq!(entry[NAME_OFFSET + 3], 0, "null terminator");
        for (i, &b) in entry
            .iter()
            .enumerate()
            .take(NAME_OFFSET + DIR_FILENAME_LEN)
            .skip(NAME_OFFSET + 4)
        {
            assert_eq!(b, 0, "name padding byte {i} is zero");
        }

        // clus: 3 (first free data sector on fresh small volume)
        let clus = i64::from_le_bytes(entry[CLUS_OFFSET..CLUS_OFFSET + 8].try_into().unwrap());
        assert_eq!(clus, 3, "clus bytes");

        // size: 2 (content length)
        let size = i64::from_le_bytes(entry[SIZE_OFFSET..SIZE_OFFSET + 8].try_into().unwrap());
        assert_eq!(size, 2, "size bytes");

        // New files have no recorded modification time.
        for i in 0..8 {
            assert_eq!(entry[DATETIME_OFFSET + i], 0, "datetime byte {i} is zero");
        }
    }

    #[test]
    fn add_file_zeroes_padding_in_content_sector() {
        // The file reader stops at the recorded size. Inspect the underlying
        // sector directly to check that the remaining bytes were cleared.
        const SENTINEL: u8 = 0xC3;
        let mut source = vec![SENTINEL; 16 * SECTOR_SIZE];
        let mut buf = Cursor::new(&mut source);
        RedSeaFormatter::format(&mut buf, 16, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();
        img.add_file(b"probe", b"abcde").expect("add");

        // Content lands at sector 3 (first free data sector).
        let content_sector = img.read_sectors(3, 1).expect("read content sector");
        assert_eq!(&content_sector[..5], b"abcde", "content at start");
        for (i, &b) in content_sector.iter().enumerate().skip(5) {
            assert_eq!(
                b, 0,
                "padding byte {i} must be zero, got 0x{b:02X} \
                 (would be 0x{SENTINEL:02X} if writer leaked stale bytes)"
            );
        }
    }

    #[test]
    fn add_file_writes_only_one_bitmap_sector() {
        // With two bitmap sectors, the first file occupies sector 4 (bit 2).
        // The second bitmap sector must stay unchanged.
        let mut buf = Cursor::new(vec![0u8; 8192 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 8192, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();

        // With bitmap_sects=2: bitmap_start=1, so bitmap sectors are 1 and 2.
        let bitmap_sect_1_before = img.read_sectors(2, 1).expect("read bitmap sect 1 before");
        assert!(
            bitmap_sect_1_before.iter().all(|&b| b == 0),
            "pre-add: bitmap sector 1 should be all zeros \
             (format writes only bits 0-1, both in bitmap sector 0)"
        );

        img.add_file(b"probe", b"x").expect("add");

        // Bitmap sector 1 must be byte-identical after the add.
        let bitmap_sect_1_after = img.read_sectors(2, 1).expect("read bitmap sect 1 after");
        assert_eq!(
            bitmap_sect_1_before, bitmap_sect_1_after,
            "post-add: bitmap sector 1 must be unchanged \
             (add_file should only touch the bitmap sector containing the flipped bit)"
        );

        // Sanity: bitmap sector 0 DID change.
        let bitmap_sect_0_after = img.read_sectors(1, 1).expect("read bitmap sect 0 after");
        assert_eq!(
            bitmap_sect_0_after[0], 0b0000_0111,
            "bitmap sector 0 byte 0: bits 0-2 set \
             (boundary sector, root, new file)"
        );
    }

    #[test]
    fn add_file_survives_drv_offset() {
        // Repeat round-trip on a volume with nonzero drv_offset, to catch
        // any writer bug that implicitly assumed drv_offset == 0 in its
        // cluster/byte arithmetic.
        let mut buf = Cursor::new(vec![0u8; 88 * SECTOR_SIZE + 64 * SECTOR_SIZE]);
        let vbo = 88u64 * SECTOR_SIZE as u64;
        RedSeaFormatter::format(&mut buf, 64, 88, vbo).expect("format");
        buf.set_position(0);

        let mut img = RedSeaImage::mount(buf, vbo).expect("mount");
        img.add_file(b"embedded.txt", b"content in an embedded volume")
            .expect("add");
        let content = img.open("/embedded.txt").expect("read back");
        assert_eq!(content, b"content in an embedded volume");

        // The first free bit is 2. The bitmap origin is sector 88 + 1 = 89,
        // so the first allocation starts at absolute sector 91.
        let entries = root_children(&mut img);
        assert_eq!(
            entries[0].clus, 91,
            "allocated at drv_offset + bitmap_sects + first free bit"
        );
    }

    #[test]
    fn add_file_survives_cosmetic_drv_offset() {
        // An extracted volume retains its original sector numbering.
        // Adding a file exercises bitmap, directory and data placement
        // when the boot sector is at source byte zero but drv_offset is 88.
        let mut buf = Cursor::new(vec![0u8; 64 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 64, 88, 0).expect("format");
        buf.set_position(0);

        let mut img = RedSeaImage::mount(buf, 0).expect("mount");
        // Sanity: the boot sector reports drv_offset=88 but lives at byte 0.
        assert_eq!(img.boot().drv_offset, 88);
        assert_eq!(img.boot().root_clus, 90);

        img.add_file(b"cosmetic.txt", b"xyz").expect("add");
        let content = img.open("/cosmetic.txt").expect("read back");
        assert_eq!(content, b"xyz");

        // Allocated sector should still be 91 (= drv_offset + free_bit=3).
        // Its actual byte offset in source is (91 - 88) * 512 = 1536, since
        // vbo=0 and cluster_to_byte_offset subtracts drv_offset.
        let entries = root_children(&mut img);
        assert_eq!(
            entries[0].clus, 91,
            "allocated at drv_offset + first free bit regardless of vbo"
        );
    }

    #[test]
    fn add_file_allocation_crosses_bitmap_sector_boundary() {
        // Fill the first bitmap sector to force the next allocation into
        // the second. Global bit 4096 maps to absolute sector 2 + 4096 = 4098.
        let mut buf = Cursor::new(vec![0u8; 8192 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 8192, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();

        // Pathological bitmap state: fill bitmap sector 0 with all bits set.
        // bitmap_start = drv_offset + 1 = 1.
        let full_sector = vec![0xFFu8; SECTOR_SIZE];
        img.write_sectors(1, &full_sector)
            .expect("fill bitmap sector 0");

        // First clear bit is now 4096 → sector drv_offset+bitmap_sects+4096 = 4098.
        img.add_file(b"bndry.txt", b"cross-sector test")
            .expect("add across bitmap boundary");
        let entries = root_children(&mut img);
        assert_eq!(
            entries[0].clus, 4098,
            "allocation at drv_offset + bitmap_sects + first_bit"
        );

        // Verify the write actually landed in bitmap sector 1 (absolute
        // sector 2). Byte 0 should have bit 0 set = 0b0000_0001.
        let bitmap_sect_1 = img.read_sectors(2, 1).expect("read bitmap sector 1");
        assert_eq!(
            bitmap_sect_1[0], 0b0000_0001,
            "bitmap sector 1 byte 0 has bit 0 set after cross-boundary allocation"
        );

        // Bitmap sector 0 must still be all 0xFF — surgical writes
        // shouldn't have touched it.
        let bitmap_sect_0 = img.read_sectors(1, 1).expect("read bitmap sector 0");
        assert!(
            bitmap_sect_0.iter().all(|&b| b == 0xFF),
            "bitmap sector 0 must remain all-set after cross-boundary write"
        );

        // Round-trip the content.
        let content = img.open("/bndry.txt").expect("read boundary file");
        assert_eq!(content, b"cross-sector test");
    }

    #[test]
    fn add_file_leaves_volume_byte_identical_on_dup_failure() {
        // Reject duplicate names before writing any part of the volume.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"only.txt", b"first").expect("first add");

        // Snapshot entire source state via sector reads.
        let mut pre_state: Vec<u8> = Vec::with_capacity(16 * SECTOR_SIZE);
        for sect in 0..16 {
            pre_state.extend_from_slice(&img.read_sectors(sect, 1).expect("read pre-state"));
        }

        // Failing add: duplicate name. Dup check runs BEFORE any write,
        // so no bytes should change.
        let err = img.add_file(b"only.txt", b"second").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("already exists")),
            "expected dup rejection, got {err}"
        );

        let mut post_state: Vec<u8> = Vec::with_capacity(16 * SECTOR_SIZE);
        for sect in 0..16 {
            post_state.extend_from_slice(&img.read_sectors(sect, 1).expect("read post-state"));
        }
        assert_eq!(
            pre_state, post_state,
            "volume bytes must be unchanged after a failed add_file"
        );
    }

    #[test]
    fn add_file_rejects_corrupt_bitmap_marking_root_free() {
        // Clear bit 1, which represents the root at sector 2. The allocator
        // must still reject the overlap with the root's extent.
        let mut buf = Cursor::new(vec![0u8; 16 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 16, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();

        let mut bitmap = img.read_bitmap().expect("read bitmap");
        bitmap[0] &= !(1u8 << 1); // clear bit 1 (root)
        img.write_sectors(1, &bitmap).expect("write corrupt bitmap");

        // Sanity: bit 0 still set, bit 1 cleared.
        let post = img.read_bitmap().expect("re-read");
        assert_eq!(post[0], 0b0000_0001, "bit 0 set, bit 1 clear");

        // add_file should reject: first clear bit is 2, which maps to
        // sector 2 = root_clus. find_free_contiguous_run catches this.
        let err = img.add_file(b"evil", b"x").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("root directory")),
            "expected root-sector rejection on corrupt bitmap, got {err}"
        );
    }

    // Multi-sector files

    #[test]
    fn add_file_multi_sector_roundtrip() {
        // A 1000-byte file occupies two sectors. Reads must omit the padding.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let content: Vec<u8> = (0..1000).map(|i| u8::try_from(i & 0xFF).unwrap()).collect();
        img.add_file(b"two-sectors.bin", &content)
            .expect("add multi-sector");

        let readback = img.open("/two-sectors.bin").expect("read back");
        assert_eq!(readback, content, "multi-sector file round-trips exactly");

        // Verify size in the dir entry.
        let entries = root_children(&mut img);
        assert_eq!(entries[0].size, 1000, "entry size matches content length");
        // A 1000-byte file needs two sectors. The run starts at bit 2
        // and occupies sectors 3 and 4.
        assert_eq!(
            entries[0].clus, 3,
            "content starts at first free data sector"
        );
    }

    #[test]
    fn add_file_exactly_two_sectors() {
        // Boundary: content.len() == 2 * SECTOR_SIZE = 1024 bytes.
        // Sector count should be exactly 2, no extra padding sector.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let content = vec![b'Y'; 2 * SECTOR_SIZE];
        img.add_file(b"exact.bin", &content)
            .expect("add exact-multiple");

        let readback = img.open("/exact.bin").expect("read back");
        assert_eq!(readback, content, "exact-2-sector file round-trips");

        // Bitmap: bits 0,1 from format; bits 2,3 from 2-sector file. Byte 0 = 0b0000_1111.
        let bitmap = img.read_bitmap().unwrap();
        assert_eq!(bitmap[0], 0b0000_1111, "bits 0-3 set");
    }

    #[test]
    fn add_file_multi_sector_updates_contiguous_bitmap_bits() {
        // After a 3-sector allocation, three consecutive bits should
        // be set in the bitmap. Verifies the set_bit loop covers the
        // whole run, not just the first bit.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let content = vec![b'Z'; 3 * SECTOR_SIZE]; // exactly 3 sectors
        img.add_file(b"three.bin", &content).expect("add 3-sector");

        let bitmap = img.read_bitmap().unwrap();
        // Bitmap: bits 0,1 (format) + 2,3,4 (3-sector file). Byte 0 = 0b0001_1111.
        assert_eq!(bitmap[0], 0b0001_1111, "5 allocated bits in byte 0");
    }

    #[test]
    fn add_file_handles_partial_tail_sector_padding() {
        // 600 bytes = 1.17 sectors → allocates 2 sectors. Last 424 bytes
        // of sector 2 must be zero (padding). The reader's read_file
        // truncates to entry.size=600, so padding isn't user-visible,
        // but it must exist on disk correctly.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let content = vec![b'Q'; 600];
        img.add_file(b"partial.bin", &content).expect("add");

        // The allocation spans sectors 3 and 4. Read sector 4 directly.
        let second_sector = img.read_sectors(4, 1).expect("read tail sector");
        // Bytes 0..88 of sector 4 (which is byte offset 512..600 in the
        // logical file) should still be 'Q'. Bytes 88..512 should be 0.
        assert_eq!(
            &second_sector[..88],
            &vec![b'Q'; 88][..],
            "first 88 bytes of tail"
        );
        assert!(
            second_sector[88..].iter().all(|&b| b == 0),
            "padding in tail sector must be zero"
        );
    }

    #[test]
    fn add_file_rejects_fragmented_allocation() {
        // On this 16-sector volume, bits 2 through 14 are initially free.
        // Set bit 8 to leave two six-sector runs, at bits 2–7 and 9–14.
        // The latter adjoins zero padding. A request for eight sectors would
        // cross the volume end even though twelve sectors are free in total.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let mut bitmap = img.read_bitmap().expect("read bitmap");
        set_bit(&mut bitmap, 8); // Mark sector 9 as allocated.
        img.write_sectors(1, &bitmap)
            .expect("write fragmented bitmap");

        let content = vec![b'F'; 8 * SECTOR_SIZE];
        let err = img.add_file(b"frag.bin", &content).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("no free contiguous run")
                    || message.contains("extends past volume_end")),
            "expected volume-full/no-run rejection, got {err}"
        );
    }

    #[test]
    fn add_file_multi_sector_crosses_bitmap_sector_boundary() {
        // A multi-sector allocation whose run spans a bitmap-sector
        // boundary (bit 4096). The surgical bitmap write must touch
        // BOTH bitmap sector 0 and bitmap sector 1, not just one.
        //
        // Setup: 8192-sector volume (bitmap_sects=2). Manually fill
        // bits 0..=4093 (leaving bits 4094..4098 clear). The next
        // add_file for a 3-sector run should allocate bits 4094,4095,
        // 4096 — crossing the 4096 boundary.
        let mut buf = Cursor::new(vec![0u8; 8192 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 8192, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();

        // The formatter set bits 0 and 1. Fill through bit 4093.
        let mut bitmap = img.read_bitmap().expect("read bitmap");
        for bit in 0..4094 {
            set_bit(&mut bitmap, bit);
        }
        // Bits 4094, 4095, 4096, 4097 are clear. Write the whole bitmap
        // back (both sectors) directly to install the setup state.
        img.write_sectors(1, &bitmap).expect("write setup bitmap");

        // Now a 3-sector add. First run of 3 clear bits is at bit 4094,
        // spanning bits 4094-4096. That crosses bitmap sector boundary.
        let content = vec![b'B'; 3 * SECTOR_SIZE];
        img.add_file(b"cross.bin", &content)
            .expect("add cross-boundary");

        // Global bit 4094 maps to absolute sector 0 + 2 + 4094 = 4096.
        let entries = root_children(&mut img);
        assert_eq!(
            entries[0].clus, 4096,
            "allocation at bit_offset_base + first_bit"
        );

        // Verify BOTH bitmap sectors reflect the new allocation.
        let bitmap_after = img.read_bitmap().expect("re-read bitmap");
        // Bit 4094 is in bitmap sector 0 at byte 4094/8 = 511, bit 4094%8 = 6.
        // Bit 4095 is in bitmap sector 0 at byte 511, bit 7.
        // Bit 4096 is in bitmap sector 1 at byte 0, bit 0.
        assert_eq!(
            bitmap_after[511] & 0b1100_0000,
            0b1100_0000,
            "bits 4094, 4095 set in bitmap sector 0 byte 511"
        );
        assert_eq!(
            bitmap_after[512] & 0b0000_0001,
            0b0000_0001,
            "bit 4096 set in bitmap sector 1 byte 0"
        );

        // Round-trip the content to confirm writes landed correctly.
        let readback = img.open("/cross.bin").expect("read back");
        assert_eq!(readback, content, "cross-boundary multi-sector round-trip");
    }

    #[test]
    fn pad_to_sector_multiple_sizes_correctly() {
        // Unit test the helper in isolation, independent of add_file.
        assert_eq!(
            pad_to_sector_multiple(&[]).len(),
            SECTOR_SIZE,
            "empty input → one zero sector"
        );
        assert_eq!(
            pad_to_sector_multiple(&[1; 1]).len(),
            SECTOR_SIZE,
            "1 byte → one sector"
        );
        assert_eq!(
            pad_to_sector_multiple(&[1; 512]).len(),
            SECTOR_SIZE,
            "exactly one sector → one sector"
        );
        assert_eq!(
            pad_to_sector_multiple(&[1; 513]).len(),
            2 * SECTOR_SIZE,
            "513 bytes → two sectors"
        );
        assert_eq!(
            pad_to_sector_multiple(&[1; 1024]).len(),
            2 * SECTOR_SIZE,
            "exactly two sectors → two sectors"
        );
        assert_eq!(
            pad_to_sector_multiple(&[1; 1025]).len(),
            3 * SECTOR_SIZE,
            "1025 bytes → three sectors"
        );

        // Padding bytes must be zero; leading content bytes must be preserved.
        let input = [0xAA; 100];
        let padded = pad_to_sector_multiple(&input);
        assert_eq!(&padded[..100], &input[..], "content preserved");
        assert!(padded[100..].iter().all(|&b| b == 0), "tail zero-padded");
    }

    #[test]
    fn find_first_clear_run_finds_runs_correctly() {
        // Direct unit tests on the bitmap scanner.

        // Empty bitmap, required=1: bit 0 is clear.
        assert_eq!(find_first_clear_run(&[0u8; 1], 1), Some(0));
        // All-set bitmap, required=1: no free bit.
        assert_eq!(find_first_clear_run(&[0xFFu8; 1], 1), None);
        // Bit 0 set, bit 1-7 clear, required=3: run starts at bit 1.
        let mut bmap = [0u8; 1];
        bmap[0] = 0b0000_0001;
        assert_eq!(find_first_clear_run(&bmap, 3), Some(1));
        // Require a run longer than what fits in one byte: must span bytes.
        let bmap2 = [0u8; 2]; // all 16 bits clear
        assert_eq!(find_first_clear_run(&bmap2, 10), Some(0));
        // Run gets broken by a set bit; must not span the break.
        let mut bmap3 = [0u8; 2];
        bmap3[0] = 0b0001_0000; // bit 4 set; clear runs are [0,4) and [5,16)
        assert_eq!(
            find_first_clear_run(&bmap3, 4),
            Some(0),
            "first 4-run: [0,4)"
        );
        assert_eq!(
            find_first_clear_run(&bmap3, 5),
            Some(5),
            "first 5-run: starts at bit 5, spans [5,10)"
        );
        assert_eq!(
            find_first_clear_run(&bmap3, 11),
            Some(5),
            "first 11-run: [5, 16)"
        );
        assert_eq!(find_first_clear_run(&bmap3, 12), None, "no 12-run exists");
        // required=0 is intentionally not tested: callers
        // (find_free_contiguous_run) filter that upstream with an
        // explicit error, and find_first_clear_run debug-asserts the
        // precondition.
    }

    #[test]
    fn add_file_on_iso_scale_volume_roundtrips() {
        // Model the stock TempleOS volume with 33,792 sectors and nine
        // bitmap sectors. Exercise allocation far from the bitmap origin.
        const ISO_SECTS: i64 = 33792;
        let mut buf = Cursor::new(vec![0u8; usize::try_from(ISO_SECTS).unwrap() * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, ISO_SECTS, 0, 0).expect("format iso-scale");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).expect("mount iso-scale");

        // Verify geometry matches the real ISO's shape.
        assert_eq!(img.boot().sects, ISO_SECTS);
        assert_eq!(
            img.boot().bitmap_sects,
            9,
            "9 bitmap sectors for 33792-sector volume"
        );
        // data_area = 0 + 1 + 9 = 10, root_clus = 10.
        assert_eq!(img.boot().root_clus, 10);

        // Round-trip a multi-sector file. Content lands at sector 11
        // (first free data sector = root_clus + 1 on fresh volume).
        let content: Vec<u8> = (0..5000).map(|i| u8::try_from(i & 0xFF).unwrap()).collect();
        img.add_file(b"big.bin", &content)
            .expect("add on iso-scale");
        let readback = img.open("/big.bin").expect("read back");
        assert_eq!(readback, content, "iso-scale round-trip exact");

        let entries = root_children(&mut img);
        assert_eq!(entries[0].clus, 11, "allocation at root_clus+1");
        assert_eq!(entries[0].size, 5000);
    }

    // Subdirectories

    #[test]
    fn mkdir_creates_subdir_in_root() {
        // The new directory appears in the root listing with the DIR flag set.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let subdir_clus = img.mkdir(b"sub").expect("mkdir");
        // Fresh 16-sect volume: data starts at sector 3. First allocation
        // for subdir lands at sector 3.
        assert_eq!(subdir_clus, 3, "subdir allocated at first free data sector");

        // Root should now have one entry pointing at sector 3, attr=DIR.
        let entries = root_children(&mut img);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, b"sub");
        assert_eq!(entries[0].clus, 3);
        assert_eq!(entries[0].size, i64::try_from(SECTOR_SIZE).unwrap());
        assert!(entries[0].attr.is_dir(), "entry is marked DIR");
        assert!(!entries[0].attr.is_deleted(), "entry is live");
    }

    #[test]
    fn mkdir_subdir_has_self_and_parent_entries() {
        // Verify the subdir body layout: slot 0 = self (named after dir),
        // slot 1 = `..` pointing at parent. Read the subdir directly and
        // inspect the raw bytes.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let subdir_clus = img.mkdir(b"foo").expect("mkdir");

        let subdir_sector = img.read_sectors(subdir_clus, 1).expect("read subdir");

        // Slot 0: self-entry named "foo", clus=subdir_clus, size=512.
        let slot0 = DirEntry::parse(&subdir_sector[..DIR_ENTRY_SIZE]).expect("parse slot 0");
        assert_eq!(
            slot0.name, b"foo",
            "subdir self-entry uses its own name (TempleOS convention)"
        );
        assert_eq!(slot0.clus, subdir_clus);
        assert_eq!(slot0.size, i64::try_from(SECTOR_SIZE).unwrap());
        assert!(slot0.attr.is_dir());

        // Slot 1: `..` parent pointer, clus=root_clus, size=0.
        let slot1 = DirEntry::parse(&subdir_sector[DIR_ENTRY_SIZE..2 * DIR_ENTRY_SIZE])
            .expect("parse slot 1");
        assert_eq!(slot1.name, b"..", "slot 1 is `..` parent pointer");
        assert_eq!(slot1.clus, img.boot().root_clus);
        assert_eq!(slot1.size, 0);
        assert!(slot1.attr.is_dir());

        // Slot 2 onwards: terminator (all zeros).
        for i in 2..8 {
            let slot_start = i * DIR_ENTRY_SIZE;
            let slot = &subdir_sector[slot_start..slot_start + DIR_ENTRY_SIZE];
            assert!(slot.iter().all(|&b| b == 0), "slot {i} is zero-terminator");
        }
    }

    #[test]
    fn add_file_in_subdir_roundtrips() {
        // mkdir creates a subdir; add_file_in places a file inside it;
        // read_dir lists the file; open reads the content. Full subdir
        // data flow.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let sub_clus = img.mkdir(b"sub").expect("mkdir");
        img.add_file_in(sub_clus, b"inside.txt", b"nested content")
            .expect("add_file_in subdir");

        // List the subdir's children.
        let sub_entries = img.read_dir(sub_clus).expect("read subdir");
        // Expect: slot 1 = `..`, slot 2 = inside.txt. read_dir skips
        // slot 0 only, so `..` appears as the first returned entry.
        assert_eq!(
            sub_entries.len(),
            2,
            "subdir has 2 entries: .. and inside.txt"
        );
        assert_eq!(sub_entries[0].name, b"..");
        assert_eq!(sub_entries[1].name, b"inside.txt");
        assert_eq!(sub_entries[1].size, 14, "content length is 14 bytes");

        // Content round-trip through path.
        let content = img.open("/sub/inside.txt").expect("open nested");
        assert_eq!(content, b"nested content");
    }

    #[test]
    fn mkdir_nested_creates_subdir_in_subdir() {
        // mkdir in a subdir (nested hierarchy): /a/b, where both are
        // subdirs. Verify each level is independently readable.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let a_clus = img.mkdir(b"a").expect("mkdir a");
        let b_clus = img.mkdir_in(a_clus, b"b").expect("mkdir a/b");
        assert_ne!(a_clus, b_clus, "different clusters for nested subdirs");

        // /a lists [.. , b]
        let a_entries = img.read_dir(a_clus).unwrap();
        assert_eq!(a_entries.len(), 2);
        assert_eq!(a_entries[0].name, b"..");
        assert_eq!(
            a_entries[0].clus,
            img.boot().root_clus,
            "a's `..` points at root"
        );
        assert_eq!(a_entries[1].name, b"b");

        // /a/b lists [..]  (empty subdir with only parent pointer)
        let b_entries = img.read_dir(b_clus).unwrap();
        assert_eq!(b_entries.len(), 1);
        assert_eq!(b_entries[0].name, b"..");
        assert_eq!(b_entries[0].clus, a_clus, "b's `..` points at a");

        // Full path navigation.
        img.add_file_in(b_clus, b"deep", b"two levels deep")
            .expect("file in /a/b");
        let deep = img.open("/a/b/deep").expect("open /a/b/deep");
        assert_eq!(deep, b"two levels deep");
    }

    #[test]
    fn mkdir_rejects_duplicate_in_same_parent() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.mkdir(b"dup").expect("first mkdir");
        let err = img.mkdir(b"dup").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("already exists")),
            "expected dup rejection, got {err}"
        );
    }

    #[test]
    fn mkdir_allows_same_name_in_different_parents() {
        // Per-directory dup scope: the same name can exist in different
        // parents. TempleOS follows the same rule.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let a = img.mkdir(b"a").expect("mkdir a");
        let b = img.mkdir(b"b").expect("mkdir b");
        // "shared" in /a/
        img.mkdir_in(a, b"shared").expect("mkdir /a/shared");
        // "shared" in /b/ — legal.
        img.mkdir_in(b, b"shared").expect("mkdir /b/shared");
        // Both exist.
        assert!(img.stat("/a/shared").is_ok());
        assert!(img.stat("/b/shared").is_ok());
    }

    #[test]
    fn mkdir_and_add_file_share_name_legally_in_different_parents() {
        // Cross-check: a subdir in one parent and a file with the same
        // name in a different parent coexist fine.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let a = img.mkdir(b"a").expect("mkdir a");
        img.add_file(b"mix", b"root file").expect("file in root");
        img.mkdir_in(a, b"mix").expect("dir in /a/");
        // /mix is a file
        let mix_file = img.open("/mix").expect("read /mix");
        assert_eq!(mix_file, b"root file");
        // /a/mix is a dir
        let mix_dir = img.stat("/a/mix").expect("stat /a/mix");
        assert!(mix_dir.attr.is_dir());
    }

    #[test]
    fn mkdir_fills_root_then_relocates_it() {
        // Two structural slots and the end marker leave room for five children.
        let buf = Cursor::new(vec![0u8; 16 * SECTOR_SIZE]);
        let mut source = buf;
        RedSeaFormatter::format(&mut source, 16, 0, 0).expect("format 16-sector");
        source.set_position(0);
        let mut img = RedSeaImage::mount(source, 0).unwrap();

        let root_before = img.boot().root_clus;
        for i in 0..5 {
            let name = [b'd', b'0' + u8::try_from(i).unwrap()];
            img.mkdir(&name).expect("mkdir within capacity");
        }
        assert_eq!(img.boot().root_clus, root_before);
        // The sixth directory forces the root to relocate.
        img.mkdir(b"d5").expect("relocate root on sixth mkdir");

        // Root relocated.
        assert_ne!(
            img.boot().root_clus,
            root_before,
            "root_clus changed in boot sector cache"
        );

        // All 6 subdirs accessible.
        for i in 0..6 {
            let path = format!("/d{i}");
            let s = img.stat(&path).unwrap();
            assert!(s.attr.is_dir(), "{path} is a directory after relocation");
        }
    }

    #[test]
    fn add_file_in_relocates_full_subdir() {
        // Five children fit beside self, parent, and the end marker.
        // The first file occupies the sector after the subdir, forcing relocation.
        let buf = Cursor::new(vec![0u8; 32 * SECTOR_SIZE]);
        let mut source = buf;
        RedSeaFormatter::format(&mut source, 32, 0, 0).expect("format");
        source.set_position(0);
        let mut img = RedSeaImage::mount(source, 0).unwrap();

        let sub_before = img.mkdir(b"sub").expect("mkdir");
        for i in 0..5 {
            let name = [b'f', b'0' + u8::try_from(i).unwrap()];
            img.add_file_in(sub_before, &name, b"x")
                .expect("add within capacity");
        }
        // The sixth file forces the subdirectory to relocate.
        img.add_file_in(sub_before, b"f5", b"y")
            .expect("relocate subdirectory");

        // Subdir's cluster changed — root's entry for "sub" should now
        // point at the new location.
        let sub_entry = img
            .root_dir()
            .unwrap()
            .into_iter()
            .find(|e| e.name == b"sub")
            .expect("sub still exists in root");
        assert_ne!(
            sub_entry.clus, sub_before,
            "subdir was relocated, so its cluster changed"
        );
        let sub_after = sub_entry.clus;

        // Size reflects the grown extent (2 sectors).
        assert_eq!(sub_after, sub_entry.clus);
        assert_eq!(
            sub_entry.size,
            2 * i64::try_from(SECTOR_SIZE).unwrap(),
            "relocated subdir has 2-sector extent"
        );

        // All 6 files accessible via the new path. f5 must have the
        // content we wrote AFTER relocation.
        for i in 0..5 {
            let path = format!("/sub/f{i}");
            let content = img.open(&path).unwrap();
            assert_eq!(content, b"x", "pre-relocation file {path} still readable");
        }
        let f5 = img.open("/sub/f5").unwrap();
        assert_eq!(f5, b"y", "post-relocation file /sub/f5 has correct content");
    }

    #[test]
    fn mkdir_subdir_entry_has_dir_attribute() {
        // The parent's entry pointing at the subdir must have attr=DIR
        // so readers distinguish it from plain files.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.mkdir(b"d").expect("mkdir");
        let root = root_children(&mut img);
        assert!(root[0].attr.is_dir(), "parent entry has DIR attr");
        assert!(
            root[0].attr.raw() & attr_raw::CONTIGUOUS != 0,
            "CONTIGUOUS flag also set"
        );
    }

    #[test]
    fn mkdir_bitmap_marks_allocated_sector() {
        // mkdir allocates one sector and must flip the corresponding
        // bitmap bit. On a fresh 16-sector volume, mkdir allocates
        // sector 3 (bit 2 in the bitmap).
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.mkdir(b"d").expect("mkdir");
        let bitmap = img.read_bitmap().unwrap();
        assert_eq!(
            bitmap[0], 0b0000_0111,
            "bits 0,1 (format bitmap+root) + bit 2 (new subdir)"
        );
    }

    #[test]
    fn mkdir_leaves_volume_byte_identical_on_dup_failure() {
        // Reject duplicate names before touching the volume.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.mkdir(b"a").expect("first mkdir");
        let mut pre = Vec::with_capacity(16 * SECTOR_SIZE);
        for s in 0..16 {
            pre.extend_from_slice(&img.read_sectors(s, 1).unwrap());
        }
        let _ = img.mkdir(b"a").unwrap_err();
        let mut post = Vec::with_capacity(16 * SECTOR_SIZE);
        for s in 0..16 {
            post.extend_from_slice(&img.read_sectors(s, 1).unwrap());
        }
        assert_eq!(pre, post, "volume unchanged after failed mkdir");
    }

    #[test]
    fn mkdir_rejects_invalid_names() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        assert!(img.mkdir(b"").is_err(), "empty name");
        assert!(img.mkdir(b"bad/name").is_err(), "slash in name");
        assert!(img.mkdir(b"nul\0x").is_err(), "null byte in name");
        // 37 bytes is the max; 38 rejects.
        let too_long = [b'n'; DIR_FILENAME_LEN];
        assert!(img.mkdir(&too_long).is_err(), "name too long");
    }

    #[test]
    fn mutations_reject_structural_names_before_modifying_any_sector() {
        fn assert_reserved<T>(result: Result<T>) {
            assert!(
                matches!(result, Err(RedSeaError::InvariantViolation { message })
                if message.contains("structural"))
            );
        }

        let mut image = fresh_small_volume();
        let (root, sub) = {
            let mut img = RedSeaImage::mount(&mut image, 0).unwrap();
            (img.boot().root_clus, img.mkdir(b"sub").unwrap())
        };
        let before = image.get_ref().clone();
        let mut img = RedSeaImage::mount(&mut image, 0).unwrap();
        for reserved in [b".".as_slice(), b".."] {
            assert_reserved(img.add_file(reserved, b"data"));
            assert_reserved(img.mkdir_in(sub, reserved));
            assert_reserved(img.delete_in(sub, reserved));
            assert_reserved(img.rmdir_in(sub, reserved));
            assert_reserved(img.rmdir_recursive_in(sub, reserved));
            assert_reserved(img.rename_in_place(sub, reserved, b"renamed"));
            assert_reserved(img.rename_in(root, b"sub", reserved));
            assert_reserved(img.rename_in(sub, reserved, b"renamed"));
            assert_reserved(img.rename_in_place(root, b"sub", reserved));
            assert_reserved(img.move_in(sub, reserved, root, b"moved"));
            assert_reserved(img.move_in(root, b"sub", sub, reserved));
            assert_reserved(img.copy_dir_in(sub, reserved, root, b"copied"));
            assert_reserved(img.copy_dir_in(root, b"sub", root, reserved));
        }
        assert_eq!(*image.get_ref(), before);
    }

    #[test]
    fn mkdir_rejects_corrupt_bitmap_that_marks_parent_free() {
        // Directory a owns sector 3. Clear its allocation bit (2) to check
        // that mkdir_in rejects a new child overlapping that sector.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let a = img.mkdir(b"a").expect("mkdir a");
        assert_eq!(a, 3, "a lands at sector 3 on fresh small volume");

        // a at sector 3, bit index = 3 - (0+1) = 2. Clear bit 2.
        let mut bitmap = img.read_bitmap().expect("read bitmap");
        bitmap[0] &= !(1u8 << 2);
        img.write_sectors(1, &bitmap).expect("write corrupt bitmap");

        // Try mkdir_in(a=3, "b"). First free bit is now 2 → sector 3 ==
        // parent_clus. Defensive check must catch it.
        let err = img.mkdir_in(a, b"b").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("parent directory extent")
                    && message.contains("bitmap likely corrupted")),
            "expected parent-collision rejection on corrupt bitmap, got {err}"
        );

        // Subdir /a's body should be UNTOUCHED by the failed mkdir_in.
        let a_sector = img.read_sectors(a, 1).expect("read a");
        let slot0 = DirEntry::parse(&a_sector[..DIR_ENTRY_SIZE]).expect("parse slot 0");
        assert_eq!(
            slot0.name, b"a",
            "a's self-entry untouched after failed mkdir_in"
        );
        let slot1 =
            DirEntry::parse(&a_sector[DIR_ENTRY_SIZE..2 * DIR_ENTRY_SIZE]).expect("parse slot 1");
        assert_eq!(slot1.name, b"..", "a's `..` entry untouched");
    }

    #[test]
    fn add_file_in_rejects_corrupt_bitmap_that_marks_parent_free() {
        // A file allocation must also avoid the parent directory's sector
        // even if the bitmap marks it free.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let a = img.mkdir(b"a").expect("mkdir a");
        assert_eq!(a, 3);

        // Directory a occupies sector 3, represented by bit 2.
        let mut bitmap = img.read_bitmap().expect("read bitmap");
        bitmap[0] &= !(1u8 << 2);
        img.write_sectors(1, &bitmap).expect("write corrupt bitmap");

        let err = img.add_file_in(a, b"f", b"x").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("parent directory extent")
                    && message.contains("bitmap likely corrupted")),
            "expected parent-collision rejection on corrupt bitmap, got {err}"
        );

        // Subdir /a untouched.
        let a_sector = img.read_sectors(a, 1).expect("read a");
        let slot0 = DirEntry::parse(&a_sector[..DIR_ENTRY_SIZE]).expect("parse slot 0");
        assert_eq!(slot0.name, b"a", "a's self-entry untouched");
    }

    // Soft deletion

    #[test]
    fn delete_tombstones_root_file() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"doomed.txt", b"about to die").expect("add");
        assert!(img.stat("/doomed.txt").is_ok(), "present before delete");

        img.delete(b"doomed.txt").expect("delete");

        // stat must now fail — path-walk filters deleted entries.
        assert!(img.stat("/doomed.txt").is_err(), "invisible after delete");

        // Paladin's raw listing still exposes the deleted record's metadata.
        let entries = root_children(&mut img);
        assert_eq!(entries.len(), 1, "entry still occupies its slot");
        assert_eq!(entries[0].name, b"doomed.txt");
        assert!(entries[0].attr.is_deleted(), "DELETED bit set");
        assert_eq!(entries[0].clus, 3, "clus preserved for recovery");
        assert_eq!(entries[0].size, 12, "size preserved");
    }

    #[test]
    fn delete_does_not_touch_bitmap() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"f", b"ccc").expect("add");
        let bitmap_before = img.read_bitmap().unwrap();
        img.delete(b"f").expect("delete");
        let bitmap_after = img.read_bitmap().unwrap();
        assert_eq!(bitmap_before, bitmap_after, "bitmap byte-identical");
    }

    #[test]
    fn delete_preserves_all_entry_fields_except_attr() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"keep-meta", b"content-here").expect("add");
        let root = root_children(&mut img);
        let pre = root[0].clone();

        img.delete(b"keep-meta").expect("delete");
        let root = root_children(&mut img);
        let post = &root[0];

        assert_eq!(post.name, pre.name);
        assert_eq!(post.clus, pre.clus);
        assert_eq!(post.size, pre.size);
        assert_eq!(post.datetime, pre.datetime);
        // Only the DELETED bit differs.
        assert_eq!(
            post.attr.raw(),
            pre.attr.raw() | attr_raw::DELETED,
            "only DELETED bit flipped"
        );
    }

    #[test]
    fn delete_rejects_missing_name() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let err = img.delete(b"never-existed").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("not found")),
            "expected not-found rejection, got {err}"
        );
    }

    #[test]
    fn delete_rejects_directory() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.mkdir(b"adir").expect("mkdir");
        let err = img.delete(b"adir").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("cannot delete directory")),
            "expected directory-rejection, got {err}"
        );
    }

    #[test]
    fn delete_returns_not_found_on_double_delete() {
        // Deletion searches only live records, so the second call reports
        // a missing name.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"dup", b"x").expect("add");
        img.delete(b"dup").expect("first delete");
        let err = img.delete(b"dup").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("not found")),
            "expected not-found on double-delete, got {err}"
        );
    }

    #[test]
    fn delete_finds_live_entry_past_tombstone() {
        // A live entry can share a name with an older tombstone. Delete
        // must keep searching until it reaches the live entry.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"phoenix", b"first incarnation")
            .expect("add 1");
        img.delete(b"phoenix")
            .expect("delete 1 (tombstones slot 2)");
        img.add_file(b"phoenix", b"second incarnation")
            .expect("add 2 (goes to slot 3)");

        // Delete must skip the tombstone in slot 2 and find the live entry in slot 3.
        img.delete(b"phoenix")
            .expect("delete live entry past tombstone");

        // Verify: both slots now tombstoned; no live "phoenix" remains.
        assert!(
            img.stat("/phoenix").is_err(),
            "no live phoenix after second delete"
        );
        let entries = root_children(&mut img);
        assert_eq!(entries.len(), 2, "two tombstones coexist");
        assert!(entries[0].attr.is_deleted(), "slot 2 tombstone");
        assert!(entries[1].attr.is_deleted(), "slot 3 also tombstoned now");
        assert_eq!(entries[0].name, b"phoenix");
        assert_eq!(entries[1].name, b"phoenix");
        // Each deleted record still identifies its original starting cluster.
        assert_ne!(
            entries[0].clus, entries[1].clus,
            "each incarnation had its own content sector"
        );
    }

    #[test]
    fn delete_allows_name_reuse_after_delete() {
        // Paladin reuses the name by appending a fresh slot after the tombstone.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"reused", b"first").expect("first add");
        img.delete(b"reused").expect("delete");
        img.add_file(b"reused", b"second").expect("re-add");

        // The live (non-deleted) file reads as "second".
        assert_eq!(img.open("/reused").unwrap(), b"second");

        let entries = root_children(&mut img);
        assert_eq!(entries.len(), 2, "tombstone + fresh entry");
        assert!(entries[0].attr.is_deleted(), "slot 2 is tombstone");
        assert!(!entries[1].attr.is_deleted(), "slot 3 is fresh");
        assert_eq!(entries[0].name, b"reused");
        assert_eq!(entries[1].name, b"reused");
    }

    #[test]
    fn delete_in_subdir_tombstones_file() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let sub = img.mkdir(b"sub").expect("mkdir sub");
        img.add_file_in(sub, b"victim", b"xxx").expect("add in sub");
        assert!(img.stat("/sub/victim").is_ok());

        img.delete_in(sub, b"victim").expect("delete in sub");

        assert!(
            img.stat("/sub/victim").is_err(),
            "invisible after delete_in subdir"
        );
    }

    #[test]
    fn delete_leaves_other_entries_intact() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"first", b"AAA").expect("add first");
        img.add_file(b"middle", b"BBB").expect("add middle");
        img.add_file(b"last", b"CCC").expect("add last");

        img.delete(b"middle").expect("delete middle");

        assert_eq!(img.open("/first").unwrap(), b"AAA", "first intact");
        assert!(img.stat("/middle").is_err(), "middle gone");
        assert_eq!(img.open("/last").unwrap(), b"CCC", "last intact");
    }

    #[test]
    fn delete_rejects_invalid_names() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        assert!(img.delete(b"").is_err(), "empty name");
        assert!(img.delete(b"bad/name").is_err(), "slash");
        assert!(img.delete(b"nul\0x").is_err(), "null byte");
    }

    #[test]
    fn delete_leaves_volume_byte_identical_on_failure() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"real", b"data").expect("setup");
        let mut pre = Vec::with_capacity(16 * SECTOR_SIZE);
        for s in 0..16 {
            pre.extend_from_slice(&img.read_sectors(s, 1).unwrap());
        }
        let _ = img.delete(b"ghost").unwrap_err();
        let mut post = Vec::with_capacity(16 * SECTOR_SIZE);
        for s in 0..16 {
            post.extend_from_slice(&img.read_sectors(s, 1).unwrap());
        }
        assert_eq!(pre, post, "volume bytes unchanged after failed delete");
    }

    // Directory growth

    #[test]
    fn subdir_extends_in_place_when_next_sector_free() {
        // The new directory can extend into the free sector immediately after it.
        let mut buf = Cursor::new(vec![0u8; 32 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 32, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();

        let sub = img.mkdir(b"growable").expect("mkdir");
        assert_eq!(sub, 3, "sub at sector 3");

        img.try_extend_dir_in_place(sub).expect("in-place extend");

        // Self-entry now reports size = 2 * 512 = 1024.
        let sub_sector = img.read_sectors(sub, 1).unwrap();
        let self_entry = DirEntry::parse(&sub_sector[..DIR_ENTRY_SIZE]).unwrap();
        assert_eq!(
            self_entry.size,
            2 * i64::try_from(SECTOR_SIZE).unwrap(),
            "self-entry size doubled"
        );

        // Parent entry (in root) mirrors new size.
        let root_entries = root_children(&mut img);
        assert_eq!(
            root_entries[0].size,
            2 * i64::try_from(SECTOR_SIZE).unwrap(),
            "parent entry mirrors self-entry size"
        );

        // Extension sector (sub+1 = 4) is zero-filled.
        let extension_sector = img.read_sectors(4, 1).unwrap();
        assert!(
            extension_sector.iter().all(|&b| b == 0),
            "extension sector is all zeros"
        );

        // Bitmap: bits 0,1 (format) + 2 (sub) + 3 (sub's extension).
        let bitmap = img.read_bitmap().unwrap();
        assert_eq!(
            bitmap[0], 0b0000_1111,
            "bits 0-3 set: format+root boundary, root, sub, sub-ext"
        );
    }

    #[test]
    fn add_file_triggers_extension_on_full_root() {
        // End-to-end via add_file. Extend root FIRST (when sector 3 is
        // still free), then pour 13 files into the extended root.
        let mut buf = Cursor::new(vec![0u8; 32 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 32, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();
        let root_clus = img.boot().root_clus;

        img.try_extend_dir_in_place(root_clus).expect("extend root");

        // Root is now 2 sectors = 16 slots. Slots 0 and 1 are structural; slot 15 is the end marker.
        for i in 0..13 {
            let name = [
                b'f',
                b'0' + u8::try_from(i / 10).unwrap(),
                b'0' + u8::try_from(i % 10).unwrap(),
            ];
            img.add_file(&name, b"x").expect("add within extended root");
        }
        assert_eq!(img.boot().root_clus, root_clus);
        assert_eq!(img.directory_capacity(root_clus).unwrap(), 16);
        let entries = img.root_dir().unwrap();
        assert_eq!(entries.len(), 14);
    }

    #[test]
    fn extension_fails_when_next_sector_allocated() {
        // Negative case: the sector after the directory is taken.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"blocker", b"x").expect("fills sector 3");

        let root_clus = img.boot().root_clus;
        let err = img.try_extend_dir_in_place(root_clus).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("cannot extend in place")
                    && message.contains("already allocated")),
            "expected blocked extension, got {err}"
        );
    }

    #[test]
    fn extend_twice_grows_to_three_sectors() {
        // Two successive extensions on a fresh subdir with plenty of
        // room after it.
        let mut buf = Cursor::new(vec![0u8; 32 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 32, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();

        let sub = img.mkdir(b"growable").expect("mkdir");
        img.try_extend_dir_in_place(sub).expect("first extend");
        img.try_extend_dir_in_place(sub).expect("second extend");

        let sub_sector = img.read_sectors(sub, 1).unwrap();
        let self_entry = DirEntry::parse(&sub_sector[..DIR_ENTRY_SIZE]).unwrap();
        assert_eq!(self_entry.size, 3 * i64::try_from(SECTOR_SIZE).unwrap());

        // Bitmap: bits 0,1 (format) + 2 (sub) + 3,4 (2 extensions). Byte 0 = 0b0001_1111.
        let bitmap = img.read_bitmap().unwrap();
        assert_eq!(bitmap[0], 0b0001_1111);

        // Both extension sectors (4 and 5) zero-filled.
        for sect in [4, 5] {
            let s = img.read_sectors(sect, 1).unwrap();
            assert!(
                s.iter().all(|&b| b == 0),
                "extension sector {sect} is zero-filled"
            );
        }
    }

    #[test]
    fn extended_subdir_accepts_slot8_entry() {
        // After extension, the slots in the new sector are usable.
        let mut buf = Cursor::new(vec![0u8; 32 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 32, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();

        let sub = img.mkdir(b"sub").expect("mkdir");
        img.try_extend_dir_in_place(sub).expect("extend");
        // Slots 2 through 14 accept children. Slot 15 is the end marker.
        for i in 0..13 {
            let name = [
                b'f',
                b'0' + u8::try_from(i / 10).unwrap(),
                b'0' + u8::try_from(i % 10).unwrap(),
            ];
            img.add_file_in(sub, &name, b"x")
                .expect("add within extended");
        }
        assert_eq!(img.directory_capacity(sub).unwrap(), 16);
        let entries = img.read_dir(sub).unwrap();
        assert_eq!(entries.len(), 14); // .. + 13 files
    }

    #[test]
    fn extension_leaves_volume_byte_identical_on_blocked_extend() {
        // A blocked extension must leave the volume unchanged.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"blocker", b"x").expect("setup");
        let root_clus = img.boot().root_clus;

        let mut pre = Vec::with_capacity(16 * SECTOR_SIZE);
        for s in 0..16 {
            pre.extend_from_slice(&img.read_sectors(s, 1).unwrap());
        }
        let _ = img.try_extend_dir_in_place(root_clus).unwrap_err();
        let mut post = Vec::with_capacity(16 * SECTOR_SIZE);
        for s in 0..16 {
            post.extend_from_slice(&img.read_sectors(s, 1).unwrap());
        }
        assert_eq!(pre, post, "volume unchanged after failed extension");
    }

    #[test]
    fn allocator_rejects_run_covering_extended_root() {
        // Check the entire root extent. Its second sector remains occupied
        // even when the corresponding allocation bit is clear.
        let mut buf = Cursor::new(vec![0u8; 32 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 32, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();
        let root_clus = img.boot().root_clus;
        assert_eq!(root_clus, 2);

        // Extend root to 2 sectors: root now spans [2, 4).
        img.try_extend_dir_in_place(root_clus).expect("extend root");

        // root at sector 2, extended to [2,4). bitmap_sects=1 so
        // sector 3 = bit 2. Clear bit 2 to simulate corruption.
        let mut bitmap = img.read_bitmap().expect("read bitmap");
        bitmap[0] &= !(1u8 << 2);
        img.write_sectors(1, &bitmap).expect("write corrupt bitmap");

        // The requested extent [3, 4) overlaps the root extent [2, 4).
        let err = img.add_file(b"evil", b"x").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("root directory extent")
                    && message.contains("bitmap likely corrupted")),
            "expected root-extent rejection on corrupt bitmap, got {err}"
        );

        // Root's extension sector should be untouched — we rejected
        // before writing. Verify by checking it's still all zeros
        // (the extension writes zeros in step 1).
        let ext_sector = img.read_sectors(3, 1).unwrap();
        assert!(
            ext_sector.iter().all(|&b| b == 0),
            "root's extension sector untouched after rejected allocation"
        );
    }

    #[test]
    fn mkdir_in_rejects_run_covering_extended_parent() {
        // Directory p occupies sectors 3 and 4 after extension. Clear bit 3
        // so sector 4 appears free. Creating a child must reject this overlap.
        let mut buf = Cursor::new(vec![0u8; 32 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 32, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();

        let p = img.mkdir(b"p").expect("mkdir p");
        assert_eq!(p, 3);
        img.try_extend_dir_in_place(p)
            .expect("extend p to 2 sectors");

        // p at sector 3 extended to [3,5); sector 4 = bit 3.
        let mut bitmap = img.read_bitmap().expect("read bitmap");
        bitmap[0] &= !(1u8 << 3);
        img.write_sectors(1, &bitmap).expect("write corrupt bitmap");

        // Allocation: first free bit is 3 → sector 4 is INSIDE p's
        // extent [3, 5). Parent-extent check must reject.
        let err = img.mkdir_in(p, b"c").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("parent directory extent")
                    && message.contains("bitmap likely corrupted")),
            "expected parent-extent rejection, got {err}"
        );

        // p's extension sector untouched (still zeros from the extend).
        let p_ext = img.read_sectors(4, 1).unwrap();
        assert!(
            p_ext.iter().all(|&b| b == 0),
            "p's extension sector untouched after rejected mkdir_in"
        );
    }

    #[test]
    fn add_file_in_rejects_run_covering_extended_parent() {
        // Reject file allocations overlapping the parent's extension sector.
        let mut buf = Cursor::new(vec![0u8; 32 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 32, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();

        let p = img.mkdir(b"p").expect("mkdir p");
        img.try_extend_dir_in_place(p).expect("extend p");

        // p at sector 3 extended; sector 4 = bit 3.
        let mut bitmap = img.read_bitmap().expect("read bitmap");
        bitmap[0] &= !(1u8 << 3);
        img.write_sectors(1, &bitmap).expect("write corrupt bitmap");

        // Single-sector add — would land at bit 3 = p's extension.
        let err = img.add_file_in(p, b"evil", b"x").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("parent directory extent")
                    && message.contains("bitmap likely corrupted")),
            "expected parent-extent rejection, got {err}"
        );

        // p's extension untouched.
        let p_ext = img.read_sectors(4, 1).unwrap();
        assert!(p_ext.iter().all(|&b| b == 0));
    }

    #[test]
    fn directory_extent_uses_ceil_division_for_nonmultiple_size() {
        // Change the self-record size to 513. Collision checks must cover
        // the same two sectors that the reader would inspect.
        let mut buf = Cursor::new(vec![0u8; 32 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 32, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();

        let p = img.mkdir(b"p").expect("mkdir p");
        assert_eq!(p, 3);
        // Extending p to cover both sectors 3 and 4 reserves bits 2 and 3.
        img.try_extend_dir_in_place(p).expect("extend");

        // Rewrite p's self-entry size from 1024 to 513 — a foreign-
        // volume-style non-multiple size. p's on-disk sectors [3, 5)
        // stay allocated (extension already set their bits).
        let mut p_sector = img.read_sectors(p, 1).unwrap();
        p_sector[SIZE_OFFSET..SIZE_OFFSET + 8].copy_from_slice(&513_i64.to_le_bytes());
        img.write_sectors(p, &p_sector).expect("rewrite size");

        // p's extension at sector 4 = bit 3.
        let mut bitmap = img.read_bitmap().expect("read bitmap");
        bitmap[0] &= !(1u8 << 3);
        img.write_sectors(1, &bitmap).expect("write corrupt bitmap");

        // add_file_in(p, ...) triggers find_free_contiguous_run, which
        // returns bit 3 → sector 4. The parent-extent check reads p's
        // self-entry (size=513), computes ceil(513/512)=2 sectors,
        // extent [3, 5). Sector 4 is inside [3, 5) → reject.
        let err = img.add_file_in(p, b"evil", b"x").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("parent directory extent")),
            "expected parent-extent rejection via ceil-size calc, got {err}"
        );
    }

    #[test]
    fn extends_nested_subdir_where_parent_is_not_root() {
        // Extending /a/b updates the entry in /a, a non-root parent.
        let mut buf = Cursor::new(vec![0u8; 32 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 32, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();

        let a = img.mkdir(b"a").expect("mkdir a");
        let b = img.mkdir_in(a, b"b").expect("mkdir /a/b");
        // /a at sector 3, /a/b at sector 4. Extension attempt on b
        // targets sector 5. Sector 5 is free (nothing there yet).
        img.try_extend_dir_in_place(b).expect("extend /a/b");

        // b's self-entry size doubled.
        let b_sector = img.read_sectors(b, 1).unwrap();
        let b_self = DirEntry::parse(&b_sector[..DIR_ENTRY_SIZE]).unwrap();
        assert_eq!(
            b_self.size,
            2 * i64::try_from(SECTOR_SIZE).unwrap(),
            "b's self-entry size doubled after extend"
        );

        // The parent directory /a must also report the new size of /a/b.
        let a_entries = img.read_dir(a).unwrap();
        // a's entries: slot 1 = .., slot 2 = b.
        assert_eq!(a_entries.len(), 2);
        assert_eq!(a_entries[1].name, b"b");
        assert_eq!(
            a_entries[1].size,
            2 * i64::try_from(SECTOR_SIZE).unwrap(),
            "parent entry for b reflects the new size"
        );

        // Root's view of /a is unchanged — only /a/b changed.
        let root_entries = root_children(&mut img);
        assert_eq!(root_entries[0].name, b"a");
        assert_eq!(
            root_entries[0].size,
            i64::try_from(SECTOR_SIZE).unwrap(),
            "root's entry for a unchanged (a didn't grow)"
        );

        // Navigation still works through both levels.
        img.add_file_in(b, b"deep", b"payload")
            .expect("add file in extended b");
        let content = img.open("/a/b/deep").expect("open /a/b/deep");
        assert_eq!(content, b"payload");
    }

    // Subdirectory relocation

    #[test]
    fn relocates_dir_when_next_sector_blocked() {
        // Directory /a occupies sector 3 and /blocker occupies sector 4.
        // Relocation therefore needs the two-sector run starting at bit 4,
        // which corresponds to sector 5.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let a = img.mkdir(b"a").expect("mkdir a");
        assert_eq!(a, 3);
        let blocker = img.mkdir(b"blocker").expect("mkdir blocker");
        assert_eq!(blocker, 4);

        // Relocate a.
        let new_a = img.relocate_dir_and_grow(a).expect("relocate a");
        assert_ne!(new_a, a, "relocation must change the cluster");
        assert_eq!(new_a, 5, "expected allocation at sector 5");

        // Root's entry for "a" now points at new_a with the new size.
        let root_entries = img.root_dir().expect("root_dir");
        let a_entry = root_entries
            .iter()
            .find(|e| e.name == b"a")
            .expect("a entry");
        assert_eq!(a_entry.clus, new_a, "root's a-entry points at new cluster");
        assert_eq!(
            a_entry.size,
            2 * i64::try_from(SECTOR_SIZE).unwrap(),
            "size reflects the grown extent"
        );

        // Navigation via "/a" works.
        let stat_a = img.stat("/a").expect("stat /a");
        assert!(stat_a.attr.is_dir());
        assert_eq!(stat_a.clus, new_a);

        // Relocation copies the old directory body, then patches the cluster
        // and size in its self-entry. This directory was created with the
        // name "a" in slot zero, so that name survives the move. A native
        // directory whose stored self-name has become "." would likewise
        // retain that spelling.
        let new_body_first = img.read_sectors(new_a, 1).expect("read new dir sector 0");
        let new_self = DirEntry::parse(&new_body_first).unwrap();
        assert_eq!(new_self.name, b"a", "name preserved from old body");
        assert_eq!(
            new_self.clus, new_a,
            "self-entry's clus matches new location"
        );
        assert_eq!(new_self.size, 2 * i64::try_from(SECTOR_SIZE).unwrap());

        // Bitmap: new bits set (bits 4,5 for sectors 5,6); old bit cleared (bit 2 for sector 3).
        let bitmap = img.read_bitmap().expect("read bitmap");
        assert_eq!(
            bitmap[0], 0b0011_1011,
            "bits 0,1 (format) + 3 (blocker) + 4,5 (new a) = 0b0011_1011; bit 2 (old a) cleared"
        );

        // Blocker and its content are unaffected.
        let blocker_entry = root_entries
            .iter()
            .find(|e| e.name == b"blocker")
            .expect("blocker entry");
        assert_eq!(blocker_entry.clus, 4);
    }

    #[test]
    fn relocation_rejects_root() {
        // Root relocation requires updating the boot record.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let root = img.boot().root_clus;
        let err = img.relocate_dir_and_grow(root).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("root directory relocation")
                    && message.contains("root_clus")),
            "expected an error identifying the boot record update, got {err}"
        );
    }

    #[test]
    fn relocation_cascades_dotdot_for_subdir_children() {
        // Directory /a occupies sector 3. Its child and /blocker occupy
        // sectors 4 and 5. Relocation starts at sector 6 and must update
        // the child's `..` entry to point there.
        let mut buf = Cursor::new(vec![0u8; 32 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 32, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();

        let a = img.mkdir(b"a").expect("mkdir a");
        assert_eq!(a, 3);
        let sub = img.mkdir_in(a, b"sub").expect("mkdir /a/sub");
        assert_eq!(sub, 4);
        let _blocker = img.mkdir(b"blocker").expect("mkdir blocker");

        // Relocate a. This must update sub's `..` entry.
        let new_a = img.relocate_dir_and_grow(a).expect("relocate a");
        assert_ne!(new_a, a);

        // sub didn't move.
        let sub_stat = img.stat("/a/sub").expect("stat /a/sub after relocation");
        assert_eq!(sub_stat.clus, sub, "sub cluster unchanged");

        // sub's `..` entry now points at new_a, NOT at the old cluster 3.
        let sub_body = img.read_sectors(sub, 1).expect("read sub sector 0");
        let sub_dotdot =
            DirEntry::parse(&sub_body[DIR_ENTRY_SIZE..2 * DIR_ENTRY_SIZE]).expect("parse sub's ..");
        assert_eq!(sub_dotdot.name, b"..");
        assert_eq!(
            sub_dotdot.clus, new_a,
            "cascade: sub's `..` points at a's new cluster"
        );

        // Full path navigation through the relocated chain works.
        img.add_file_in(sub, b"deep.txt", b"still reachable")
            .expect("add");
        let content = img.open("/a/sub/deep.txt").expect("open /a/sub/deep.txt");
        assert_eq!(content, b"still reachable");
    }

    #[test]
    fn relocation_carries_file_children() {
        // File children have no `..` — they're carried along as bytes
        // in the directory body copy. Verify that after relocation,
        // files inside the relocated directory are still reachable
        // AND still point at their original content sectors (files
        // don't move).
        let mut buf = Cursor::new(vec![0u8; 32 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut buf, 32, 0, 0).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, 0).unwrap();

        let a = img.mkdir(b"a").expect("mkdir a");
        img.add_file_in(a, b"f.txt", b"payload-alpha")
            .expect("add /a/f.txt");
        // File sits at whatever sector add_file_in chose. We want to
        // preserve the file's cluster across a's relocation.
        let f_before = img.stat("/a/f.txt").expect("stat f.txt");
        let f_clus_before = f_before.clus;

        // Block a's extension so relocation kicks in. a's next sector
        // depends on where f.txt landed — simplest is to allocate
        // enough stuff that a's extension target is occupied.
        let _b = img.mkdir(b"b").expect("mkdir b");

        let new_a = img.relocate_dir_and_grow(a).expect("relocate");
        assert_ne!(new_a, a);

        // File still reachable via /a/f.txt, still at same cluster.
        let f_after = img.stat("/a/f.txt").expect("stat after");
        assert_eq!(f_after.clus, f_clus_before, "file doesn't move");
        let content = img.open("/a/f.txt").expect("open after");
        assert_eq!(content, b"payload-alpha");
    }

    #[test]
    fn add_file_in_triggers_relocation_via_grow_dir() {
        // Integration test: add_file_in hits a full-and-blocked subdir,
        // and grow_dir's fallback to relocate_dir_and_grow handles it
        // transparently. Caller sees a successful add; the subdir's
        // cluster changes under the hood.
        let buf = Cursor::new(vec![0u8; 32 * SECTOR_SIZE]);
        let mut source = buf;
        RedSeaFormatter::format(&mut source, 32, 0, 0).expect("format");
        source.set_position(0);
        let mut img = RedSeaImage::mount(source, 0).unwrap();

        // Create subdir "s", fill it to capacity (5 file children).
        let s_before = img.mkdir(b"s").expect("mkdir s");
        for i in 0..5 {
            let name = [b'f', b'0' + u8::try_from(i).unwrap()];
            img.add_file_in(s_before, &name, b"x").expect("fill subdir");
        }

        // 6th add: subdir is at sector 3, sector 4 holds f0 → in-place
        // extension fails. grow_dir falls through to relocation; add
        // succeeds.
        img.add_file_in(s_before, b"late", b"arrived")
            .expect("relocate subdirectory via grow_dir");

        // Caller's s_before is stale — subdir moved. Verify through /s.
        let late_content = img
            .open("/s/late")
            .expect("new file readable after relocation");
        assert_eq!(late_content, b"arrived");
        // All 5 original files still readable.
        for i in 0..5 {
            let path = format!("/s/f{i}");
            assert_eq!(img.open(&path).unwrap(), b"x", "{path} survived relocation");
        }
    }

    #[test]
    fn mkdir_in_triggers_relocation_via_grow_dir() {
        // Same integration test for mkdir_in instead of add_file_in.
        // A full subdir with nested mkdir triggers relocation, and the
        // new subdir gets added under the relocated parent.
        let buf = Cursor::new(vec![0u8; 32 * SECTOR_SIZE]);
        let mut source = buf;
        RedSeaFormatter::format(&mut source, 32, 0, 0).expect("format");
        source.set_position(0);
        let mut img = RedSeaImage::mount(source, 0).unwrap();

        // Create "p" with 5 file children (filling its 1-sector capacity).
        let p_before = img.mkdir(b"p").expect("mkdir p");
        for i in 0..5 {
            let name = [b'c', b'0' + u8::try_from(i).unwrap()];
            img.add_file_in(p_before, &name, b"x").expect("fill parent");
        }

        // mkdir a subdir inside p. Parent p is full, sector after p is
        // blocked → grow_dir falls through to relocation; mkdir_in
        // succeeds after p is relocated.
        let child = img
            .mkdir_in(p_before, b"child")
            .expect("relocate subdirectory via mkdir_in");

        // Navigate through /p/child and add a file to verify the
        // relocation preserved the full subdirectory tree semantic.
        img.add_file_in(child, b"ok.txt", b"tree intact")
            .expect("add in child");
        let content = img.open("/p/child/ok.txt").expect("read /p/child/ok.txt");
        assert_eq!(content, b"tree intact");

        // All 5 pre-relocation files still readable via /p.
        for i in 0..5 {
            let path = format!("/p/c{i}");
            assert_eq!(img.open(&path).unwrap(), b"x", "{path} intact");
        }
    }

    // Root relocation

    #[test]
    fn root_relocation_preserves_existing_file() {
        // Check the new root cluster and previously written file contents.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let root_before = img.boot().root_clus;
        assert_eq!(root_before, 2, "fresh volume has root at sector 2");

        // Add a file so root isn't completely empty — want to verify
        // children survive the move.
        img.add_file(b"keep.txt", b"alive")
            .expect("add before relocation");

        // Relocate the root explicitly.
        let new_root = img.relocate_root_and_grow().expect("relocate root");
        assert_ne!(new_root, root_before, "root relocated to a new cluster");

        // Boot sector's in-memory cache updated.
        assert_eq!(
            img.boot().root_clus,
            new_root,
            "in-memory boot.root_clus updated"
        );

        // Pre-existing file still readable.
        let content = img
            .open("/keep.txt")
            .expect("file readable after relocation");
        assert_eq!(content, b"alive");

        // New root's self-entry reports the new cluster and new size.
        let new_root_body = img.read_sectors(new_root, 1).unwrap();
        let new_self = DirEntry::parse(&new_root_body).unwrap();
        assert_eq!(new_self.name, b".", "root's self-entry is still named '.'");
        assert_eq!(
            new_self.clus, new_root,
            "self-entry clus matches new location"
        );
        assert_eq!(
            new_self.size,
            2 * i64::try_from(SECTOR_SIZE).unwrap(),
            "root grew from 1 to 2 sectors"
        );
    }

    #[test]
    fn root_relocation_rewrites_boot_sector_on_disk() {
        // Read root_clus at byte 24 of the boot record to verify that the
        // new root is discoverable on remount.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let new_root = img.relocate_root_and_grow().expect("relocate root");

        // Read raw boot sector (drv_offset=0, so sector 0).
        let boot_bytes = img.read_sectors(0, 1).expect("read boot");
        // root_clus field is at byte offset 24 (see boot::parse).
        let on_disk_root_clus = i64::from_le_bytes(boot_bytes[24..32].try_into().unwrap());
        assert_eq!(
            on_disk_root_clus, new_root,
            "on-disk boot.root_clus field updated to new location"
        );
    }

    #[test]
    fn root_relocation_cascades_dotdot_for_subdir_children() {
        // Each immediate subdirectory stores its parent's cluster in slot 1.
        // Relocating the root must update those records to point to the new root.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();

        let a = img.mkdir(b"a").expect("mkdir /a");
        let b = img.mkdir(b"b").expect("mkdir /b");

        // Both parent links initially point to the old root.
        let root_before = img.boot().root_clus;
        let a_body = img.read_sectors(a, 1).unwrap();
        let a_dotdot = DirEntry::parse(&a_body[DIR_ENTRY_SIZE..2 * DIR_ENTRY_SIZE]).unwrap();
        assert_eq!(a_dotdot.name, b"..");
        assert_eq!(a_dotdot.clus, root_before);

        // Relocate root.
        let new_root = img.relocate_root_and_grow().expect("relocate root");

        // Both subdirs' `..` now point at new root.
        let a_body = img.read_sectors(a, 1).unwrap();
        let a_dotdot = DirEntry::parse(&a_body[DIR_ENTRY_SIZE..2 * DIR_ENTRY_SIZE]).unwrap();
        assert_eq!(a_dotdot.clus, new_root, "/a's `..` cascaded to new root");

        let b_body = img.read_sectors(b, 1).unwrap();
        let b_dotdot = DirEntry::parse(&b_body[DIR_ENTRY_SIZE..2 * DIR_ENTRY_SIZE]).unwrap();
        assert_eq!(b_dotdot.clus, new_root, "/b's `..` cascaded to new root");

        // Both subdirs still navigable (confirms reader picks up new root
        // via the cache and the on-disk structure is coherent).
        assert!(img.stat("/a").unwrap().attr.is_dir());
        assert!(img.stat("/b").unwrap().attr.is_dir());

        // Adding a file inside a subdir post-relocation still works —
        // proves the full tree semantic survived.
        img.add_file_in(a, b"post.txt", b"after")
            .expect("add after relocation");
        assert_eq!(img.open("/a/post.txt").unwrap(), b"after");
    }

    #[test]
    fn root_relocation_via_add_file_through_grow_dir() {
        // A full root with an occupied neighboring sector must relocate
        // before the next file can be appended.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let root_before = img.boot().root_clus;

        for i in 0..5 {
            let name = [b'n', b'0' + u8::try_from(i).unwrap()];
            img.add_file(&name, b"x").expect("fill root");
        }

        assert_eq!(img.boot().root_clus, root_before);
        // 6th add: root is full, sector after root is blocked → grow_dir
        // dispatches to relocate_root_and_grow.
        img.add_file(b"n5", b"y").expect("sixth add relocates root");

        // Root moved.
        assert_ne!(img.boot().root_clus, root_before, "grow_dir relocated root");

        // 6th file readable under the post-relocation root.
        assert_eq!(img.open("/n5").unwrap(), b"y");

        // All 5 prior files survived.
        for i in 0..5 {
            let path = format!("/n{i}");
            assert_eq!(img.open(&path).unwrap(), b"x", "{path} intact");
        }
    }

    #[test]
    fn fresh_bitmap_matches_templeos_allocation_origin() {
        // TempleOS uses the last bitmap sector as its bit origin. Bit 0
        // reserves that sector and bit 1 reserves the root. Changing the
        // original drive offset must leave these bitmap values unchanged.
        for &(total_sects, drv_offset) in &[(16_i64, 0_i64), (64, 88)] {
            let total_usz = usize::try_from(total_sects).unwrap();
            let drv_usz = usize::try_from(drv_offset).unwrap();
            let buf_size = (total_usz + drv_usz) * SECTOR_SIZE;
            let vbo = if drv_offset == 0 {
                0
            } else {
                u64::try_from(drv_offset).unwrap() * SECTOR_SIZE as u64
            };
            let mut buf = Cursor::new(vec![0u8; buf_size]);
            RedSeaFormatter::format(&mut buf, total_sects, drv_offset, vbo).expect("format");

            let mut img = RedSeaImage::mount(buf, vbo).expect("mount");
            let bitmap = img.read_bitmap().expect("read bitmap");

            assert_eq!(
                bitmap[0], 0b0000_0011,
                "initial bitmap byte 0 = 0b0000_0011 for drv_offset={drv_offset}, \
                 bitmap_sects=1 — bit 0 tracks the TempleOS data_area (last bitmap sector), \
                 bit 1 tracks root"
            );
            for (i, &b) in bitmap.iter().enumerate().skip(1) {
                assert_eq!(
                    b, 0,
                    "byte {i} must be zero for drv_offset={drv_offset}, got {b:#010b}"
                );
            }
        }
    }

    #[test]
    fn write_read_roundtrip_with_nonzero_drive_offset() {
        // Use a nonzero drive offset and distinct file contents so an
        // incorrect conversion between bits and sectors is observable.
        let mut buf = Cursor::new(vec![0u8; 88 * SECTOR_SIZE + 64 * SECTOR_SIZE]);
        let vbo = 88u64 * SECTOR_SIZE as u64;
        RedSeaFormatter::format(&mut buf, 64, 88, vbo).expect("format");
        buf.set_position(0);
        let mut img = RedSeaImage::mount(buf, vbo).expect("mount");

        let a = img.mkdir(b"a").expect("mkdir a");
        let b = img.mkdir_in(a, b"b").expect("mkdir /a/b");
        img.add_file(b"file.txt", b"root-level content")
            .expect("add /file.txt");
        img.add_file_in(a, b"in_a.txt", b"inside a")
            .expect("add /a/in_a.txt");
        img.add_file_in(b, b"in_b.txt", b"inside b")
            .expect("add /a/b/in_b.txt");

        // Verify via the reader's high-level APIs.
        assert_eq!(img.open("/file.txt").unwrap(), b"root-level content");
        assert_eq!(img.open("/a/in_a.txt").unwrap(), b"inside a");
        assert_eq!(img.open("/a/b/in_b.txt").unwrap(), b"inside b");

        // Verify the bitmap state reflects all allocations. Fresh: bits
        // 0,1. Each mkdir/add_file sets exactly 1 bit (all contents are
        // single-sector). 3 mkdir+file operations + 2 extra files = 5
        // bits past the initial 2 = bits 0..=6 set. Byte 0 = 0b0111_1111.
        let bitmap = img.read_bitmap().expect("read bitmap");
        assert_eq!(
            bitmap[0], 0b0111_1111,
            "initial bits 0,1 + 5 allocations (mkdir a, mkdir b, 3 files) = bits 0..=6"
        );

        // Structure check: stat each path via the reader's directory walk.
        let stat_a = img.stat("/a").unwrap();
        assert!(stat_a.attr.is_dir());
        let stat_b = img.stat("/a/b").unwrap();
        assert!(stat_b.attr.is_dir());
        let stat_file = img.stat("/file.txt").unwrap();
        assert!(!stat_file.attr.is_dir());
    }

    #[test]
    fn delete_rejects_bogus_parent_cluster() {
        // Invalid parent clusters must fail before any deletion is written.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();

        // Out-of-range cluster: past volume_end=16.
        let err = img.delete_in(99999, b"x").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("volume_end")),
            "expected volume_end rejection, got {err}"
        );

        // Reserved-region cluster: boot sector.
        let err = img.delete_in(0, b"x").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("reserved") || message.contains("data_area")
                    || message.contains("directory")),
            "expected reserved-region rejection, got {err}"
        );

        // Negative cluster.
        let err = img.delete_in(-1, b"x").unwrap_err();
        assert!(
            matches!(
                &err,
                RedSeaError::InvalidField {
                    field: "cluster",
                    value: -1
                }
            ),
            "expected negative-cluster rejection, got {err}"
        );

        // Valid data cluster pointing at non-directory (file) content.
        img.add_file(b"f.txt", b"bytes").expect("setup file");
        // Content lands at sector 3. First 2 bytes of sector 3 are
        // content bytes, not a valid DIR attr.
        let err = img.delete_in(3, b"x").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { .. }),
            "expected structural rejection of non-directory parent, got {err}"
        );
    }

    #[test]
    fn delete_content_sector_bytes_preserved() {
        // Inspect the data sector directly after Paladin marks the record deleted.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"recoverable", b"important data")
            .expect("add");
        let content_before = img.read_sectors(3, 1).unwrap();
        img.delete(b"recoverable").expect("delete");
        let content_after = img.read_sectors(3, 1).unwrap();
        assert_eq!(
            content_before, content_after,
            "content sector untouched by delete"
        );
        assert_eq!(&content_after[..14], b"important data");
    }

    #[test]
    fn mkdir_rejects_bogus_parent_cluster() {
        // Check both the sector range and the self-record of a proposed
        // parent before changing the volume.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();

        // Out-of-range cluster: sector 99999 is way past volume_end=16.
        let err = img.mkdir_in(99999, b"bogus").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("volume_end")),
            "expected volume_end rejection, got {err}"
        );

        // Reserved-region cluster: sector 0 is the boot sector.
        let err = img.mkdir_in(0, b"bogus").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("reserved") || message.contains("data_area")
                    || message.contains("directory")),
            "expected reserved-region rejection, got {err}"
        );

        // Negative cluster.
        let err = img.mkdir_in(-1, b"bogus").unwrap_err();
        assert!(
            matches!(
                &err,
                RedSeaError::InvalidField {
                    field: "cluster",
                    value: -1
                }
            ),
            "expected negative-cluster rejection, got {err}"
        );

        // Same checks for add_file_in.
        let err = img.add_file_in(99999, b"bogus", b"x").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("volume_end")),
            "expected volume_end rejection for add_file_in, got {err}"
        );
    }

    #[test]
    fn mkdir_rejects_parent_cluster_pointing_at_file_content() {
        // The cluster is in range, but the file data lacks a valid directory
        // self-record. Reject it before writing.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"f.txt", b"file content bytes")
            .expect("add file");
        // File's content lands at sector 3 (first free data sector on
        // fresh volume). Sector 3's first byte is 'f' = 0x66, attr
        // bytes don't decode as DIR → read_dir's slot-0 check rejects.
        let err = img.mkdir_in(3, b"bogus").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { .. }),
            "expected structural rejection of non-directory parent, got {err}"
        );
    }

    #[test]
    fn build_subdir_sector_layout_is_exact() {
        // Unit-test the subdir-body builder directly, bypassing any
        // RedSeaImage state. Verifies on-disk offsets for both entries.
        let sector = build_subdir_sector(b"mydir", 42, 10);

        // Slot 0: attr at bytes 0..2, name "mydir" at NAME_OFFSET,
        // clus=42 at CLUS_OFFSET, size=512 at SIZE_OFFSET.
        let expected_attr = attr_raw::DIR | attr_raw::CONTIGUOUS;
        assert_eq!(
            u16::from_le_bytes([sector[0], sector[1]]),
            expected_attr,
            "slot 0 attr"
        );
        assert_eq!(
            &sector[NAME_OFFSET..NAME_OFFSET + 5],
            b"mydir",
            "slot 0 name"
        );
        assert_eq!(sector[NAME_OFFSET + 5], 0, "name null terminator");
        let clus0 = i64::from_le_bytes(sector[CLUS_OFFSET..CLUS_OFFSET + 8].try_into().unwrap());
        assert_eq!(clus0, 42, "slot 0 clus");
        let size0 = i64::from_le_bytes(sector[SIZE_OFFSET..SIZE_OFFSET + 8].try_into().unwrap());
        assert_eq!(size0, 512, "slot 0 size");

        // Slot 1: at byte offset 64. attr+name+clus=10+size=0.
        assert_eq!(
            u16::from_le_bytes([sector[64], sector[65]]),
            expected_attr,
            "slot 1 attr"
        );
        assert_eq!(
            &sector[64 + NAME_OFFSET..64 + NAME_OFFSET + 2],
            b"..",
            "slot 1 name"
        );
        let clus1 = i64::from_le_bytes(
            sector[64 + CLUS_OFFSET..64 + CLUS_OFFSET + 8]
                .try_into()
                .unwrap(),
        );
        assert_eq!(clus1, 10, "slot 1 clus (parent)");
        let size1 = i64::from_le_bytes(
            sector[64 + SIZE_OFFSET..64 + SIZE_OFFSET + 8]
                .try_into()
                .unwrap(),
        );
        assert_eq!(size1, 0, "slot 1 size (parent pointer has no data)");

        // Slots 2-7: zeros.
        for i in 2..8 {
            let start = i * DIR_ENTRY_SIZE;
            let end = start + DIR_ENTRY_SIZE;
            assert!(
                sector[start..end].iter().all(|&b| b == 0),
                "slot {i} is zero"
            );
        }
    }

    // Renaming and moving files and directories

    #[test]
    fn rename_in_place_happy_path() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"old.txt", b"content").expect("add");
        img.rename_place(b"old.txt", b"new.txt").expect("rename");

        // New name resolves; old name does not.
        let entry = img.stat("/new.txt").expect("new name resolves");
        assert_eq!(entry.size, 7, "size preserved");
        assert!(img.stat("/old.txt").is_err(), "old name does not resolve");

        // Content still readable via the new name.
        let bytes = img.open("/new.txt").expect("read");
        assert_eq!(bytes, b"content");
    }

    #[test]
    fn rename_in_place_leaves_no_tombstone() {
        // An in-place rename edits the original slot and leaves no tombstone.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"old", b"x").expect("add");
        img.rename_place(b"old", b"new").expect("rename");

        let entries = root_children(&mut img);
        assert_eq!(entries.len(), 1, "exactly one entry remains");
        assert_eq!(entries[0].name, b"new", "entry was renamed in place");
        assert!(!entries[0].attr.is_deleted(), "no tombstone");
    }

    #[test]
    fn rename_in_place_clears_residue() {
        // Rename long → short must zero the trailing bytes of the
        // name field, or the on-disk entry leaves dangling characters
        // past the null terminator.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"LongFilename.HC", b"x").expect("add");
        img.rename_place(b"LongFilename.HC", b"A").expect("rename");

        // The renamed file occupies slot 2, immediately after the root's parent record.
        let root_clus = img.boot().root_clus;
        let sector = img.read_sectors(root_clus, 1).expect("read");
        let name_start = 2 * DIR_ENTRY_SIZE + NAME_OFFSET;
        let name_bytes = &sector[name_start..name_start + DIR_FILENAME_LEN];
        assert_eq!(name_bytes[0], b'A', "first byte is new name");
        assert_eq!(name_bytes[1], 0, "null terminator at position 1");
        assert!(
            name_bytes[2..].iter().all(|&b| b == 0),
            "trailing bytes all zero (no residue from {:?})",
            b"LongFilename.HC"
        );
    }

    #[test]
    fn rename_in_place_idempotent() {
        // rename(X → X) is a valid no-op. Verify no disk write occurs
        // by checking the bitmap stays byte-identical (a no-op would
        // never allocate/free, but even write_sectors touching the
        // directory sector would be wasted work).
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"same", b"x").expect("add");
        let bitmap_before = img.read_bitmap().unwrap();

        img.rename_place(b"same", b"same").expect("no-op");

        assert!(img.stat("/same").is_ok(), "entry still present");
        let bitmap_after = img.read_bitmap().unwrap();
        assert_eq!(bitmap_before, bitmap_after, "bitmap unchanged");
    }

    #[test]
    fn rename_in_happy_path_preserves_tombstone() {
        // Paladin appends "new" pointing to the original content and marks "old" deleted.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"old", b"abc").expect("add");
        let old_clus = img.stat("/old").unwrap().clus;

        img.rename(b"old", b"new").expect("rename");

        let entries = root_children(&mut img);
        assert_eq!(entries.len(), 2, "tombstone + new = 2 entries");

        // First entry (slot 2) is the original, now tombstoned.
        assert_eq!(entries[0].name, b"old", "old name preserved");
        assert!(entries[0].attr.is_deleted(), "old is tombstoned");
        assert_eq!(entries[0].clus, old_clus, "old's clus preserved");

        // Second entry (slot 3) is the new live entry.
        assert_eq!(entries[1].name, b"new", "new name exists");
        assert!(!entries[1].attr.is_deleted(), "new is live");
        assert_eq!(entries[1].clus, old_clus, "new points at same content");

        // Content readable via the new name.
        let bytes = img.open("/new").expect("read");
        assert_eq!(bytes, b"abc");
        // Content NOT reachable via the old name (tombstone filtered).
        assert!(img.stat("/old").is_err(), "old path is invisible");
    }

    #[test]
    fn rename_in_idempotent() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"x", b"y").expect("add");
        let bitmap_before = img.read_bitmap().unwrap();
        let entries_before = img.root_dir().unwrap();

        img.rename(b"x", b"x").expect("no-op");

        assert_eq!(
            img.read_bitmap().unwrap(),
            bitmap_before,
            "bitmap unchanged"
        );
        assert_eq!(
            img.root_dir().unwrap().len(),
            entries_before.len(),
            "no tombstone added"
        );
    }

    #[test]
    fn rename_preserves_attr_size_datetime() {
        // Verifies build_renamed_entry actually carries over the
        // source entry's metadata fields (not just the clus).
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"a", b"hello").expect("add");

        let before = img.stat("/a").unwrap();
        img.rename(b"a", b"b").expect("rename");
        let after = img.stat("/b").unwrap();

        assert_eq!(after.attr.raw(), before.attr.raw(), "attr preserved");
        assert_eq!(after.size, before.size, "size preserved");
        assert_eq!(after.clus, before.clus, "clus preserved");
        assert_eq!(after.datetime, before.datetime, "datetime preserved");
    }

    #[test]
    fn rename_bitmap_invariance() {
        // Neither rename_in_place nor rename_in should touch the
        // allocation bitmap — they only rewrite directory slots.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"a", b"content").expect("add");
        let bitmap_before = img.read_bitmap().unwrap();

        img.rename_place(b"a", b"b").expect("rename in place");
        assert_eq!(
            img.read_bitmap().unwrap(),
            bitmap_before,
            "rename_in_place left bitmap byte-identical"
        );

        img.rename(b"b", b"c").expect("rename copy-delete");
        assert_eq!(
            img.read_bitmap().unwrap(),
            bitmap_before,
            "rename_in left bitmap byte-identical"
        );
    }

    #[test]
    fn rename_not_found() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        assert!(img.rename_place(b"nope", b"new").is_err());
        assert!(img.rename(b"nope", b"new").is_err());
    }

    #[test]
    fn rename_directory_updates_self_record() {
        // A rename preserves the directory's cluster and its children's
        // parent links.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let subdir_clus = img.mkdir(b"subdir").expect("mkdir");

        img.rename_place(b"subdir", b"renamed_a")
            .expect("rename_in_place dir");
        // Path resolves under new name; cluster unchanged.
        let entry = img
            .stat("/renamed_a")
            .expect("dir reachable under new name");
        assert!(entry.attr.is_dir());
        assert_eq!(entry.clus, subdir_clus, "cluster unchanged by rename");
        assert!(img.stat("/subdir").is_err(), "old name no longer resolves");

        // Read slot 0 directly because read_dir skips the self-record.
        let body = img.read_sectors(subdir_clus, 1).unwrap();
        let slot0 = DirEntry::parse(&body).unwrap();
        assert_eq!(
            slot0.name, b"renamed_a",
            "directory self-record retains the new name"
        );

        // Now exercise rename_in (copy-then-delete) on the same dir.
        img.rename(b"renamed_a", b"renamed_b")
            .expect("rename_in dir");
        let entry = img
            .stat("/renamed_b")
            .expect("dir reachable under second new name");
        assert_eq!(entry.clus, subdir_clus);
        assert!(img.stat("/renamed_a").is_err());

        // Slot 0 cascade landed for the copy-then-delete variant too.
        let body = img.read_sectors(subdir_clus, 1).unwrap();
        let slot0 = DirEntry::parse(&body).unwrap();
        assert_eq!(slot0.name, b"renamed_b");
    }

    #[test]
    fn rename_duplicate_live_refused() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"a", b"1").expect("add a");
        img.add_file(b"b", b"2").expect("add b");

        assert!(
            img.rename_place(b"a", b"b").is_err(),
            "rename_in_place refuses collision with live entry"
        );
        assert!(
            img.rename(b"a", b"b").is_err(),
            "rename_in refuses collision with live entry"
        );

        // Both entries still present and readable.
        assert_eq!(img.open("/a").unwrap(), b"1");
        assert_eq!(img.open("/b").unwrap(), b"2");
    }

    #[test]
    fn rename_tombstone_collision_allowed() {
        // Only a live destination name would block this rename.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"ghost", b"dead").expect("add ghost");
        img.delete(b"ghost").expect("delete ghost");
        // Directory now has one tombstone named "ghost".

        img.add_file(b"live", b"alive").expect("add live");
        img.rename_place(b"live", b"ghost")
            .expect("rename past tombstone OK");

        assert_eq!(
            img.open("/ghost").unwrap(),
            b"alive",
            "new ghost is the live one"
        );
    }

    #[test]
    fn rename_invalid_names_refused() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"a", b"x").expect("add");

        // Empty
        assert!(img.rename_place(b"a", b"").is_err());
        assert!(img.rename(b"a", b"").is_err());
        // Too long (DIR_FILENAME_LEN = 38; max name is 37 bytes + null)
        let long = vec![b'x'; 38];
        assert!(img.rename_place(b"a", &long).is_err());
        assert!(img.rename(b"a", &long).is_err());
        // Null byte
        assert!(img.rename_place(b"a", b"foo\0bar").is_err());
        assert!(img.rename(b"a", b"foo\0bar").is_err());
        // Forward slash
        assert!(img.rename_place(b"a", b"foo/bar").is_err());
        assert!(img.rename(b"a", b"foo/bar").is_err());
    }

    #[test]
    fn move_in_across_dirs_happy_path() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.mkdir(b"target_dir").expect("mkdir");
        img.add_file(b"file.txt", b"payload").expect("add");

        let root_clus = img.boot().root_clus;
        let target_clus = img.stat("/target_dir").unwrap().clus;

        img.move_in(root_clus, b"file.txt", target_clus, b"file.txt")
            .expect("move");

        // File is now inside target_dir, not in root.
        assert!(
            img.stat("/file.txt").is_err(),
            "no longer in root (tombstoned)"
        );
        let bytes = img
            .open("/target_dir/file.txt")
            .expect("readable at new path");
        assert_eq!(bytes, b"payload");

        // The old name remains visible in the root's raw listing.
        let root_entries = img.root_dir().unwrap();
        let ghost = root_entries
            .iter()
            .find(|e| e.name == b"file.txt")
            .expect("tombstone present");
        assert!(ghost.attr.is_deleted(), "tombstone bit set");
    }

    #[test]
    fn move_in_with_rename() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.mkdir(b"dst").expect("mkdir");
        img.add_file(b"original", b"data").expect("add");

        let root_clus = img.boot().root_clus;
        let dst_clus = img.stat("/dst").unwrap().clus;

        img.move_in(root_clus, b"original", dst_clus, b"renamed")
            .expect("move-with-rename");

        assert!(img.stat("/original").is_err());
        assert!(img.stat("/dst/original").is_err());
        assert_eq!(img.open("/dst/renamed").unwrap(), b"data");
    }

    #[test]
    fn move_in_same_parent_is_rename() {
        // Behavioral equivalence: move_in(p, a, p, b) should produce
        // the same on-disk result as rename_in(p, a, b). We verify by
        // comparing directory state across two parallel volumes.
        let mut via_move = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        via_move.add_file(b"a", b"xyz").expect("add");
        let rc_move = via_move.boot().root_clus;
        via_move
            .move_in(rc_move, b"a", rc_move, b"b")
            .expect("move");

        let mut via_rename = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        via_rename.add_file(b"a", b"xyz").expect("add");
        via_rename.rename(b"a", b"b").expect("rename");

        // Read root sector from each and compare byte-for-byte.
        let move_root = via_move.read_sectors(rc_move, 1).unwrap();
        let rc_rename = via_rename.boot().root_clus;
        let rename_root = via_rename.read_sectors(rc_rename, 1).unwrap();
        assert_eq!(
            move_root, rename_root,
            "move_in same-parent is byte-identical to rename_in"
        );
    }

    #[test]
    fn move_in_not_found_in_src() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.mkdir(b"dst").expect("mkdir");
        let root_clus = img.boot().root_clus;
        let dst_clus = img.stat("/dst").unwrap().clus;

        assert!(
            img.move_in(root_clus, b"missing", dst_clus, b"missing")
                .is_err()
        );
    }

    #[test]
    fn move_in_duplicate_in_dst_refused() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.mkdir(b"dst").expect("mkdir");
        img.add_file(b"file", b"src-content").expect("add src");

        let root_clus = img.boot().root_clus;
        let dst_clus = img.stat("/dst").unwrap().clus;
        img.add_file_in(dst_clus, b"file", b"dst-content")
            .expect("add dst");

        // Both dirs have a live "file"; move should refuse the collision.
        assert!(img.move_in(root_clus, b"file", dst_clus, b"file").is_err());

        // Both files intact.
        assert_eq!(img.open("/file").unwrap(), b"src-content");
        assert_eq!(img.open("/dst/file").unwrap(), b"dst-content");
    }

    #[test]
    fn move_directory_updates_parent_record() {
        // The moved directory keeps its cluster. Its own parent link must
        // point to the destination.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let src_dir_clus = img.mkdir(b"src_dir").expect("mkdir src");
        let dst_clus = img.mkdir(b"dst_parent").expect("mkdir dst");

        let root_clus = img.boot().root_clus;
        img.move_in(root_clus, b"src_dir", dst_clus, b"src_dir")
            .expect("cross-parent dir move succeeds");

        // Old path gone.
        assert!(img.stat("/src_dir").is_err());
        // New path resolves; dir's cluster unchanged.
        let entry = img.stat("/dst_parent/src_dir").expect("dir at new path");
        assert!(entry.attr.is_dir());
        assert_eq!(entry.clus, src_dir_clus, "cluster unchanged across move");

        // Inspect slot 1 in the moved directory's first sector.
        let body = img.read_sectors(src_dir_clus, 1).unwrap();
        // Slot 1 is at byte DIR_ENTRY_SIZE; CLUS_OFFSET within entry.
        let dotdot_clus = i64::from_le_bytes(
            body[DIR_ENTRY_SIZE + CLUS_OFFSET..DIR_ENTRY_SIZE + CLUS_OFFSET + 8]
                .try_into()
                .unwrap(),
        );
        assert_eq!(
            dotdot_clus, dst_clus,
            "dir's `..` updated to point at new parent (dst_clus)"
        );
    }

    #[test]
    fn move_in_bitmap_invariance() {
        // Moving a file across directories should NEVER touch the
        // content bitmap — only directory entries move.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.mkdir(b"dst").expect("mkdir");
        img.add_file(b"f", b"immortal bytes").expect("add");

        let bitmap_before = img.read_bitmap().unwrap();

        let root_clus = img.boot().root_clus;
        let dst_clus = img.stat("/dst").unwrap().clus;
        img.move_in(root_clus, b"f", dst_clus, b"f").expect("move");

        let bitmap_after = img.read_bitmap().unwrap();
        assert_eq!(
            bitmap_before, bitmap_after,
            "move_in left bitmap byte-identical (no content sectors touched)"
        );
    }

    // Parent growth, extended filenames and deleted-name collisions

    #[test]
    fn rename_in_grows_parent_when_full() {
        // The first file occupies the sector after root. Renaming in a full
        // root therefore requires relocating it before appending the new entry.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let root_clus_before = img.boot().root_clus;
        for i in 0..5u8 {
            let name = [b'f', b'0' + i];
            img.add_file(&name, b"x").expect("add");
        }
        assert_eq!(img.boot().root_clus, root_clus_before);
        assert_eq!(img.directory_capacity(root_clus_before).unwrap(), 8);
        assert_eq!(root_children(&mut img).len(), 5);

        // Rename one of them — triggers grow_dir path.
        img.rename(b"f3", b"renamed").expect("rename past full");

        // The new name resolves through the relocated root.
        assert!(img.stat("/renamed").is_ok(), "new name resolves");
        assert!(img.stat("/f3").is_err(), "old name tombstoned");

        // The other four files are still intact at their original names.
        for i in 0..5u8 {
            if i == 3 {
                continue;
            }
            let name = [b'f', b'0' + i];
            let path = format!("/{}", std::str::from_utf8(&name).unwrap());
            assert!(img.stat(&path).is_ok(), "{path} still present");
        }

        let root_clus_after = img.boot().root_clus;
        assert_ne!(root_clus_after, root_clus_before);
        assert_eq!(img.directory_capacity(root_clus_after).unwrap(), 16);
    }

    #[test]
    fn move_in_grows_dst_parent_when_full() {
        // Fill a dst subdir to capacity, then move a file from root
        // into it. This exercises the grow_dir path on DST (with SRC
        // untouched by grow — the critical invariant of move_in).
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.mkdir(b"target").expect("mkdir");
        let target_clus = img.stat("/target").unwrap().clus;
        // target has 1 sector = 8 slots, with slot 0 = self and slot 1
        // = `..`, and an end marker, leaving room for 5 children.
        for i in 0..5u8 {
            let name = [b't', b'0' + i];
            img.add_file_in(target_clus, &name, b"x")
                .expect("add to target");
        }
        // Add one file in root to move.
        img.add_file(b"mover", b"contents").expect("add mover");

        let root_clus = img.boot().root_clus;
        img.move_in(root_clus, b"mover", target_clus, b"mover")
            .expect("move with grow on dst");

        // Moved successfully: present in target, tombstoned in root.
        assert!(img.stat("/target/mover").is_ok(), "new location");
        assert!(img.stat("/mover").is_err(), "old location gone");
        assert_eq!(img.open("/target/mover").unwrap(), b"contents");

        // A full destination can relocate. Resolve its current cluster by path.
        let target_clus_now = img.stat("/target").unwrap().clus;
        let capacity = img.directory_capacity(target_clus_now).unwrap();
        assert!(
            capacity >= 16,
            "target capacity {capacity} must be ≥ 16 after grow \
             (old_clus={target_clus}, current_clus={target_clus_now})"
        );

        // All 5 original target files still intact.
        for i in 0..5u8 {
            let name = [b't', b'0' + i];
            let path = format!("/target/{}", std::str::from_utf8(&name).unwrap());
            assert!(img.stat(&path).is_ok(), "{path} still present");
        }
    }

    #[test]
    fn rename_extended_ascii_names() {
        // The TempleOS char_bmp_filename (REDSEA-SPEC §6.4) accepts 0x80-0xFF
        // for extended graphics characters. Verify rename preserves them.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();

        // Use a name with high-bit bytes. The TempleOS character set includes
        // arrows, block characters, etc.; 0xC2 ("Â" in latin-1, or the
        // first byte of a multi-byte UTF-8 sequence — either way, it's
        // a valid RedSea filename byte).
        let original: &[u8] = &[0xC2, 0x80, b'f'];
        let renamed: &[u8] = &[0xC2, 0x81, b'g'];

        img.add_file(original, b"extended ascii").expect("add");
        // rename_in (copy-then-delete) with high-byte names.
        img.rename(original, renamed).expect("rename");

        // Read back via read_dir and verify name bytes round-trip.
        let entries = root_children(&mut img);
        let live: Vec<&DirEntry> = entries.iter().filter(|e| !e.attr.is_deleted()).collect();
        assert_eq!(live.len(), 1, "one live entry");
        assert_eq!(live[0].name, renamed, "renamed bytes preserved");

        // Tombstone has old name bytes too.
        let tombstones: Vec<&DirEntry> = entries.iter().filter(|e| e.attr.is_deleted()).collect();
        assert_eq!(tombstones.len(), 1, "one tombstone");
        assert_eq!(
            tombstones[0].name, original,
            "old name bytes preserved in tombstone"
        );

        // rename_in_place also works — do a second rename in place.
        let final_name: &[u8] = &[0xC2, 0x82, b'h'];
        img.rename_place(renamed, final_name)
            .expect("rename in place");
        let entries = root_children(&mut img);
        let live: Vec<&DirEntry> = entries.iter().filter(|e| !e.attr.is_deleted()).collect();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].name, final_name, "in-place name preserved");
    }

    #[test]
    fn rename_in_tombstone_collision_allowed() {
        // Renaming to "ghost" can reuse the deleted name while retaining both old records.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"ghost", b"dead").expect("add ghost");
        img.delete(b"ghost").expect("delete ghost");
        // Directory now has one tombstone named "ghost".

        img.add_file(b"live", b"alive").expect("add live");
        img.rename(b"live", b"ghost")
            .expect("rename past tombstone OK");

        // New live "ghost" is reachable.
        assert_eq!(img.open("/ghost").unwrap(), b"alive");

        // Directory now contains: slot 2 = tombstone "ghost" (original),
        // slot 3 = tombstone "live" (from rename), slot 4 = live "ghost".
        let entries = root_children(&mut img);
        let tombstones: Vec<&DirEntry> = entries.iter().filter(|e| e.attr.is_deleted()).collect();
        assert_eq!(
            tombstones.len(),
            2,
            "two tombstones: original ghost + live-tombstoned-by-rename"
        );
        let live: Vec<&DirEntry> = entries.iter().filter(|e| !e.attr.is_deleted()).collect();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].name, b"ghost");
    }

    // ------------------------------------------------------------------
    // Empty-directory removal
    // ------------------------------------------------------------------

    #[test]
    fn rmdir_empty_directory_succeeds() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.mkdir(b"empty").expect("mkdir");

        // Pre-state: directory is present and reachable.
        assert!(img.stat("/empty").is_ok());

        img.rmdir(b"empty").expect("rmdir");

        // Post-state: path no longer resolves (tombstoned).
        assert!(img.stat("/empty").is_err(), "tombstoned and gone");

        // But the directory's slot is still on disk as a tombstone.
        let entries = img.root_dir().unwrap();
        let tombstones: Vec<&DirEntry> = entries.iter().filter(|e| e.attr.is_deleted()).collect();
        assert_eq!(tombstones.len(), 1);
        assert_eq!(tombstones[0].name, b"empty");
        assert!(tombstones[0].attr.is_dir(), "tombstone preserves DIR attr");
    }

    #[test]
    fn rmdir_non_empty_refused() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let dir_clus = img.mkdir(b"full").expect("mkdir");
        img.add_file_in(dir_clus, b"child", b"data")
            .expect("add child");

        let err = img.rmdir(b"full").expect_err("should refuse");
        match err {
            RedSeaError::InvariantViolation { message } => {
                assert!(
                    message.contains("contains"),
                    "error mentions contents: {message}"
                );
                assert!(
                    message.contains("1 live"),
                    "error counts entries: {message}"
                );
            }
            other => panic!("wrong error: {other:?}"),
        }

        // Directory still reachable.
        assert!(img.stat("/full").is_ok());
        assert!(img.stat("/full/child").is_ok());
    }

    #[test]
    fn rmdir_on_file_refused() {
        // rmdir_in refuses non-directory targets. Symmetric to
        // delete_in refusing directory targets. Both endpoints
        // together give callers a sound typing discipline.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"file.txt", b"content").expect("add file");

        let err = img.rmdir(b"file.txt").expect_err("should refuse");
        match err {
            RedSeaError::InvariantViolation { message } => {
                assert!(
                    message.contains("non-directory"),
                    "error mentions non-dir: {message}"
                );
            }
            other => panic!("wrong error: {other:?}"),
        }

        // File still reachable.
        assert_eq!(img.open("/file.txt").unwrap(), b"content");
    }

    #[test]
    fn rmdir_allows_after_children_deleted() {
        // A directory containing only deleted children qualifies for nonrecursive removal.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let d = img.mkdir(b"stage").expect("mkdir");
        img.add_file_in(d, b"a", b"aa").expect("add a");
        img.add_file_in(d, b"b", b"bb").expect("add b");

        // Can't rmdir while non-empty.
        assert!(img.rmdir(b"stage").is_err(), "non-empty rejected");

        // Delete children.
        img.delete_in(d, b"a").expect("del a");
        img.delete_in(d, b"b").expect("del b");

        // Now rmdir works — tombstones don't count as live.
        img.rmdir(b"stage").expect("rmdir after children deleted");
        assert!(img.stat("/stage").is_err());
    }

    // ------------------------------------------------------------------
    // Recursive directory removal
    // ------------------------------------------------------------------

    #[test]
    fn rmdir_recursive_single_level() {
        // Directory with only files. rmdir_recursive should tombstone
        // all files and the directory itself in one call.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let d = img.mkdir(b"bag").expect("mkdir");
        img.add_file_in(d, b"a", b"aa").expect("add a");
        img.add_file_in(d, b"b", b"bb").expect("add b");
        img.add_file_in(d, b"c", b"cc").expect("add c");

        img.rmdir_recursive(b"bag").expect("recursive rmdir");

        // Target unreachable.
        assert!(img.stat("/bag").is_err());
        // Post-state in root: tombstone for the dir.
        let root = img.root_dir().unwrap();
        let bag_ts = root.iter().find(|e| e.name == b"bag").unwrap();
        assert!(bag_ts.attr.is_deleted());
        assert!(bag_ts.attr.is_dir());

        // The children are tombstoned in the (former) bag's body.
        // We can still read it via read_dir on the preserved cluster.
        let bag_clus = bag_ts.clus;
        let children = img.read_dir(bag_clus).unwrap();
        let live_non_dotdot = children
            .iter()
            .filter(|e| !e.attr.is_deleted() && e.name.as_slice() != b"..")
            .count();
        assert_eq!(
            live_non_dotdot, 0,
            "no live children remain in tombstoned dir"
        );
    }

    #[test]
    fn rmdir_recursive_deep_tree() {
        // Nested: a/b/c/file + a/other
        // Ensures DFS leaf-first ordering works at depth > 1.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let a = img.mkdir(b"a").expect("mkdir a");
        let b = img.mkdir_in(a, b"b").expect("mkdir a/b");
        let c = img.mkdir_in(b, b"c").expect("mkdir a/b/c");
        img.add_file_in(c, b"deep", b"hidden").expect("deep file");
        img.add_file_in(a, b"other", b"top-level sibling")
            .expect("sibling file");

        img.rmdir_recursive(b"a").expect("recursive rmdir");

        assert!(img.stat("/a").is_err());
        assert!(img.stat("/a/b").is_err());
        assert!(img.stat("/a/b/c").is_err());
        assert!(img.stat("/a/b/c/deep").is_err());
        assert!(img.stat("/a/other").is_err());
    }

    #[test]
    fn rmdir_recursive_preserves_siblings() {
        // Ensure we only tombstone INSIDE the target subtree.
        // A sibling directory with its own contents must be untouched.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let victim = img.mkdir(b"victim").expect("mkdir victim");
        img.add_file_in(victim, b"dead", b"x").expect("dead file");
        let survivor = img.mkdir(b"survivor").expect("mkdir survivor");
        img.add_file_in(survivor, b"alive", b"y")
            .expect("alive file");

        img.rmdir_recursive(b"victim").expect("recursive rmdir");

        // Victim and its content: gone.
        assert!(img.stat("/victim").is_err());
        assert!(img.stat("/victim/dead").is_err());
        // Survivor: untouched.
        assert!(img.stat("/survivor").is_ok());
        assert_eq!(img.open("/survivor/alive").unwrap(), b"y");
    }

    #[test]
    fn rmdir_recursive_refuses_file() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        img.add_file(b"justafile", b"data").expect("add");
        let err = img
            .rmdir_recursive(b"justafile")
            .expect_err("should refuse");
        match err {
            RedSeaError::InvariantViolation { message } => {
                assert!(
                    message.contains("non-directory"),
                    "error mentions non-dir: {message}"
                );
            }
            other => panic!("wrong error: {other:?}"),
        }
        assert!(
            img.stat("/justafile").is_ok(),
            "file untouched after refusal"
        );
    }

    #[test]
    fn count_live_children_matches_rmdir_emptiness() {
        // count_live_children must agree with rmdir_in's emptiness check.
        // If count > 0, rmdir_in must refuse; if count == 0, rmdir_in must accept.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let d = img.mkdir(b"d").expect("mkdir");
        assert_eq!(img.count_live_children(d).unwrap(), 0);
        assert!(img.rmdir(b"d").is_ok());

        let d = img.mkdir(b"d2").expect("mkdir");
        img.add_file_in(d, b"x", b"x").expect("add");
        assert_eq!(img.count_live_children(d).unwrap(), 1);
        assert!(img.rmdir(b"d2").is_err());

        img.delete_in(d, b"x").expect("del");
        // After delete, the tombstone is present but not counted as live.
        assert_eq!(img.count_live_children(d).unwrap(), 0);
        assert!(img.rmdir(b"d2").is_ok());
    }

    // ------------------------------------------------------------------
    // Directory renaming
    // ------------------------------------------------------------------

    #[test]
    fn rename_directory_with_children_keeps_paths() {
        // Rename a directory that contains files and a subdirectory.
        // Children must remain reachable through the new path.
        // This is the user-visible end-to-end test.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let folder_clus = img.mkdir(b"docs").expect("mkdir");
        img.add_file_in(folder_clus, b"a.txt", b"contents-a")
            .expect("add a");
        img.add_file_in(folder_clus, b"b.txt", b"contents-b")
            .expect("add b");
        let nested = img.mkdir_in(folder_clus, b"sub").expect("mkdir nested");
        img.add_file_in(nested, b"deep.txt", b"deep")
            .expect("add deep");

        img.rename_place(b"docs", b"papers").expect("rename dir");

        // Old paths gone, new paths work, file content intact.
        assert!(img.stat("/docs").is_err());
        assert!(img.stat("/docs/a.txt").is_err());
        assert!(img.stat("/papers").is_ok());
        assert_eq!(img.open("/papers/a.txt").unwrap(), b"contents-a");
        assert_eq!(img.open("/papers/b.txt").unwrap(), b"contents-b");
        assert!(img.stat("/papers/sub").is_ok());
        assert_eq!(img.open("/papers/sub/deep.txt").unwrap(), b"deep");
    }

    #[test]
    fn rename_directory_long_to_short_clears_residue() {
        // Slot 0's name field is 38 bytes; renaming long→short must
        // zero the trailing bytes so a stale-byte tail doesn't read
        // back as a longer name. The same residue-clear discipline
        // that rename_in_place applies to the parent's slot must
        // apply to the dir body's slot 0 cascade.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let dir_clus = img.mkdir(b"VeryLongDirectoryName").expect("mkdir");
        img.rename_place(b"VeryLongDirectoryName", b"X")
            .expect("rename short");

        // Body slot 0 should report just "X" with no trailing bytes
        // from the old long name.
        let body = img.read_sectors(dir_clus, 1).unwrap();
        let slot0 = DirEntry::parse(&body).unwrap();
        assert_eq!(slot0.name, b"X", "no residue from old long name");
    }

    #[test]
    fn rename_directory_extended_ascii_name() {
        // Same charset coverage we have for files, applied to dirs.
        // High-bit bytes (TempleOS extended graphics, e.g. 0xC2) must
        // round-trip through both parent slot AND body slot 0.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let dir_clus = img.mkdir(b"normal").expect("mkdir");
        let new_name: &[u8] = &[0xC2, 0x80, b'd', b'i', b'r'];
        img.rename(b"normal", new_name)
            .expect("rename to extended ASCII");

        // Parent slot view via stat.
        let entry = img
            .stat(&format!("/{}", String::from_utf8_lossy(new_name)))
            .expect("resolve via lossy path");
        assert_eq!(entry.name, new_name);

        // Body slot 0 cascade.
        let body = img.read_sectors(dir_clus, 1).unwrap();
        let slot0 = DirEntry::parse(&body).unwrap();
        assert_eq!(slot0.name, new_name);
    }

    #[test]
    fn move_in_cross_parent_directory_with_children() {
        // Moving the parent leaves children's links valid because the parent
        // retains its cluster. Its own `..` must change.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let inner = img.mkdir(b"src").expect("mkdir src");
        let dst = img.mkdir(b"dst").expect("mkdir dst");
        img.add_file_in(inner, b"f", b"contents").expect("add f");

        img.move_in(img.boot().root_clus, b"src", dst, b"src")
            .expect("cross-parent dir move with children");

        // Old paths gone, new paths work, child file content intact.
        assert!(img.stat("/src").is_err());
        assert!(img.stat("/src/f").is_err());
        assert!(img.stat("/dst/src").is_ok());
        assert_eq!(
            img.open("/dst/src/f").unwrap(),
            b"contents",
            "child file survives cross-parent move with content intact"
        );
    }

    // ------------------------------------------------------------------
    // Cycle detection and concurrent name and parent changes
    // ------------------------------------------------------------------

    #[test]
    fn move_checks_ancestry_using_absolute_cluster_numbers() {
        const DRIVE_OFFSET: i64 = 88;
        let mut disk = Cursor::new(vec![0; 32 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut disk, 32, DRIVE_OFFSET, 0).unwrap();
        let mut img = RedSeaImage::mount(&mut disk, 0).unwrap();
        let root = img.boot().root_clus;
        let top = img.mkdir(b"top").unwrap();
        let leaf = img.mkdir_in(top, b"leaf").unwrap();
        img.mkdir(b"sibling").unwrap();

        let before = img.read_sectors(DRIVE_OFFSET, 32).unwrap();
        let err = img.move_in(root, b"top", leaf, b"moved").unwrap_err();
        assert!(err.to_string().contains("would create cycle"));
        assert_eq!(before, img.read_sectors(DRIVE_OFFSET, 32).unwrap());

        img.move_in(root, b"sibling", leaf, b"moved").unwrap();
        assert!(img.stat("/top/leaf/moved").unwrap().attr.is_dir());
    }

    #[test]
    fn ancestry_requires_a_live_chain_back_to_root() {
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let moved = img.mkdir(b"moved").unwrap();
        let dst = img.mkdir(b"destination").unwrap();
        let sibling = img.mkdir(b"sibling").unwrap();
        let boot = *img.boot();
        for stale_parent in [sibling, dst, boot.data_area() - 1, boot.volume_end()] {
            img.update_dir_slots_0_and_1(dst, None, Some(stale_parent))
                .unwrap();
            assert!(!img.is_ancestor_or_self(dst, moved).unwrap());
        }
        // A readable body alone cannot establish a live path from the root.
        img.rmdir(b"destination").unwrap();
        assert!(img.is_ancestor_or_self(dst, moved).is_err());
    }

    #[test]
    fn ancestry_walk_reaches_root_of_deep_directories() {
        let mut disk = Cursor::new(vec![0; 1050 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut disk, 1050, 0, 0).unwrap();
        let mut img = RedSeaImage::mount(disk, 0).unwrap();
        let top = img.mkdir(b"top").unwrap();
        let sibling = img.mkdir(b"sibling").unwrap();
        let mut leaf = top;
        for _ in 0..1025 {
            leaf = img.mkdir_in(leaf, b"child").unwrap();
        }
        assert!(img.is_ancestor_or_self(leaf, top).unwrap());
        assert!(!img.is_ancestor_or_self(leaf, sibling).unwrap());
    }

    #[test]
    fn move_in_dir_into_self_refused() {
        // mv /a /a — moving a dir into itself is the simplest cycle
        // case. dst_parent IS target. is_ancestor_or_self returns
        // true on the very first comparison. Refused before any
        // writes happen.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let a_clus = img.mkdir(b"a").expect("mkdir a");
        let root_clus = img.boot().root_clus;

        let err = img
            .move_in(root_clus, b"a", a_clus, b"a")
            .expect_err("move dir into self refused");
        match err {
            RedSeaError::InvariantViolation { message } => {
                assert!(
                    message.contains("would create cycle"),
                    "error mentions cycle: {message}"
                );
            }
            other => panic!("wrong error: {other:?}"),
        }
        // Volume untouched.
        assert!(img.stat("/a").is_ok());
    }

    #[test]
    fn move_in_dir_into_descendant_refused() {
        // mv /a /a/b/c — moving a into its own grandchild. The
        // ancestor walk from c → b → a hits target a before root.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let a_clus = img.mkdir(b"a").expect("mkdir a");
        let b_clus = img.mkdir_in(a_clus, b"b").expect("mkdir a/b");
        let c_clus = img.mkdir_in(b_clus, b"c").expect("mkdir a/b/c");
        let root_clus = img.boot().root_clus;

        let err = img
            .move_in(root_clus, b"a", c_clus, b"a")
            .expect_err("move a into a/b/c refused");
        match err {
            RedSeaError::InvariantViolation { message } => {
                assert!(
                    message.contains("would create cycle"),
                    "error mentions cycle: {message}"
                );
            }
            other => panic!("wrong error: {other:?}"),
        }
        // Structure intact.
        assert!(img.stat("/a").is_ok());
        assert!(img.stat("/a/b/c").is_ok());
    }

    #[test]
    fn move_in_dir_to_unrelated_parent_succeeds() {
        // Sanity check the cycle detector doesn't false-positive.
        // /a/subtree with depth, moved to /elsewhere — no ancestry
        // relationship, should succeed.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let a = img.mkdir(b"a").expect("mkdir a");
        let a_child = img.mkdir_in(a, b"child").expect("mkdir a/child");
        img.add_file_in(a_child, b"leaf.txt", b"hi")
            .expect("add leaf");
        let elsewhere = img.mkdir(b"elsewhere").expect("mkdir elsewhere");

        let root_clus = img.boot().root_clus;
        img.move_in(root_clus, b"a", elsewhere, b"a")
            .expect("unrelated-parent move succeeds");

        assert!(img.stat("/a").is_err());
        assert!(img.stat("/elsewhere/a").is_ok());
        assert!(img.stat("/elsewhere/a/child").is_ok());
        assert_eq!(img.open("/elsewhere/a/child/leaf.txt").unwrap(), b"hi");
    }

    #[test]
    fn move_in_dir_with_rename_cascades_both_slots() {
        // A move with a rename updates both structural records.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let original_clus = img.mkdir(b"original").expect("mkdir");
        let dst = img.mkdir(b"newhome").expect("mkdir dst");

        let root_clus = img.boot().root_clus;
        img.move_in(root_clus, b"original", dst, b"renamed")
            .expect("move + rename dir");

        // New path reachable under new name.
        assert!(img.stat("/original").is_err());
        assert!(img.stat("/newhome/renamed").is_ok());

        // Body slot 1 (..) → dst parent.
        let body = img.read_sectors(original_clus, 1).unwrap();
        let dotdot_clus = i64::from_le_bytes(
            body[DIR_ENTRY_SIZE + CLUS_OFFSET..DIR_ENTRY_SIZE + CLUS_OFFSET + 8]
                .try_into()
                .unwrap(),
        );
        assert_eq!(dotdot_clus, dst, "slot 1 `..` cascaded to new parent");

        // Body slot 0 (self-name) → new name.
        let slot0 = DirEntry::parse(&body).unwrap();
        assert_eq!(
            slot0.name, b"renamed",
            "slot 0 self-name cascaded to new name"
        );
    }

    #[test]
    fn move_in_deep_ancestor_cycle_refused() {
        // Exercise the ancestor walk past the first hop. Build
        // /a/b/c/d, then try to move a into d. Walk from d should
        // traverse c → b → a, hitting target a on the third hop.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let a = img.mkdir(b"a").expect("mkdir a");
        let b = img.mkdir_in(a, b"b").expect("mkdir a/b");
        let c = img.mkdir_in(b, b"c").expect("mkdir a/b/c");
        let d = img.mkdir_in(c, b"d").expect("mkdir a/b/c/d");
        let root_clus = img.boot().root_clus;

        let err = img
            .move_in(root_clus, b"a", d, b"a")
            .expect_err("deep-ancestor cycle refused");
        assert!(matches!(err, RedSeaError::InvariantViolation { .. }));
        // Entire chain intact.
        assert!(img.stat("/a/b/c/d").is_ok());
    }

    // ------------------------------------------------------------------
    // Moving subtrees between directories
    // ------------------------------------------------------------------

    #[test]
    fn move_in_dir_deep_subtree_survives() {
        // All levels of a moved subtree must resolve beneath the new parent.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let l1 = img.mkdir(b"l1").expect("mkdir l1");
        let l2 = img.mkdir_in(l1, b"l2").expect("mkdir l1/l2");
        let l3 = img.mkdir_in(l2, b"l3").expect("mkdir l1/l2/l3");
        let l4 = img.mkdir_in(l3, b"l4").expect("mkdir l1/l2/l3/l4");
        img.add_file_in(l2, b"mid.txt", b"mid").expect("mid file");
        img.add_file_in(l4, b"deep.txt", b"deep content")
            .expect("deep file");

        let dst = img.mkdir(b"dst").expect("mkdir dst");
        let root_clus = img.boot().root_clus;
        img.move_in(root_clus, b"l1", dst, b"l1")
            .expect("deep-subtree move");

        // All five levels reachable through new path.
        assert!(img.stat("/l1").is_err(), "old path gone");
        assert!(img.stat("/dst/l1").is_ok());
        assert!(img.stat("/dst/l1/l2").is_ok());
        assert!(img.stat("/dst/l1/l2/l3").is_ok());
        assert!(img.stat("/dst/l1/l2/l3/l4").is_ok());
        // Files at different depths intact.
        assert_eq!(img.open("/dst/l1/l2/mid.txt").unwrap(), b"mid");
        assert_eq!(
            img.open("/dst/l1/l2/l3/l4/deep.txt").unwrap(),
            b"deep content"
        );
    }

    #[test]
    fn move_in_dir_triggers_dst_grow() {
        // A full destination relocates during growth. The moved directory
        // must point to the destination's updated cluster.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let dst = img.mkdir(b"dst").expect("mkdir dst");
        // Filling slots 2 through 6 leaves slot 7 for the end marker.
        // The move must grow the directory to preserve that marker.
        for i in 0..5u8 {
            let mut name = b"filler_".to_vec();
            name.push(b'a' + i);
            img.add_file_in(dst, &name, b"x").expect("filler");
        }
        let target = img.mkdir(b"target").expect("mkdir target");
        let orig_target_clus = target;

        let root_clus = img.boot().root_clus;
        img.move_in(root_clus, b"target", dst, b"target")
            .expect("move with dst grow");

        // Target reachable at new path.
        let entry = img.stat("/dst/target").expect("target at new path");
        assert_eq!(entry.clus, orig_target_clus, "target cluster stable");

        // Target's `..` points at the (possibly relocated) dst.
        // Whatever dst's cluster is NOW, target's `..` should match.
        let dst_after = img.stat("/dst").unwrap().clus;
        let body = img.read_sectors(orig_target_clus, 1).unwrap();
        let dotdot = i64::from_le_bytes(
            body[DIR_ENTRY_SIZE + CLUS_OFFSET..DIR_ENTRY_SIZE + CLUS_OFFSET + 8]
                .try_into()
                .unwrap(),
        );
        assert_eq!(dotdot, dst_after, "cascade used post-grow dst cluster");
    }

    #[test]
    fn move_in_dir_round_trip_idempotent() {
        // After moving a directory back, verify its name, parent and contents.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let target_clus = img.mkdir(b"target").expect("mkdir target");
        img.add_file_in(target_clus, b"payload.txt", b"stable")
            .expect("add");
        let elsewhere = img.mkdir(b"elsewhere").expect("mkdir elsewhere");

        let root_clus = img.boot().root_clus;

        // Move target → /elsewhere/target.
        img.move_in(root_clus, b"target", elsewhere, b"target")
            .expect("move out");
        assert!(img.stat("/target").is_err());
        assert!(img.stat("/elsewhere/target/payload.txt").is_ok());

        // Move back: /elsewhere/target → /target.
        img.move_in(elsewhere, b"target", root_clus, b"target")
            .expect("move back");
        assert!(img.stat("/elsewhere/target").is_err());
        assert_eq!(img.open("/target/payload.txt").unwrap(), b"stable");

        // Target's `..` should once again point at root.
        let body = img.read_sectors(target_clus, 1).unwrap();
        let dotdot = i64::from_le_bytes(
            body[DIR_ENTRY_SIZE + CLUS_OFFSET..DIR_ENTRY_SIZE + CLUS_OFFSET + 8]
                .try_into()
                .unwrap(),
        );
        assert_eq!(dotdot, root_clus, "round-trip restores .. to root");
    }

    #[test]
    fn move_in_dir_past_tombstone_in_dst() {
        // A deleted entry with the requested name does not block a move.
        let mut img = RedSeaImage::mount(fresh_small_volume(), 0).unwrap();
        let dst = img.mkdir(b"dst").expect("mkdir dst");
        // Create and tombstone an entry with the name we'll move to.
        let stale = img.mkdir_in(dst, b"src").expect("mkdir dst/src");
        img.add_file_in(stale, b"x", b"old").expect("add in stale");
        img.rmdir_recursive_in(dst, b"src").expect("rmdir stale");
        // Now dst has a tombstone at name "src".

        let src = img.mkdir(b"src").expect("mkdir root/src");
        img.add_file_in(src, b"new.txt", b"fresh")
            .expect("add in src");

        let root_clus = img.boot().root_clus;
        img.move_in(root_clus, b"src", dst, b"src")
            .expect("move past tombstone");

        assert!(img.stat("/src").is_err());
        assert_eq!(
            img.open("/dst/src/new.txt").unwrap(),
            b"fresh",
            "moved dir's content visible past the tombstone"
        );
    }
}
