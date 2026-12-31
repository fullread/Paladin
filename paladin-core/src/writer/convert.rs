//! Replace one file's stored representation in its existing directory slot.

use std::io::{Read, Seek, Write};

use super::ownership::file_extent;
use super::{
    DIR_ENTRY_SIZE, DirEntry, RedSeaError, RedSeaImage, Result, SECTOR_SIZE, attr_raw,
    build_renamed_entry, clear_bit, set_bit, validate_nonstructural_name,
    validate_renamed_filename,
};
use crate::{Attr, compression};

/// Whether to encode a file as a TempleOS archive or expand it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileConversion {
    /// Encode the file as a TempleOS `.Z` archive.
    Compress,
    /// Expand one layer of a TempleOS `.Z` archive.
    Decompress,
}

/// Metadata for a committed in-image file conversion. Sizes count stored
/// bytes, including any archive header and excluding sector padding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertedFile {
    /// Resulting filename bytes in the original parent directory.
    pub name: Vec<u8>,
    /// The source directory entry's size before conversion.
    pub stored_size_before: i64,
    /// The resulting directory entry's size after conversion.
    pub stored_size_after: i64,
}

fn invalid(message: &str) -> RedSeaError {
    RedSeaError::InvariantViolation {
        message: message.into(),
    }
}

impl<RW: Read + Write + Seek> RedSeaImage<RW> {
    /// Convert a live file and report its new name and both stored sizes
    /// once the staged writes commit.
    ///
    /// # Errors
    /// See [`Self::compress_file_in`] and [`Self::decompress_file_in`] for
    /// format, name, allocation and I/O errors.
    pub fn convert_file_in(
        &mut self,
        parent: i64,
        name: &[u8],
        conversion: FileConversion,
    ) -> Result<ConvertedFile> {
        self.convert_file_range_in(parent, name, conversion, 0, u64::MAX)
    }

    /// Replace a live file with the conversion of its selected byte range.
    /// Compression selects from the plain source and decompression selects
    /// from the expanded archive. Bytes outside the range are discarded.
    /// Decompression validates through the requested end of the range.
    /// Returns the committed file metadata, including both stored sizes.
    ///
    /// # Errors
    /// See [`Self::convert_file_in`] for conversion and commit errors.
    pub fn convert_file_range_in(
        &mut self,
        parent: i64,
        name: &[u8],
        conversion: FileConversion,
        skip_bytes: u64,
        max_bytes: u64,
    ) -> Result<ConvertedFile> {
        self.with_staged_writes(|image| {
            image.convert_file(
                parent,
                name,
                conversion == FileConversion::Compress,
                skip_bytes,
                max_bytes,
            )
        })
    }

    /// Convert a live plain file to a TempleOS archive and return its new
    /// filename. Sets the RedSea `COMPRESSED` bit, preserves the directory
    /// slot and timestamp, and releases unused source sectors.
    ///
    /// # Errors
    /// Rejects a name that would lose a trailing dot on expansion.
    /// Also rejects an archive, directory, missing source, invalid or occupied
    /// destination name, insufficient contiguous space, or conflicting storage
    /// ownership. Writes are staged on a fully backed volume. A commit error
    /// triggers rollback. A rollback failure blocks further writes on the mount.
    pub fn compress_file_in(&mut self, parent: i64, name: &[u8]) -> Result<Vec<u8>> {
        self.convert_file_in(parent, name, FileConversion::Compress)
            .map(|file| file.name)
    }

    /// Expand a live archive in its existing directory slot and return its
    /// resulting filename. One archive layer is removed. A resulting native
    /// `.Z` name keeps the compression flag, as with raw import. All other
    /// results clear that flag. The timestamp and remaining flags are preserved.
    /// An archive identified only by its attribute keeps its name.
    ///
    /// # Errors
    /// Rejects plain files, invalid archives, and the name, allocation or I/O
    /// failures described by [`Self::compress_file_in`].
    pub fn decompress_file_in(&mut self, parent: i64, name: &[u8]) -> Result<Vec<u8>> {
        self.convert_file_in(parent, name, FileConversion::Decompress)
            .map(|file| file.name)
    }

