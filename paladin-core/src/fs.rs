//! Mounted RedSea volumes and sector I/O.
//!
//! A `RedSeaImage<R>` wraps any seekable byte source (file, in-memory
//! buffer, etc.) and exposes `read_dir`, `read_file`, and path-based
//! `open` operations. Writable sources also support sector writes
//! and the file and directory operations in `writer`.
//!
//! See §8, §9, and §11 of `REDSEA-SPEC.md` for the read-path algorithms.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};

use crate::boot::{BOOT_SECTOR_SIZE, BootSector};
use crate::dir::{DIR_ENTRY_SIZE, DirEntry};
use crate::error::{RedSeaError, Result};

mod detect;
mod edit_copy;
mod staged;

pub use detect::{DetectedVolume, detect_volumes, detect_volumes_while};

/// Sector size in bytes (`BLK_SIZE`).
pub const SECTOR_SIZE: usize = 512;
pub(crate) const READ_CHUNK: usize = 128 * 1024;

/// Which directory records to include in a listing or metadata lookup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EntryVisibility {
    /// Include only live records.
    #[default]
    LiveOnly,
    /// Include both. A single-record lookup prefers a live match.
    IncludeDeleted,
    /// Include only soft-deleted records. A lookup returns the first match in disk order.
    DeletedOnly,
}

/// A mounted RedSea volume bound to a seekable byte source.
///
/// Mounting validates the boot sector. Writable sources also support edits.
/// If restoring a staged write fails, further writes on that mount are blocked.
pub struct RedSeaImage<R: Read + Seek> {
    source: R,
    /// Byte offset in `source` where the volume's boot sector resides.
    volume_byte_offset: u64,
    boot: BootSector,
    writes_blocked: bool,
    revision: u64,
}

impl RedSeaImage<std::fs::File> {
    fn is_mounted_file(&self, file: &std::fs::File) -> Result<bool> {
        Ok(same_file::Handle::from_file(file.try_clone()?)?
            == same_file::Handle::from_file(self.source.try_clone()?)?)
    }

    /// Reopen the mounted file at the same volume with an independent seek cursor.
    ///
    /// # Errors
    /// Returns an error if the path no longer identifies the mounted file or the volume cannot be opened.
    pub fn reopen_for_inspection(&self, path: &std::path::Path) -> Result<Self> {
        self.mount_same_file(std::fs::File::open(path)?)
    }

    fn mount_same_file(&self, file: std::fs::File) -> Result<Self> {
        if !self.is_mounted_file(&file)? {
            return Err(
                std::io::Error::other("image path no longer identifies the mounted file").into(),
            );
        }
        Self::mount(file, self.volume_byte_offset)
    }

    /// Mount the volume at `volume_byte_offset` if `path` identifies the current
    /// backing file, retaining its open handle and any edit lock. Returns
    /// `false` when the path identifies a different file.
    ///
    /// # Errors
    /// Returns an error if the file identity cannot be checked or the selected
    /// volume cannot be mounted. The current mount is preserved on error.
    pub fn remount_if_same_file(
        &mut self,
        path: &std::path::Path,
        volume_byte_offset: u64,
    ) -> Result<bool> {
        self.remount_checked_if_same_file(path, volume_byte_offset, |_| Ok(()))
    }

    /// As in [`Self::remount_if_same_file`], with a check of the proposed mount
    /// on the existing handle before replacing the current mount.
    ///
    /// # Errors
    /// An identity, mount, or validation error leaves the current mount in place.
    pub fn remount_checked_if_same_file(
        &mut self,
        path: &std::path::Path,
        volume_byte_offset: u64,
        validate: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<bool> {
        if !self.is_mounted_file(&std::fs::File::open(path)?)? {
            return Ok(false);
        }
        let mut proposed = Self::mount(self.source.try_clone()?, volume_byte_offset)?;
        validate(&mut proposed)?;
        *self = proposed;
        Ok(true)
    }

    /// Export a live file to the host. Set `decompress` to expand its TempleOS
    /// .Z archive. The destination is published after the export succeeds.
    /// Keep the entry current and the image stable as for [`Self::read_file`].
    ///
    /// # Errors
    /// Returns an error for a directory or deleted record, a destination that
    /// aliases the source image or is open for editing by another Paladin
    /// session, an invalid archive when expanding, or an I/O failure.
    pub fn export_file(
        &mut self,
        entry: &DirEntry,
        destination: &std::path::Path,
        decompress: bool,
    ) -> Result<u64> {
        self.export_file_range(entry, destination, decompress, 0, u64::MAX)
    }

    /// Export up to `max_bytes` bytes of a live file starting at `skip_bytes`.
    /// Both counts refer to expanded bytes when `decompress` is set, and to
    /// stored bytes otherwise. An offset at or beyond EOF produces an empty
    /// file. Returns the byte length of the published destination.
    /// The entry has the same lifetime and identity requirements as [`Self::export_file`].
    ///
    /// # Errors
    /// Returns the same errors as [`Self::export_file`]. An expanded range
    /// validates the archive through the requested end before publication.
    pub fn export_file_range(
        &mut self,
        entry: &DirEntry,
        destination: &std::path::Path,
        decompress: bool,
        skip_bytes: u64,
        max_bytes: u64,
    ) -> Result<u64> {
        if entry.attr.is_dir() || entry.attr.is_deleted() {
            return Err(RedSeaError::InvariantViolation {
                message: "export requires a live file".into(),
            });
        }
        if decompress {
            let archive = self.read_file(entry)?;
            crate::host::write_output(&self.source, destination, |output| {
                crate::compression::decompress_range_to(&archive, skip_bytes, max_bytes, output)?;
                Ok(())
            })
        } else {
            let bytes = self.read_file_range(entry, skip_bytes, max_bytes)?;
            crate::host::write_output(&self.source, destination, |output| {
                Ok(output.write_all(&bytes)?)
            })
        }
    }
}

impl<R: Read + Seek> RedSeaImage<R> {
    /// Mount a RedSea volume starting at `volume_byte_offset` within `source`.
    ///
    /// Pass `0` for a standalone volume or `0xB000` for the stock TempleOS ISO.
    /// Mounting reads the boot sector. [`crate::detect_volumes`] also probes the root.
    ///
    /// # Errors
    ///
    /// Seek and read failures propagate as `RedSeaError::Io`, including
    /// `UnexpectedEof` for an incomplete sector. [`BootSector::parse`] checks
    /// signatures and geometry, returning `InvariantViolation` for inconsistent fields.
    pub fn mount(mut source: R, volume_byte_offset: u64) -> Result<Self> {
        source.seek(SeekFrom::Start(volume_byte_offset))?;
        let mut buf = [0u8; BOOT_SECTOR_SIZE];
        source.read_exact(&mut buf)?;
        let boot = BootSector::parse(&buf)?;
        Ok(Self {
            source,
            volume_byte_offset,
            boot,
            writes_blocked: false,
            revision: 0,
        })
    }

    /// Access the parsed boot sector.
    #[must_use]
    pub fn boot(&self) -> &BootSector {
        &self.boot
    }

    /// Changes when writes through this mount may have modified the backing store.
    /// A UI can use this value to invalidate a cached allocation summary.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn inspection_source(&mut self) -> (&mut R, u64) {
        (&mut self.source, self.volume_byte_offset)
    }

    /// Mutable access to the parsed boot sector.
    ///
    /// Root relocation updates the cached `root_clus` together with the
    /// boot sector. The mount adopts the new value once the staged edit
    /// commits.
    pub(crate) fn boot_mut(&mut self) -> &mut BootSector {
        &mut self.boot
    }

    /// Compute the byte offset in `source` for an absolute cluster number.
    ///
    /// The cluster number is relative to the original medium. Subtract
    /// `drv_offset` to obtain the sector within the volume, then add the
    /// volume's byte offset in the current backing after scaling by 512.
    fn cluster_to_byte_offset(&self, cluster: i64) -> Result<u64> {
        let relative_sector =
            cluster
                .checked_sub(self.boot.drv_offset)
                .ok_or(RedSeaError::InvalidField {
                    field: "cluster",
                    value: cluster,
                })?;
        if relative_sector < 0 {
            return Err(RedSeaError::InvalidField {
                field: "cluster",
                value: cluster,
            });
        }
        // relative_sector is guaranteed >= 0 above, so the try_from is infallible
        // in practice; we handle the theoretical failure anyway.
        let relative_u64 =
            u64::try_from(relative_sector).map_err(|_| RedSeaError::InvalidField {
                field: "cluster",
                value: cluster,
            })?;
        let byte_offset = relative_u64
            .checked_mul(SECTOR_SIZE as u64)
            .and_then(|b| b.checked_add(self.volume_byte_offset))
            .ok_or(RedSeaError::InvalidField {
                field: "cluster",
                value: cluster,
            })?;
        Ok(byte_offset)
    }

    /// Maximum plausible byte size for a file or directory in this volume.
    ///
    /// Check the declared size against the volume before using it to
    /// allocate a buffer.
    fn volume_byte_cap(&self) -> u64 {
        // Parsing requires a positive sector count. If the count somehow
        // becomes negative, reject every nonempty extent.
        let sects_u64 = u64::try_from(self.boot.sects).unwrap_or(0);
        sects_u64.saturating_mul(SECTOR_SIZE as u64)
    }

    /// Check the lower bound on a file or directory cluster. Negative
    /// values are invalid and nonnegative values below `data_area` refer
    /// to reserved space or precede the volume. Callers check the upper
    /// bound when validating the extent.
    ///
    /// Raw sector reads also serve the bitmap and therefore permit
    /// addresses in the reserved region.
    pub(crate) fn validate_data_cluster(&self, cluster: i64, context: &'static str) -> Result<()> {
        if cluster < 0 {
            return Err(RedSeaError::InvalidField {
                field: "cluster",
                value: cluster,
            });
        }
        let data_area = self.boot.data_area();
        if cluster < data_area {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "{context} cluster {cluster} falls in reserved region (data_area starts at {data_area})"
                ),
            });
        }
        Ok(())
    }

    /// Read `count` contiguous 512-byte sectors starting at `cluster`.
    ///
    /// The read is bounds-checked against the volume's extent — a cluster
    /// plus count that reaches past `volume_end` is refused before any I/O
    /// is attempted, so a malformed directory entry pointing past the
    /// volume returns a clean error rather than reading past-EOF or
    /// spuriously succeeding against an oversized backing file.
    ///
    /// **Note:** this is a low-level primitive. It does NOT enforce that
    /// `cluster` lies in the data area — callers that need to read file or
    /// directory contents should go through `read_file`/`read_dir`, which
    /// call `validate_data_cluster` internally. `read_sectors` is used
    /// directly by `read_bitmap`, which legitimately accesses the
    /// reserved region.
    ///
    /// # Errors
    ///
    /// - `InvalidField` if `cluster` is negative
    /// - `InvariantViolation` if:
    ///   - `count` exceeds `i64::MAX`
    ///   - cluster + count overflows i64
    ///   - the read would extend past `volume_end`
    ///   - count * 512 overflows usize
    /// - `Io` on seek/read failure
    pub fn read_sectors(&mut self, cluster: i64, count: usize) -> Result<Vec<u8>> {
        let byte_off = self.checked_read_offset(cluster, count as u64)?;
        self.read_sectors_at(byte_off, count)
    }

    /// Check the full sector range against the volume and locate its start.
    fn checked_read_offset(&self, cluster: i64, count: u64) -> Result<u64> {
        if cluster < 0 {
            return Err(RedSeaError::InvalidField {
                field: "cluster",
                value: cluster,
            });
        }
        // Bound against volume_end. cluster + count <= volume_end, all in
        // i64 with checked_* to refuse pathological inputs rather than
        // panicking or wrapping.
        //
        // A count that doesn't fit in i64 is reported via InvariantViolation
        // rather than InvalidField, because InvalidField's `value: i64` field
        // cannot faithfully represent a count that exceeds i64::MAX — and we
        // would rather give an accurate diagnostic than pin to i64::MAX.
        let count_i64 = i64::try_from(count).map_err(|_| RedSeaError::InvariantViolation {
            message: format!("sector_count {count} exceeds i64::MAX"),
        })?;
        let last_plus_one =
            cluster
                .checked_add(count_i64)
                .ok_or_else(|| RedSeaError::InvariantViolation {
                    message: format!("cluster {cluster} + count {count} overflows i64"),
                })?;
        let vol_end = self.boot.volume_end();
        if last_plus_one > vol_end {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "read of {count} sectors at cluster {cluster} extends past volume_end {vol_end}"
                ),
            });
        }

        self.cluster_to_byte_offset(cluster)
    }

    /// Read sectors within a range already checked by `checked_read_offset`.
    fn read_sectors_at(&mut self, byte_off: u64, count: usize) -> Result<Vec<u8>> {
        let total_bytes =
            count
                .checked_mul(SECTOR_SIZE)
                .ok_or_else(|| RedSeaError::InvariantViolation {
                    message: format!("sector_count {count} * 512 overflows usize"),
                })?;
        // Large regular-file reads can reject a short backing image before any
        // allocation. Devices that cannot seek from the end still work in chunks.
        let allocation_error = |e| std::io::Error::new(std::io::ErrorKind::OutOfMemory, e);
        let mut buf = Vec::new();
        if total_bytes > READ_CHUNK
            && let Ok(end) = self.source.seek(SeekFrom::End(0))
        {
            if u64::try_from(total_bytes).unwrap_or(u64::MAX) > end.saturating_sub(byte_off) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "sector range exceeds the backing image",
                )
                .into());
            }
            buf.try_reserve_exact(total_bytes)
                .map_err(allocation_error)?;
        }
        self.source.seek(SeekFrom::Start(byte_off))?;
        while buf.len() < total_bytes {
            let start = buf.len();
            let chunk = READ_CHUNK.min(total_bytes - start);
            buf.try_reserve(chunk).map_err(allocation_error)?;
            buf.resize(start + chunk, 0);
            self.source.read_exact(&mut buf[start..])?;
        }
        Ok(buf)
    }

    /// Read the complete allocation bitmap for this volume.
    ///
    /// The bitmap lives in the `bitmap_sects` sectors immediately
    /// following the boot sector (starting at `drv_offset + 1`). Returns
    /// the raw bytes of the bitmap region (length == `bitmap_sects * 512`).
    ///
    /// ## Allocation bitmap indices
    ///
    /// For an absolute sector `S` with `bitmap_base <= S < drv_offset + sects`,
    /// use its full bitmap index to look up the byte in the returned buffer.
    /// Division in the formulas below is integer division.
    ///
    /// ```text
    /// bitmap_base = drv_offset + bitmap_sects
    /// i           = S - bitmap_base
    /// byte_index  = i / 8
    /// mask        = 1 << (i % 8)
    /// allocated   = (bitmap[byte_index] & mask) != 0
    /// ```
    ///
    /// Bit zero reserves `bitmap_base`, the final bitmap sector. Bit one
    /// represents the first data sector, returned by [`BootSector::data_area`].
    /// The boot sector and earlier bitmap sectors precede the represented range.
    /// Bits at and beyond `drv_offset + sects - bitmap_base` are padding.
    ///
    /// ## Locating the same bit on disk
    ///
    /// Each 512-byte bitmap sector holds 4096 bits. The quotient selects
    /// the bitmap sector on the original medium. The remainder selects the
    /// bit within that sector, counting from zero.
    ///
    /// ```text
    /// bitmap_sector  = drv_offset + 1 + i / 4096
    /// bit_in_sector  = i % 4096
    /// byte_in_sector = bit_in_sector / 8
    /// ```
    ///
    /// For example, when `S = bitmap_base + 4096` lies in the volume, its
    /// full bitmap index is 4096. Its byte is at index 512 in the returned
    /// buffer. On disk this is byte 0, bit 0 in the second bitmap sector
    /// (`drv_offset + 2`). In either representation the mask is `0x01`.
    ///
    /// | Full bitmap index | Byte in returned buffer | Absolute bitmap sector | Bit in sector | Mask |
    /// |---:|---:|---|---:|---:|
    /// | 4095 | 511 | `drv_offset + 1` | 4095 | `0x80` |
    /// | 4096 | 512 | `drv_offset + 2` | 0 | `0x01` |
    ///
    /// The [writer](crate::writer) uses the same mapping when it reserves
    /// the root directory and allocates file or directory sectors.
    ///
    /// Useful for:
    /// - Writer free-list construction (finding contiguous runs of zero
    ///   bits that are large enough for a new file)
    /// - Volume analysis (fragmentation, allocated/free ratio, deleted
    ///   regions that might still hold recoverable data)
    /// - Cross-validating that a directory's file entries and the bitmap
    ///   agree on which sectors are in use
    ///
    /// # Errors
    ///
    /// Propagates read errors. Returns an empty vector if
    /// `bitmap_sects == 0`; this can only happen for a directly-constructed
    /// (not parsed) BootSector, because `BootSector::parse` rejects
    /// volumes whose bitmap cannot cover all sectors.
    pub fn read_bitmap(&mut self) -> Result<Vec<u8>> {
        let bitmap_sects = self.boot.bitmap_sects;
        if bitmap_sects == 0 {
            return Ok(Vec::new());
        }
        if bitmap_sects < 0 {
            return Err(RedSeaError::InvalidField {
                field: "bitmap_sects",
                value: bitmap_sects,
            });
        }
        let count = usize::try_from(bitmap_sects).map_err(|_| RedSeaError::InvalidField {
            field: "bitmap_sects",
            value: bitmap_sects,
        })?;
        // Bitmap starts at drv_offset + 1.
        let bitmap_start =
            self.boot
                .drv_offset
                .checked_add(1)
                .ok_or_else(|| RedSeaError::InvariantViolation {
                    message: format!(
                        "drv_offset + 1 overflows i64 (drv_offset={})",
                        self.boot.drv_offset
                    ),
                })?;
        self.read_sectors(bitmap_start, count)
    }

    /// Read stored directory records after slot zero, including tombstones
    /// and the structural `..` when present.
    ///
    /// The reader takes the byte capacity from the self-entry in slot zero
    /// of the first sector, then reads the sectors covering that capacity.
    ///
    /// Iteration stops at whichever comes first:
    /// - The first terminator slot (`name[0] == 0`)
    /// - Exhausting the directory's self-reported `size` bytes (slots
    ///   whose offset + 64 would exceed `size` are not read)
    ///
    /// For ordinary live children, use [`crate::walk::read_children`] with
    /// [`crate::EntryVisibility::LiveOnly`]. It filters structural names as well
    /// as deleted entries.
    ///
    /// # Errors
    ///
    /// - Propagates `read_sectors` errors (`InvalidField`, `InvariantViolation`, `Io`)
    /// - `InvalidField` if the directory's self-reported size is negative
    /// - `InvariantViolation` if:
    ///   - `clus` falls in the reserved region (boot sector / bitmap)
    ///   - slot 0 looks structurally wrong (terminator, non-DIR attr,
    ///     or deleted — none of which can be the self-entry)
    ///   - the directory's self-reported size exceeds the volume's
    ///     byte extent
    /// - `DirEntry::parse` errors (shouldn't occur on a well-sized body)
    pub fn read_dir(&mut self, clus: i64) -> Result<Vec<DirEntry>> {
        self.read_dir_with_size(clus).map(|(_, entries)| entries)
    }

    /// Read the allocated directory size from its own self record along with
    /// the entries it contains. A native parent's size hint can be stale.
    pub(crate) fn read_dir_with_size(&mut self, clus: i64) -> Result<(i64, Vec<DirEntry>)> {
        // Reject directories pointing into the reserved region before we
        // trust any bytes we read from there.
        self.validate_data_cluster(clus, "directory")?;

        // Step 1: pull the first sector and peek the self-entry.
        let first_sector = self.read_sectors(clus, 1)?;
        let self_entry = DirEntry::parse(&first_sector)?;

        // Validate slot 0 actually looks like a self-entry before we
        // trust its `size` field to drive a buffer allocation. Slot 0
        // must: (a) not be a terminator (name[0] != 0), (b) have the
        // DIR attribute bit set, (c) not be soft-deleted. A volume
        // failing these checks is either corrupt or hostile.
        //
        // `is_terminator` reads only the first 64 bytes; passing the
        // full first_sector is fine (it does its own length check).
        if DirEntry::is_terminator(&first_sector) {
            return Err(RedSeaError::InvariantViolation {
                message: format!("directory at cluster {clus} slot 0 is a terminator (name[0]==0)"),
            });
        }
        if !self_entry.attr.is_dir() {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "directory at cluster {clus} slot 0 lacks DIR attr (raw={:#06x})",
                    self_entry.attr.raw()
                ),
            });
        }
        if self_entry.attr.is_deleted() {
            return Err(RedSeaError::InvariantViolation {
                message: format!("directory at cluster {clus} slot 0 is marked deleted"),
            });
        }

        let total_bytes = self_entry.size;
        if total_bytes < 0 {
            return Err(RedSeaError::InvalidField {
                field: "dir.size",
                value: total_bytes,
            });
        }
        // Refuse attacker-controlled sizes larger than the whole volume
        // before using them to size a buffer allocation.
        let total_bytes_u64 =
            u64::try_from(total_bytes).map_err(|_| RedSeaError::InvalidField {
                field: "dir.size",
                value: total_bytes,
            })?;
        let cap = self.volume_byte_cap();
        if total_bytes_u64 > cap {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "directory self-reported size {total_bytes} exceeds volume byte cap {cap}"
                ),
            });
        }
        let total_bytes_usz =
            usize::try_from(total_bytes).map_err(|_| RedSeaError::InvalidField {
                field: "dir.size",
                value: total_bytes,
            })?;
        // Tolerate a zero capacity. Only complete slots within the declared size are listed.
        let total_sectors = total_bytes_usz.div_ceil(SECTOR_SIZE).max(1);

        // Step 2: read the whole directory body.
        let body = if total_sectors == 1 {
            first_sector
        } else {
            self.read_sectors(clus, total_sectors)?
        };

        // Step 3: slice into 64-byte entries until we hit a terminator.
        //
        // The reader has already used slot zero's size to determine the extent.
        // Native subdirectories initially carry their own name in slot zero.
        // A native deletion can change that name to '.'. Skip the slot by position.
        let mut entries = Vec::new();
        let limit = total_bytes_usz.min(body.len());
        let mut off = DIR_ENTRY_SIZE; // skip the self-entry at index 0
        while off + DIR_ENTRY_SIZE <= limit {
            let slot = &body[off..off + DIR_ENTRY_SIZE];
            if DirEntry::is_terminator(slot) {
                break;
            }
            entries.push(DirEntry::parse(slot)?);
            off += DIR_ENTRY_SIZE;
        }
        Ok((total_bytes, entries))
    }

    /// Read raw records in the root directory using [`Self::read_dir`].
    ///
    /// The result skips slot zero and includes tombstones and the stored `..`.
    /// A newly formatted root initially contains only `..`. Older Paladin roots
    /// can have an ordinary child in its place.
    ///
    /// # Errors
    ///
    /// Same error set as `read_dir` called with `root_clus`.
    pub fn root_dir(&mut self) -> Result<Vec<DirEntry>> {
        self.read_dir(self.boot.root_clus)
    }

    /// After a short read, distinguish a wholly absent directory on a short
    /// backing from a directory whose existing records could not all be read.
    pub(crate) fn directory_body_is_absent(&mut self, clus: i64) -> Result<bool> {
        let start = self.cluster_to_byte_offset(clus)?;
        Ok(self
            .source
            .seek(SeekFrom::End(0))
            .is_ok_and(|end| start >= end))
    }

    /// Visit each live child directory record, including multiple references to
    /// one directory. Each directory body is scanned once, from the boot root.
    pub(crate) fn visit_live_directory_links(
        &mut self,
        mut visit: impl FnMut(i64, usize, DirEntry) -> Result<()>,
    ) -> Result<()> {
        let root = self.boot.root_clus;
        let mut pending = vec![root];
        let mut seen = HashSet::from([root]);
        while let Some(parent) = pending.pop() {
            let entries = match self.read_dir(parent) {
                // A short backing image can have an unrelated directory whose
                // entire body is absent. It contains no on-disk child records.
                // A partially present directory or any other read error must
                // propagate: we cannot rule out another incoming record there.
                Err(RedSeaError::Io(error))
                    if error.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    if self.directory_body_is_absent(parent)? {
                        continue;
                    }
                    return Err(error.into());
                }
                result => result?,
            };
            for (index, entry) in entries.into_iter().enumerate() {
                if !entry.is_live_child_dir() {
                    continue;
                }
                // read_dir omits the self record but preserves every slot up
                // to the terminator, including tombstones and a legacy slot 1.
                if seen.insert(entry.clus) {
                    pending.push(entry.clus);
                }
                visit(parent, index + 1, entry)?;
            }
        }
        Ok(())
    }

    /// A native child's parent cluster can be stale. Validate the structural
    /// records by position and leave the old parent cluster uninterpreted.
    pub(crate) fn validate_parent_slot(child: i64, first_sector: &[u8]) -> Result<()> {
        let own = DirEntry::parse(first_sector)?;
        if own.name.is_empty() || !own.attr.is_dir() || own.attr.is_deleted() || own.clus != child {
            return Err(RedSeaError::InvariantViolation {
                message: format!("directory at cluster {child} has an invalid self record"),
            });
        }
        let slot_end = 2 * DIR_ENTRY_SIZE;
        let up = DirEntry::parse(&first_sector[DIR_ENTRY_SIZE..slot_end])?;
        if own.size < i64::try_from(slot_end).expect("two directory records fit in i64")
            || up.name != b".."
            || !up.attr.is_dir()
            || up.attr.is_deleted()
        {
            return Err(RedSeaError::InvariantViolation {
                message: format!("directory at cluster {child} has no live `..` record in slot 1"),
            });
        }
        Ok(())
    }

    /// Find the one ordinary directory record that owns a non-root directory.
    pub(crate) fn live_parent_slot(&mut self, child: i64) -> Result<(i64, usize)> {
        let mut found = None;
        self.visit_live_directory_links(|parent, slot, entry| {
            if entry.clus == child && found.replace((parent, slot)).is_some() {
                return Err(RedSeaError::InvariantViolation {
                    message: format!("multiple live directory records point to cluster {child}"),
                });
            }
            Ok(())
        })?;
        found.ok_or_else(|| RedSeaError::InvariantViolation {
            message: format!(
                "no live directory record points to cluster {child} from the boot root"
            ),
        })
    }

    /// Resolve a directory cluster to its live entries in root-to-child order.
    /// The root itself has an empty path. Native relocation can leave the cluster
    /// stored in `..` stale, so only forward directory records determine ancestry.
    ///
    /// # Errors
    /// Returns an error for an unreachable directory, ambiguous ancestry,
    /// malformed directory records, or a read failure.
    pub fn live_directory_path(&mut self, child: i64) -> Result<Vec<DirEntry>> {
        self.live_directory_path_while(child, || Ok(()))
    }

    pub(crate) fn live_directory_path_while(
        &mut self,
        mut child: i64,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<Vec<DirEntry>> {
        let root = self.boot.root_clus;
        let mut path = Vec::new();
        if child == root {
            return Ok(path);
        }
        let mut parents = HashMap::new();
        self.visit_live_directory_links(|parent, _, entry| {
            check()?;
            parents
                .entry(entry.clus)
                .and_modify(|owner| *owner = None)
                .or_insert(Some((parent, entry)));
            Ok(())
        })?;
        while child != root {
            let (parent, entry) = parents.remove(&child).flatten().ok_or_else(|| {
                RedSeaError::InvariantViolation {
                    message: format!("directory {child} has no unique live path to the boot root"),
                }
            })?;
            Self::validate_parent_slot(child, &self.read_sectors(child, 1)?)?;
            path.push(entry);
            child = parent;
        }
        path.reverse();
        Ok(path)
    }

    /// Read the stored contents of a live regular file described by `entry`.
    ///
    /// Supply a current entry from this volume and keep the image stable from
    /// lookup through the read. This method trusts the supplied cluster and size.
    /// A directory entry addresses directory records. A deleted or stale file
    /// entry can address sectors that now belong to another file.
    ///
    /// Use [`Self::open`] to resolve a live file by path. For a range, resolve
    /// the entry with [`Self::stat_bytes`], check that it is a regular file,
    /// and use [`Self::read_file_range`] on the same stable image. File-backed
    /// callers can use [`crate::open_image_for_stable_read`] to exclude editors.
    /// Data ends at the stored byte count, including any TempleOS archive header.
    ///
    /// # Errors
    ///
    /// - `InvalidField` if `entry.size < 0`
    /// - `InvariantViolation` if `entry.size` exceeds the volume's byte
    ///   extent, or if `entry.clus` falls in the reserved region (boot
    ///   sector or bitmap) for a non-empty file
    /// - Propagates `read_sectors` errors (bounds, I/O)
    pub fn read_file(&mut self, entry: &DirEntry) -> Result<Vec<u8>> {
        self.read_file_prefix(entry, u64::MAX)
    }

    /// Read at most `max_bytes` of stored file contents, starting at byte zero.
    /// Supply a current live regular-file record from this volume as in [`Self::read_file`].
    /// Checks the complete directory-entry extent against the volume and reads
    /// only the sectors containing the requested bytes.
    ///
    /// # Errors
    /// Returns the same entry validation errors as [`Self::read_file`] and
    /// propagates I/O or allocation errors while reading the prefix.
    pub fn read_file_prefix(&mut self, entry: &DirEntry, max_bytes: u64) -> Result<Vec<u8>> {
        self.read_file_range(entry, 0, max_bytes)
    }

    /// Read up to `max_bytes` stored bytes beginning at byte offset `skip_bytes`.
    /// The caller must supply a current live regular-file record from this volume
    /// and keep the image stable, as described in [`Self::read_file`].
    /// Checks the full file extent and reads only sectors containing the range.
    /// An offset at or beyond the file size returns an empty vector.
    ///
    /// # Errors
    /// Returns the same entry validation errors as [`Self::read_file`] and
    /// propagates I/O or allocation errors while reading the range.
    pub fn read_file_range(
        &mut self,
        entry: &DirEntry,
        skip_bytes: u64,
        max_bytes: u64,
    ) -> Result<Vec<u8>> {
        let size_u64 = u64::try_from(entry.size).map_err(|_| RedSeaError::InvalidField {
            field: "entry.size",
            value: entry.size,
        })?;
        if size_u64 == 0 {
            return Ok(Vec::new());
        }
        // Only nonempty files require a valid data cluster. TempleOS can
        // store -1 or 0 in the cluster field of an empty file.
        self.validate_data_cluster(entry.clus, "file")?;
        // Reject sizes larger than the whole volume.
        let cap = self.volume_byte_cap();
        if size_u64 > cap {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "file entry size {} exceeds volume byte cap {cap}",
                    entry.size
                ),
            });
        }
        let byte_off =
            self.checked_read_offset(entry.clus, size_u64.div_ceil(SECTOR_SIZE as u64))?;
        let length = size_u64.saturating_sub(skip_bytes).min(max_bytes);
        if length == 0 {
            return Ok(Vec::new());
        }
        let leading = skip_bytes % SECTOR_SIZE as u64;
        let sector_offset = byte_off.checked_add(skip_bytes - leading).ok_or_else(|| {
            RedSeaError::InvariantViolation {
                message: "file range offset overflows u64".into(),
            }
        })?;
        let buffer_index = |offset| {
            usize::try_from(offset).map_err(|_| RedSeaError::InvalidField {
                field: "entry.size",
                value: entry.size,
            })
        };
        // leading <= skip_bytes, so this sum is bounded by the file size.
        let start = buffer_index(leading)?;
        let end = buffer_index(leading + length)?;
        let mut buf = self.read_sectors_at(sector_offset, end.div_ceil(SECTOR_SIZE))?;
        buf.truncate(end);
        buf.drain(..start);
        Ok(buf)
    }

    /// Resolve a slash-delimited path and return the file's contents.
    ///
    /// Leading slashes are ignored; repeated slashes are collapsed.
    /// Walks one directory at a time starting from the root via `stat`.
    ///
    /// If the path resolves to a directory, returns `PathNotFound` rather
    /// than file bytes — callers that want to distinguish "file vs dir"
    /// should use `stat` directly and inspect the returned attr.
    ///
    /// # Errors
    ///
    /// Returns `PathNotFound` if any component is missing, if a component
    /// along the path is a file rather than a directory, if the final
    /// component is a directory rather than a file, or if the path
    /// contains `..`. Other errors bubble from `read_dir`/`read_file`.
    pub fn open(&mut self, path: &str) -> Result<Vec<u8>> {
        let entry = self.stat(path)?;
        if entry.attr.is_dir() {
            return Err(RedSeaError::PathNotFound {
                path: path.to_string(),
            });
        }
        self.read_file(&entry)
    }

    /// Resolve a slash-delimited path and return the matching directory
    /// entry (file or directory).
    ///
    /// Inspect attributes, size, cluster and timestamp without reading
    /// file contents. [`Self::open`] uses the same path resolution.
    ///
    /// Path resolution rules:
    ///
    /// - Leading, trailing, and repeated slashes are collapsed.
    /// - An empty path or `/` returns the stored root self-entry. The check
    ///   requires a nonempty name and a live directory, and returns its fields as read.
    /// - `..` is rejected as a path component: this is a descent-only
    ///   resolver. Callers that need `..` semantics should normalize
    ///   paths themselves before calling.
    /// - A `.` component yields `PathNotFound`. Both structural names are
    ///   excluded from child lookup. Normalize `.` before calling if needed.
    /// - A soft-deleted entry is treated as non-existent.
    /// - **Duplicate names:** if two non-deleted entries in the same
    ///   directory share a name, `stat` returns the first one found in
    ///   on-disk order. Normal TempleOS whole-file writes replace an existing
    ///   matching regular file.
    ///   [`crate::verify::verify_volume`] reports duplicate live names.
    ///
    /// # Errors
    ///
    /// Returns `PathNotFound` if any component is missing, or if `..`
    /// appears. Propagates `read_dir` errors.
    pub fn stat(&mut self, path: &str) -> Result<DirEntry> {
        self.stat_bytes(path.as_bytes())
    }

    /// Resolve a live entry by its exact on-disk path bytes, including non-UTF-8 names.
    ///
    /// # Errors
    ///
    /// Uses the path rules and reports the same errors as [`Self::stat`].
    pub fn stat_bytes(&mut self, path: &[u8]) -> Result<DirEntry> {
        self.resolve_path_bytes(path, EntryVisibility::LiveOnly, |_, _| {})
    }

    /// Resolve a path as in [`Self::stat`], allowing a soft-deleted final entry.
    /// A live match takes precedence. Otherwise the first matching deleted
    /// entry in disk order is returned. All ancestors must be live directories.
    /// A deleted record describes the former file or directory. Its sectors may
    /// have been reused. See [`Self::read_file`] for the content-read contract.
    ///
    /// # Errors
    ///
    /// Returns the same path resolution and read errors as [`Self::stat`].
    pub fn stat_including_deleted(&mut self, path: &str) -> Result<DirEntry> {
        self.stat_with_visibility(path, EntryVisibility::IncludeDeleted)
    }

    /// Resolve a path through live directories and select its final entry by visibility.
    ///
    /// # Errors
    ///
    /// Returns [`RedSeaError::PathNotFound`] when no record of the requested
    /// visibility matches, including the root for [`EntryVisibility::DeletedOnly`].
    /// Other errors follow [`Self::stat`].
    pub fn stat_with_visibility(
        &mut self,
        path: &str,
        visibility: EntryVisibility,
    ) -> Result<DirEntry> {
        self.resolve_path_bytes(path.as_bytes(), visibility, |_, _| {})
    }

    /// Resolve a path as in `stat`, visiting each matched component in order.
    /// The visitor receives the parent directory cluster and the on-disk entry.
    /// The root has no path components. If lookup fails partway through, the
    /// visitor has seen only the components that resolved successfully.
    ///
    /// # Errors
    ///
    /// Returns the same path resolution and read errors as [`Self::stat`].
    pub fn stat_with_components(
        &mut self,
        path: &str,
        visit: impl FnMut(i64, &DirEntry),
    ) -> Result<DirEntry> {
        self.resolve_path_bytes(path.as_bytes(), EntryVisibility::LiveOnly, visit)
    }

    /// Resolve a slash-delimited byte path, visiting each matched component.
    /// Visibility applies to the final record. All ancestors must be live directories.
    ///
    /// # Errors
    ///
    /// Uses the path rules and reports the same errors as [`Self::stat_with_visibility`].
    pub fn resolve_path_bytes(
        &mut self,
        path: &[u8],
        visibility: EntryVisibility,
        mut visit: impl FnMut(i64, &DirEntry),
    ) -> Result<DirEntry> {
        let components: Vec<&[u8]> = path
            .split(|&b| b == b'/')
            .filter(|s| !s.is_empty())
            .collect();
        let not_found = || RedSeaError::PathNotFound {
            path: String::from_utf8_lossy(path).into_owned(),
        };

        // Reject '..' explicitly. Allowing it would let callers traverse
        // upward unexpectedly; open()/stat() are descent-only operations
        // by contract.
        if components.contains(&b"..".as_slice()) {
            return Err(not_found());
        }

        // The boot sector identifies the root directory's first sector.
        // Return the live, nonempty directory record stored in its first slot.
        // Name spelling, recorded cluster and size are returned as stored.
        // Discovery applies its own plausibility checks to those fields.
        let Some((last, rest)) = components.split_last() else {
            if visibility == EntryVisibility::DeletedOnly {
                return Err(not_found());
            }
            let first_sector = self.read_sectors(self.boot.root_clus, 1)?;
            // Check for a terminator slot 0 explicitly. `is_terminator`
            // means `name[0] == 0`, which is independent of the `attr`
            // field — an attacker could craft bytes with DIR set in
            // `attr` but `name[0] == 0`, and the subsequent is_dir()
            // check would NOT catch that. The explicit terminator check
            // is meaningfully distinct from the later is_dir/is_deleted
            // checks, not a coincidental duplicate. Mirrors read_dir's
            // slot-0 validation.
            if DirEntry::is_terminator(&first_sector) {
                return Err(RedSeaError::InvariantViolation {
                    message: format!(
                        "root self-entry at cluster {} is a terminator (name[0]==0)",
                        self.boot.root_clus
                    ),
                });
            }
            let entry = DirEntry::parse(&first_sector)?;
            if !entry.attr.is_dir() {
                return Err(RedSeaError::InvariantViolation {
                    message: format!(
                        "root self-entry at cluster {} has non-directory attr {:#06x}",
                        self.boot.root_clus,
                        entry.attr.raw()
                    ),
                });
            }
            if entry.attr.is_deleted() {
                return Err(RedSeaError::InvariantViolation {
                    message: format!(
                        "root self-entry at cluster {} is marked deleted",
                        self.boot.root_clus
                    ),
                });
            }
            return Ok(entry);
        };

        // Walk intermediate directories, carrying only the next cluster to
        // read rather than holding a full Vec<DirEntry> across iterations.
        // read_dir skips the self-entry at slot zero. Exclude both structural
        // names during descent, wherever they occur among the remaining slots.
        let mut current_clus = self.boot.root_clus;
        for component in rest {
            let dir = self.read_dir(current_clus)?;
            let sub = dir.iter().find(|e| {
                !e.attr.is_deleted()
                    && e.attr.is_dir()
                    && e.name != b".."
                    && e.name != b"."
                    && e.name == *component
            });
            match sub {
                Some(e) => {
                    visit(current_clus, e);
                    current_clus = e.clus;
                }
                None => return Err(not_found()),
            }
        }

        // Resolve the final component. Unlike open(), we don't care whether
        // it's a file or directory — caller will check via returned attr.
        // Same `.`/`..` filter for the same defense-in-depth reason.
        let mut matches = self
            .read_dir(current_clus)?
            .into_iter()
            .filter(|e| e.name != b".." && e.name != b"." && e.name == *last);
        let entry = match visibility {
            EntryVisibility::LiveOnly => matches.find(|entry| !entry.attr.is_deleted()),
            EntryVisibility::DeletedOnly => matches.find(|entry| entry.attr.is_deleted()),
            EntryVisibility::IncludeDeleted => match matches.next() {
                // A later live record may have reused the same name.
                Some(first) if first.attr.is_deleted() => matches
                    .find(|entry| !entry.attr.is_deleted())
                    .or(Some(first)),
                first => first,
            },
        }
        .ok_or_else(not_found)?;
        visit(current_clus, &entry);
        Ok(entry)
    }

    /// Resolve a live directory for traversal, visiting the entries along its path.
    /// For the root, this checks its self-record against the boot sector before
    /// returning the starting cluster. Use [`Self::stat_bytes`] to inspect the
    /// recorded fields of an inconsistent root.
    ///
    /// # Errors
    /// Returns an error if the path cannot be resolved, names a file, or the
    /// root's self-record disagrees with the boot sector's root cluster.
    pub fn resolve_directory_bytes(
        &mut self,
        path: &[u8],
        visit: impl FnMut(i64, &DirEntry),
    ) -> Result<DirEntry> {
        let entry = self.resolve_path_bytes(path, EntryVisibility::LiveOnly, visit)?;
        if !entry.attr.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                format!("not a directory: {}", String::from_utf8_lossy(path)),
            )
            .into());
        }
        let boot_root = self.boot.root_clus;
        if path.iter().all(|&byte| byte == b'/') && entry.clus != boot_root {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "root directory self-record points to cluster {}, boot sector specifies {boot_root}",
                    entry.clus
                ),
            });
        }
        Ok(entry)
    }
}