    fn conversion_target(
        &mut self,
        parent: i64,
        name: &[u8],
        compress: bool,
    ) -> Result<(usize, DirEntry, Vec<u8>)> {
        validate_nonstructural_name(name)?;
        let mut entries = self.read_dir(parent)?;
        let index = entries
            .iter()
            .position(|e| e.name == name && !e.attr.is_deleted())
            .ok_or_else(|| RedSeaError::PathNotFound {
                path: String::from_utf8_lossy(name).into_owned(),
            })?;
        let entry = entries.swap_remove(index);
        if entry.attr.is_dir() || entry.attr.has_any(attr_raw::VOL_ID) {
            return Err(invalid("conversion requires a live regular file"));
        }
        if compress == entry.is_archive() {
            return Err(invalid(if compress {
                "file is already an archive"
            } else {
                "file is not marked as an archive"
            }));
        }
        let dest = if compress {
            let archive = compression::z_filename(name);
            if compression::unz_filename(&archive) != name {
                return Err(invalid(
                    "rename the file before compressing it because its archive name would lose the trailing dot",
                ));
            }
            archive
        } else {
            compression::unz_filename(name).to_vec()
        };
        validate_renamed_filename(name, &dest)?;
        if entries
            .iter()
            .any(|e| !e.attr.is_deleted() && (e.name == dest || e.name == name))
        {
            return Err(invalid(
                "another live entry already has the source or destination name",
            ));
        }
        Ok((index, entry, dest))
    }

    fn convert_file(
        &mut self,
        parent: i64,
        name: &[u8],
        compress: bool,
        skip_bytes: u64,
        max_bytes: u64,
    ) -> Result<ConvertedFile> {
        let (index, mut entry, dest) = self.conversion_target(parent, name, compress)?;
        let stored_size_before = entry.size;
        let original = self.read_bitmap()?;
        self.check_directory_allocation(&original, parent)?;
        let old = file_extent(&entry)?;
        let mut bitmap = original.clone();
        let old_bits = if old.is_empty() {
            0..0
        } else {
            let count = usize::try_from(old.end - old.start)
                .map_err(|_| invalid("invalid source extent"))?;
            self.allocated_extent_bits(&original, old.start, count)?
        };
        for bit in old_bits.clone() {
            clear_bit(&mut bitmap, bit);
        }

        let (mut bytes, size) = if compress {
            let plain = self.read_file_range(&entry, skip_bytes, max_bytes)?;
            let archive = compression::compress(&plain)?;
            let size = archive.len();
            (archive, size)
        } else {
            let archive = self.read_file(&entry)?;
            let expanded = compression::expanded_size(&archive)?;
            let selected = expanded.saturating_sub(skip_bytes).min(max_bytes);
            let size = usize::try_from(selected)
                .map_err(|_| invalid("expanded size exceeds addressable storage"))?;
            (archive, size)
        };
        // Find real space for the selected result before expanding any phrases.
        // The original allocation is available to this staged replacement.
        let count = size.div_ceil(SECTOR_SIZE).max(1);
        let padded = count
            .checked_mul(SECTOR_SIZE)
            .ok_or_else(|| invalid("file size overflow"))?;
        let (first, clus) = if count <= old_bits.len() {
            (old_bits.start, old.start)
        } else {
            let (bit, run) = self.find_free_contiguous_run(&bitmap, count)?;
            (bit, run.start)
        };
        let end = clus + i64::try_from(count).map_err(|_| invalid("invalid destination extent"))?;
        let (sector, offset) = self.locate_dir_slot(parent, index + 1)?;
        self.check_conversion_ownership(parent, index, sector, &old, &(clus..end))?;

        if !compress {
            bytes = compression::decompress_range(&bytes, skip_bytes, max_bytes)?;
        }
        bytes
            .try_reserve_exact(padded - size)
            .map_err(std::io::Error::other)?;
        bytes.resize(padded, 0);
        self.write_sectors(clus, &bytes)?;
        for bit in first..first + count {
            set_bit(&mut bitmap, bit);
        }
        let (old_sectors, _) = original.as_chunks::<SECTOR_SIZE>();
        let (new_sectors, _) = bitmap.as_chunks::<SECTOR_SIZE>();
        for (i, (before, after)) in old_sectors.iter().zip(new_sectors).enumerate() {
            if before != after {
                let i = i64::try_from(i).map_err(|_| invalid("bitmap sector overflow"))?;
                self.write_sectors(self.boot().drv_offset + 1 + i, after)?;
            }
        }
        entry.clus = clus;
        entry.size = i64::try_from(size).map_err(|_| invalid("file size exceeds RedSea field"))?;
        let flags = entry.attr.raw();
        entry.attr = Attr::from_raw(if compress || compression::has_z_suffix(&dest) {
            flags | attr_raw::COMPRESSED
        } else {
            flags & !attr_raw::COMPRESSED
        });
        let mut directory_sector = self.read_sectors(sector, 1)?;
        directory_sector[offset..offset + DIR_ENTRY_SIZE]
            .copy_from_slice(&build_renamed_entry(&entry, &dest));
        self.write_sectors(sector, &directory_sector)?;
        Ok(ConvertedFile {
            name: dest,
            stored_size_before,
            stored_size_after: entry.size,
        })
    }
}