/// Write-capable methods. Only available when the source also implements
/// `Write` — read-only sources (e.g. memory-mapped read-only files) see
/// an `RedSeaImage` with just the read methods from the block above.
impl<RW: Read + Write + Seek> RedSeaImage<RW> {
    fn ensure_writable(&self) -> Result<()> {
        if self.writes_blocked {
            return Err(std::io::Error::other(
                "writes disabled after a failed rollback. Remount and inspect the image.",
            )
            .into());
        }
        Ok(())
    }

    /// Write `data` to contiguous 512-byte sectors starting at `cluster`.
    ///
    /// `data.len()` must be a non-zero multiple of `SECTOR_SIZE`. The
    /// number of sectors written is `data.len() / SECTOR_SIZE`. Bounds-
    /// checked against `volume_end` the same way `read_sectors` checks
    /// its reads — a write that would extend past the volume is refused
    /// before any I/O happens.
    ///
    /// **Note:** low-level primitive. Does NOT enforce `cluster` in the
    /// data area, so CAN be used to rewrite the bitmap region (needed
    /// by the writer) or (in principle) the boot sector. Higher-level
    /// write operations are expected to compute their cluster targets
    /// correctly.
    ///
    /// # Errors
    ///
    /// - `InvalidField` if `cluster` is negative
    /// - `InvariantViolation` if:
    ///   - `data.len()` is zero or not a multiple of `SECTOR_SIZE`
    ///   - sector count exceeds `i64::MAX`
    ///   - `cluster + count` overflows i64
    ///   - the write would extend past `volume_end`
    /// - `Io` on seek/write failure or if a failed rollback disabled writes
    pub fn write_sectors(&mut self, cluster: i64, data: &[u8]) -> Result<()> {
        self.ensure_writable()?;
        if cluster < 0 {
            return Err(RedSeaError::InvalidField {
                field: "cluster",
                value: cluster,
            });
        }
        if data.is_empty() {
            return Err(RedSeaError::InvariantViolation {
                message: "write_sectors called with empty data".to_string(),
            });
        }
        if !data.len().is_multiple_of(SECTOR_SIZE) {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "write_sectors data length {} not a multiple of {SECTOR_SIZE}",
                    data.len()
                ),
            });
        }
        let count = data.len() / SECTOR_SIZE;
        let count_i64 = i64::try_from(count).map_err(|_| RedSeaError::InvariantViolation {
            message: format!("sector_count {count} exceeds i64::MAX"),
        })?;
        let last_plus_one =
            cluster
                .checked_add(count_i64)
                .ok_or_else(|| RedSeaError::InvariantViolation {
                    message: format!("cluster {cluster} + count {count} overflows i64"),
                })?;
        let vol_end = self.boot.volume_end();
        if last_plus_one > vol_end {
            return Err(RedSeaError::InvariantViolation {
                message: format!(
                    "write of {count} sectors at cluster {cluster} extends past volume_end {vol_end}"
                ),
            });
        }
        let byte_off = self.cluster_to_byte_offset(cluster)?;
        self.source.seek(SeekFrom::Start(byte_off))?;
        self.revision = self.revision.wrapping_add(1);
        self.source.write_all(data)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attr::{Attr, raw as attr_raw};
    use std::io::Cursor;

    /// Synthesize a tiny valid RedSea volume in memory, with configurable
    /// boot-sector fields and a single 1-sector root directory containing
    /// just its self-entry (so read_dir(root) returns an empty entry list).
    fn synth_volume(sects: i64, root_clus: i64, bitmap_sects: i64, drv_offset: i64) -> Vec<u8> {
        synth_volume_with_root_size(sects, root_clus, bitmap_sects, drv_offset, 512)
    }

    /// Like `synth_volume`, but lets the caller pick the root directory's
    /// self-reported `size` field (which drives `read_dir`'s two-step read).
    /// Used to exercise non-sector-aligned and zero-size edge cases.
    fn synth_volume_with_root_size(
        sects: i64,
        root_clus: i64,
        bitmap_sects: i64,
        drv_offset: i64,
        root_size: i64,
    ) -> Vec<u8> {
        let total_bytes = usize::try_from(sects).unwrap() * SECTOR_SIZE;
        let mut v = vec![0u8; total_bytes];
        // Boot sector at drv_offset * 512.
        let boot_off = usize::try_from(drv_offset).unwrap() * SECTOR_SIZE;
        v[boot_off + 3] = 0x88;
        v[boot_off + 8..boot_off + 16].copy_from_slice(&drv_offset.to_le_bytes());
        v[boot_off + 16..boot_off + 24].copy_from_slice(&sects.to_le_bytes());
        v[boot_off + 24..boot_off + 32].copy_from_slice(&root_clus.to_le_bytes());
        v[boot_off + 32..boot_off + 40].copy_from_slice(&bitmap_sects.to_le_bytes());
        v[boot_off + 40..boot_off + 48].copy_from_slice(&0xDEAD_BEEF_i64.to_le_bytes());
        v[boot_off + 510..boot_off + 512].copy_from_slice(&0xAA55_u16.to_le_bytes());
        // Root dir self-entry at root_clus * 512, with caller-specified size.
        let root_off = usize::try_from(root_clus).unwrap() * SECTOR_SIZE;
        v[root_off..root_off + 2]
            .copy_from_slice(&(attr_raw::DIR | attr_raw::CONTIGUOUS).to_le_bytes());
        v[root_off + 2] = b'.';
        v[root_off + 40..root_off + 48].copy_from_slice(&root_clus.to_le_bytes());
        v[root_off + 48..root_off + 56].copy_from_slice(&root_size.to_le_bytes());
        v
    }

    #[test]
    fn mount_synthetic_volume_and_read_root() {
        // sects=16, bitmap_sects=1 (one sector covers 4096 bits ≥ 16).
        // drv_offset=0, data_area=2, root_clus=2.
        let v = synth_volume(16, 2, 1, 0);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).expect("mount");
        let entries = img.root_dir().expect("root_dir");
        assert!(entries.is_empty(), "synthetic empty root has no children");
    }

    #[test]
    fn mount_reports_unexpected_eof_on_an_incomplete_boot_sector() {
        let result = RedSeaImage::mount(Cursor::new([0; SECTOR_SIZE - 1]), 0);
        assert!(matches!(result, Err(RedSeaError::Io(e))
            if e.kind() == std::io::ErrorKind::UnexpectedEof));
    }

    #[test]
    fn read_sectors_rejects_past_volume_end() {
        let v = synth_volume(16, 2, 1, 0);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        // Volume is sectors 0..16. Reading at cluster 15 for 2 sectors
        // would reach sector 17 > 16 → reject.
        let err = img.read_sectors(15, 2).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message } if message.contains("volume_end")),
            "expected past-volume rejection, got {err}"
        );
    }

    #[test]
    fn read_sectors_accepts_exact_volume_end_boundary() {
        // Boundary-accept case: reading up to (but not past) volume_end
        // must succeed. Volume is sectors 0..16 (volume_end=16). Reading
        // cluster=14, count=2 reads sectors 14 and 15, with last_plus_one
        // = 16 == volume_end. This should be accepted.
        let v = synth_volume(16, 2, 1, 0);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        let bytes = img
            .read_sectors(14, 2)
            .expect("boundary read should succeed");
        assert_eq!(bytes.len(), 2 * SECTOR_SIZE);
    }

    #[test]
    fn large_read_checks_physical_extent_of_metadata_only_image() {
        let mut bytes = synth_volume(1024, 2, 1, 0);
        bytes.truncate(3 * SECTOR_SIZE);
        let mut img = RedSeaImage::mount(Cursor::new(bytes), 0).unwrap();
        assert_eq!(img.root_dir().unwrap(), []);
        let error = img.read_sectors(3, 1021).unwrap_err();
        assert!(matches!(error, RedSeaError::Io(e)
            if e.kind() == std::io::ErrorKind::UnexpectedEof));
    }

    #[test]
    fn large_read_uses_bounded_chunks_when_backing_length_is_unknown() {
        struct Device(Cursor<Vec<u8>>);
        impl Read for Device {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                assert!(out.len() <= READ_CHUNK);
                self.0.read(out)
            }
        }
        impl Seek for Device {
            fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
                match pos {
                    SeekFrom::End(_) => Err(std::io::ErrorKind::Unsupported.into()),
                    _ => self.0.seek(pos),
                }
            }
        }
        let mut bytes = synth_volume(1024, 2, 1, 0);
        let start = 3 * SECTOR_SIZE;
        let len = READ_CHUNK + SECTOR_SIZE;
        bytes[start + len - 1] = 0xab;
        let expected = bytes[start..start + len].to_vec();
        let mut img = RedSeaImage::mount(Device(Cursor::new(bytes)), 0).unwrap();
        assert_eq!(img.read_sectors(3, len / SECTOR_SIZE).unwrap(), expected);
    }

    #[test]
    fn file_prefix_checks_the_full_extent_and_reads_only_needed_sectors() {
        let mut v = synth_volume(16, 2, 1, 0);
        v.truncate(5 * SECTOR_SIZE);
        v[3 * SECTOR_SIZE..4 * SECTOR_SIZE].fill(b'A');
        v[4 * SECTOR_SIZE..].fill(b'B');
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        let entry = DirEntry {
            attr: Attr::from_raw(attr_raw::CONTIGUOUS),
            name: b"file".to_vec(),
            clus: 3,
            size: 2048,
            datetime: [0; 8],
        };
        assert_eq!(img.read_file_prefix(&entry, 0).unwrap(), b"");
        let bytes = img.read_file_prefix(&entry, 513).unwrap();
        assert_eq!(&bytes[..512], &[b'A'; 512]);
        assert_eq!(&bytes[512..], b"B");
        assert!(matches!(img.read_file(&entry), Err(RedSeaError::Io(e))
            if e.kind() == std::io::ErrorKind::UnexpectedEof));

        let invalid = DirEntry { clus: 15, ..entry };
        for limit in [0, 1] {
            assert!(matches!(img.read_file_prefix(&invalid, limit),
                Err(RedSeaError::InvariantViolation { message }) if message.contains("volume_end")));
        }
        assert!(matches!(img.read_file_range(&invalid, u64::MAX, u64::MAX),
            Err(RedSeaError::InvariantViolation { message }) if message.contains("volume_end")));
    }

    #[test]
    fn stored_range_seeks_to_the_requested_bytes_and_clips_at_eof() {
        struct CountReads {
            data: Cursor<Vec<u8>>,
            read_bytes: usize,
        }
        impl Read for CountReads {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                let count = self.data.read(out)?;
                self.read_bytes += count;
                Ok(count)
            }
        }
        impl Seek for CountReads {
            fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
                self.data.seek(pos)
            }
        }
        let mut v = synth_volume(16, 2, 1, 0);
        let data_start = 3 * SECTOR_SIZE;
        v[data_start + 1023..data_start + 1026].copy_from_slice(b"ABC");
        v[data_start + 1535..data_start + 1538].copy_from_slice(b"YZ!");
        let reader = CountReads {
            data: Cursor::new(v),
            read_bytes: 0,
        };
        let mut img = RedSeaImage::mount(reader, 0).unwrap();
        let entry = DirEntry {
            attr: Attr::from_raw(attr_raw::CONTIGUOUS),
            name: b"file".to_vec(),
            clus: 3,
            size: 1537,
            datetime: [0; 8],
        };
        let before = img.source.read_bytes;
        assert_eq!(img.read_file_range(&entry, 1023, 3).unwrap(), b"ABC");
        assert!(img.source.read_bytes - before <= 2 * SECTOR_SIZE);
        assert_eq!(img.read_file_range(&entry, 1535, u64::MAX).unwrap(), b"YZ");

        let before = img.source.read_bytes;
        for (skip, limit) in [(1024, 0), (1537, 10), (u64::MAX, u64::MAX)] {
            assert_eq!(img.read_file_range(&entry, skip, limit).unwrap(), b"");
        }
        assert_eq!(img.source.read_bytes, before);
    }

    #[test]
    fn read_file_rejects_size_exceeding_volume() {
        let v = synth_volume(16, 2, 1, 0);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        // Craft an entry claiming a size far larger than the whole volume
        // (16 * 512 = 8192 bytes).
        let bad = DirEntry {
            attr: Attr::from_raw(attr_raw::CONTIGUOUS),
            name: b"huge".to_vec(),
            clus: 3,
            size: 1_000_000_000,
            datetime: [0u8; 8],
        };
        let err = img.read_file(&bad).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message } if message.contains("volume byte cap")),
            "expected volume-cap rejection, got {err}"
        );
    }

    #[test]
    fn read_file_zero_size_returns_empty_without_touching_clus() {
        // A zero-byte file should short-circuit and never touch `clus`.
        // Verify this by giving it a cluster that would be invalid to
        // read (negative, and also past volume_end). Neither should fire
        // because we return early on size == 0.
        let v = synth_volume(16, 2, 1, 0);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        let empty = DirEntry {
            attr: Attr::from_raw(attr_raw::CONTIGUOUS),
            name: b"empty".to_vec(),
            clus: -999, // would be rejected if we actually read
            size: 0,
            datetime: [0u8; 8],
        };
        let bytes = img
            .read_file(&empty)
            .expect("zero-byte file short-circuits");
        assert_eq!(bytes, b"");
    }

    #[test]
    fn read_file_rejects_clus_in_reserved_region() {
        // Volume has data_area=2 (drv_offset=0 + 1 + bitmap_sects=1).
        // Cluster 0 is the boot sector, cluster 1 is the bitmap. Both
        // should be rejected for a file read.
        let v = synth_volume(16, 2, 1, 0);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        let bad = DirEntry {
            attr: Attr::from_raw(attr_raw::CONTIGUOUS),
            name: b"sneaky".to_vec(),
            clus: 0, // points at boot sector
            size: 100,
            datetime: [0u8; 8],
        };
        let err = img.read_file(&bad).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message } if message.contains("reserved region")),
            "expected reserved-region rejection for clus=0, got {err}"
        );
        // Same for cluster 1 (the bitmap).
        let bad2 = DirEntry { clus: 1, ..bad };
        let err = img.read_file(&bad2).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message } if message.contains("reserved region")),
            "expected reserved-region rejection for clus=1, got {err}"
        );
    }

    #[test]
    fn read_dir_rejects_clus_in_reserved_region() {
        let v = synth_volume(16, 2, 1, 0);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        // Try to read a "directory" at cluster 0 (the boot sector).
        let err = img.read_dir(0).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message } if message.contains("reserved region")),
            "expected reserved-region rejection, got {err}"
        );
    }

    #[test]
    fn read_dir_rejects_corrupt_slot_zero() {
        // Build a volume where slot 0 of the root directory is zeros
        // (a terminator from the reader's perspective) — simulating a
        // malformed or truncated volume.
        let mut v = synth_volume(16, 2, 1, 0);
        let root_off = 2 * SECTOR_SIZE;
        for b in v.iter_mut().skip(root_off).take(DIR_ENTRY_SIZE) {
            *b = 0;
        }
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        let err = img.read_dir(2).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message } if message.contains("slot 0")),
            "expected slot-0 rejection, got {err}"
        );
    }

    #[test]
    fn read_dir_rejects_dir_bit_plus_terminator_name() {
        // Attacker-crafted slot 0: DIR bit set in attr but name[0] == 0.
        // The terminator check must catch this; the is_dir() check alone
        // would NOT, because is_dir() only inspects the attr bits. This
        // proves the two checks are meaningfully distinct and both needed.
        let mut v = synth_volume(16, 2, 1, 0);
        let root_off = 2 * SECTOR_SIZE;
        // Zero everything then set ONLY the DIR+CONTIGUOUS attr bits,
        // leaving name[0]=0 (terminator).
        for b in v.iter_mut().skip(root_off).take(DIR_ENTRY_SIZE) {
            *b = 0;
        }
        v[root_off..root_off + 2]
            .copy_from_slice(&(attr_raw::DIR | attr_raw::CONTIGUOUS).to_le_bytes());
        // name[0] (root_off + NAME_OFFSET = root_off + 2) stays 0.

        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        let err = img.read_dir(2).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("terminator")),
            "expected terminator rejection even with DIR attr set, got {err}"
        );
    }

    #[test]
    fn read_dir_handles_zero_size_directory() {
        // Native directories occupy whole sectors even at creation. For an
        // irregular zero-size self-entry, the reader still inspects slot zero.
        // No complete child slots fit within the reported size.
        let v = synth_volume_with_root_size(16, 2, 1, 0, 0);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        let entries = img.read_dir(2).expect("zero-size dir reads cleanly");
        assert!(entries.is_empty(), "zero-size dir has no children");
    }

    #[test]
    fn read_dir_handles_sub_sector_directory_size() {
        // A directory with size=200 (less than one sector but covering
        // some slots): the `.max(1)` clamp reads one sector, and
        // iteration stops once `off + DIR_ENTRY_SIZE > limit` (where
        // limit=200). Slot 0 is the self-entry; subsequent slots would
        // start at offsets 64, 128, 192 — of which only 64 and 128 fit
        // (192 + 64 > 200 stops iteration). Both slots are zero in our
        // synth_volume so iteration hits a terminator first.
        let v = synth_volume_with_root_size(16, 2, 1, 0, 200);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        let entries = img.read_dir(2).expect("sub-sector dir reads cleanly");
        assert!(entries.is_empty(), "synth volume has no real entries");
    }

    #[test]
    fn read_dir_handles_two_sector_directory() {
        // An irregular 600-byte directory occupies two sectors. Read the
        // complete records in the partial final sector.
        let mut v = synth_volume_with_root_size(16, 2, 1, 0, 600);
        // Slot 8 is the first record in the second sector.
        let root_off = 2 * SECTOR_SIZE;
        let slot_8_off = root_off + 8 * DIR_ENTRY_SIZE;
        v[slot_8_off..slot_8_off + 2]
            .copy_from_slice(&(attr_raw::ARCHIVE | attr_raw::CONTIGUOUS).to_le_bytes());
        v[slot_8_off + 2..slot_8_off + 6].copy_from_slice(b"HELO");
        // slot_8_off + 6 is already 0 (null terminator)
        v[slot_8_off + 40..slot_8_off + 48].copy_from_slice(&5_i64.to_le_bytes());
        v[slot_8_off + 48..slot_8_off + 56].copy_from_slice(&100_i64.to_le_bytes());

        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        let entries = img.read_dir(2).expect("two-sector dir reads cleanly");
        // Slots 1..7 are zero (terminator at slot 1 stops iteration),
        // so the entry at slot 8 is NOT reached. This is correct
        // behavior — terminator is authoritative.
        assert!(
            entries.is_empty(),
            "terminator at slot 1 stops iteration before slot 8"
        );

        // Now verify that with NO terminator in slots 1..7 (we fill them
        // with a minimal live entry), we actually reach slot 8.
        let mut v2 = synth_volume_with_root_size(16, 2, 1, 0, 600);
        let root_off2 = 2 * SECTOR_SIZE;
        for slot_idx in 1..=7 {
            let off = root_off2 + slot_idx * DIR_ENTRY_SIZE;
            v2[off..off + 2]
                .copy_from_slice(&(attr_raw::ARCHIVE | attr_raw::CONTIGUOUS).to_le_bytes());
            v2[off + 2] = b'f';
            v2[off + 3] = b'0' + u8::try_from(slot_idx).unwrap();
            v2[off + 40..off + 48].copy_from_slice(&5_i64.to_le_bytes());
            v2[off + 48..off + 56].copy_from_slice(&1_i64.to_le_bytes());
        }
        // Plus the real entry at slot 8 (in second sector)
        let slot_8_off_v2 = root_off2 + 8 * DIR_ENTRY_SIZE;
        v2[slot_8_off_v2..slot_8_off_v2 + 2]
            .copy_from_slice(&(attr_raw::ARCHIVE | attr_raw::CONTIGUOUS).to_le_bytes());
        v2[slot_8_off_v2 + 2..slot_8_off_v2 + 6].copy_from_slice(b"HELO");
        v2[slot_8_off_v2 + 40..slot_8_off_v2 + 48].copy_from_slice(&5_i64.to_le_bytes());
        v2[slot_8_off_v2 + 48..slot_8_off_v2 + 56].copy_from_slice(&100_i64.to_le_bytes());

        let mut img2 = RedSeaImage::mount(Cursor::new(v2), 0).unwrap();
        let entries2 = img2.read_dir(2).expect("two-sector dir reads cleanly");
        // Should find 8 entries: slots 1..=7 (fillers f1..f7) plus slot 8
        // (HELO). Verify each entry individually so this test actually
        // proves iteration visited every slot in the expected order,
        // rather than just "returned 8 things".
        assert_eq!(
            entries2.len(),
            8,
            "should find all 8 non-terminator entries across both sectors"
        );
        for (i, expected_slot) in (1..=7).enumerate() {
            let expected_name = vec![b'f', b'0' + u8::try_from(expected_slot).unwrap()];
            assert_eq!(
                entries2[i].name, expected_name,
                "entry {i} should be filler f{expected_slot} (slot {expected_slot})"
            );
        }
        assert_eq!(
            entries2[7].name, b"HELO",
            "entry 7 should be HELO from second sector"
        );
    }

    #[test]
    fn read_file_negative_clus_reports_invalid_field() {
        // A negative cluster on a nonempty file is an invalid field, even
        // though its value also falls below the start of the data area.
        let v = synth_volume(16, 2, 1, 0);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        let bad = DirEntry {
            attr: Attr::from_raw(attr_raw::CONTIGUOUS),
            name: b"bad".to_vec(),
            clus: -5,
            size: 100,
            datetime: [0u8; 8],
        };
        let err = img.read_file(&bad).unwrap_err();
        assert!(
            matches!(
                &err,
                RedSeaError::InvalidField {
                    field: "cluster",
                    value: -5
                }
            ),
            "expected InvalidField for negative cluster, got {err}"
        );
    }

    #[test]
    fn stat_rejects_dot_path_component() {
        // Path lookup excludes the structural `.` record and any additional
        // child named `.`. A literal dot component therefore fails to resolve.
        let v = synth_volume(16, 2, 1, 0);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        let err = img.stat("/./anything").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::PathNotFound { .. }),
            "expected PathNotFound for path with '.', got {err}"
        );
        let err = img.stat("/.").unwrap_err();
        assert!(
            matches!(&err, RedSeaError::PathNotFound { .. }),
            "expected PathNotFound for /., got {err}"
        );
    }

    #[test]
    fn write_sectors_writes_and_read_sectors_reads_back() {
        // Round-trip: write a sector, then read it back. Verifies the
        // two primitives are byte-for-byte inverse at the sector level.
        let v = synth_volume(16, 2, 1, 0);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        // Write a distinctive pattern to a free data-area sector (3).
        let pattern: Vec<u8> = (0..SECTOR_SIZE)
            .map(|i| u8::try_from(i & 0xFF).unwrap())
            .collect();
        img.write_sectors(3, &pattern)
            .expect("write_sectors should succeed");
        let readback = img.read_sectors(3, 1).expect("read_sectors should succeed");
        assert_eq!(
            readback, pattern,
            "write/read round-trip must be byte-exact"
        );
    }

    #[test]
    fn write_sectors_rejects_non_sector_aligned_length() {
        let v = synth_volume(16, 2, 1, 0);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        let err = img.write_sectors(3, &[0u8; 100]).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("not a multiple of")),
            "expected non-alignment rejection, got {err}"
        );
    }

    #[test]
    fn write_sectors_rejects_empty_data() {
        let v = synth_volume(16, 2, 1, 0);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        let err = img.write_sectors(3, &[]).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("empty data")),
            "expected empty-data rejection, got {err}"
        );
    }

    #[test]
    fn write_sectors_rejects_past_volume_end() {
        // Symmetric to read_sectors_rejects_past_volume_end.
        let v = synth_volume(16, 2, 1, 0);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        let err = img.write_sectors(15, &[0u8; 2 * SECTOR_SIZE]).unwrap_err();
        assert!(
            matches!(&err, RedSeaError::InvariantViolation { message }
                if message.contains("volume_end")),
            "expected past-volume rejection, got {err}"
        );
    }

    #[test]
    fn write_sectors_rejects_negative_cluster() {
        let v = synth_volume(16, 2, 1, 0);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        let err = img.write_sectors(-1, &[0u8; SECTOR_SIZE]).unwrap_err();
        assert!(
            matches!(
                &err,
                RedSeaError::InvalidField {
                    field: "cluster",
                    value: -1
                }
            ),
            "expected InvalidField for negative cluster, got {err}"
        );
    }

    #[test]
    fn read_bitmap_returns_correct_length_and_is_idempotent() {
        // The synthetic volume has one zero-filled bitmap sector.
        let v = synth_volume(16, 2, 1, 0);
        let mut img = RedSeaImage::mount(Cursor::new(v), 0).unwrap();
        let bitmap = img.read_bitmap().expect("read_bitmap");
        assert_eq!(bitmap.len(), SECTOR_SIZE, "1 bitmap sector = 512 bytes");
        assert!(
            bitmap.iter().all(|&b| b == 0),
            "synth volume bitmap is untouched zeros"
        );

        // Idempotency: re-reading produces identical bytes.
        let bitmap2 = img.read_bitmap().expect("read_bitmap again");
        assert_eq!(bitmap, bitmap2, "bitmap reads must be idempotent");
    }
}
