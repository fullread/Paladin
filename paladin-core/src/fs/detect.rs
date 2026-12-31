//! Read-only discovery of sector-aligned volumes inside a disk image.

use std::io::{self, Read, Seek, SeekFrom};

use super::{RedSeaImage, SECTOR_SIZE};
use crate::{BootSector, RedSeaError, Result, is_redsea_signature};

const SCAN_BYTES: usize = 1024 * 1024;

/// A sector-aligned candidate with plausible boot and root fields and a complete volume extent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetectedVolume {
    /// Byte offset to pass to [`RedSeaImage::mount`]. This is independent
    /// of the original medium's sector numbering in `boot.drv_offset`.
    pub byte_offset: u64,
    /// Parsed geometry and volume ID for displaying the available volumes.
    pub boot: BootSector,
}

impl DetectedVolume {
    /// Recheck the scanned file's identity, volume offset, boot fields,
    /// current extent fit and root probe on the final read or edit handle.
    /// Keep the original scan handle open for the identity comparison.
    ///
    /// # Errors
    /// Returns an error if a check fails or an I/O operation fails.
    /// File contents and allocation bits are outside the scope of this check.
    pub fn validate_mount(
        &self,
        scanned_file: &std::fs::File,
        image: &mut RedSeaImage<std::fs::File>,
    ) -> Result<()> {
        if !image.is_mounted_file(scanned_file)? {
            return Err(io::Error::other("the image file has changed since the scan").into());
        }
        if image.volume_byte_offset != self.byte_offset
            || image.boot != self.boot
            || !self.fits(image.source.metadata()?.len())
            || !has_detectable_root(image)?
        {
            return Err(
                io::Error::other("the selected RedSea volume has changed since the scan").into(),
            );
        }
        Ok(())
    }

    fn fits(&self, image_len: u64) -> bool {
        // BootSector::parse checked that sects is positive. Comparing in sectors
        // avoids overflowing the volume size in bytes.
        self.boot.sects.unsigned_abs()
            <= image_len.saturating_sub(self.byte_offset) / SECTOR_SIZE as u64
    }
}

fn has_detectable_root<R: Read + Seek>(image: &mut RedSeaImage<R>) -> Result<bool> {
    // stat("/") reads only the root's first sector. A corrupt size field
    // must never drive an allocation during detection or revalidation.
    let root = match image.stat("/") {
        Ok(root) => root,
        Err(e @ RedSeaError::Io(_)) => return Err(e),
        Err(_) => return Ok(false),
    };
    let Ok(size) = u64::try_from(root.size) else {
        return Ok(false);
    };
    let boot = image.boot;
    let remaining_sectors = (boot.volume_end() - boot.root_clus).unsigned_abs();
    Ok(root.name == b"."
        && root.clus == boot.root_clus
        && size.div_ceil(SECTOR_SIZE as u64) <= remaining_sectors)
}

/// Find RedSea volumes at 512-byte boundaries, in ascending offset order.
///
/// Scans from the beginning. The boot geometry must parse and the declared
/// volume must fit in the image. The root must be a live `.` directory
/// with the boot sector's root cluster and a nonnegative byte capacity
/// that fits after rounding up to sectors. Zero and partial-sector sizes
/// can pass. Use [`crate::verify::verify_volume`] to check directory
/// contents and bitmap ownership. An empty result means no probe matched.
///
/// # Errors
/// Propagates a seek or read error from the underlying image.
pub fn detect_volumes<R: Read + Seek>(source: &mut R) -> Result<Vec<DetectedVolume>> {
    detect_volumes_while(source, || true)
}

/// Scan as in [`detect_volumes`], checking `keep_scanning` before each
/// buffered read and before seeking to a potential volume's root.
///
/// # Errors
/// Propagates a seek or read error. Returns an I/O error of kind
/// [`io::ErrorKind::Interrupted`] if `keep_scanning` returns false.
pub fn detect_volumes_while<R: Read + Seek>(
    source: &mut R,
    mut keep_scanning: impl FnMut() -> bool,
) -> Result<Vec<DetectedVolume>> {
    let mut check_cancelled = || {
        if keep_scanning() {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "volume scan cancelled",
            ))
        }
    };
    let image_len = source.seek(SeekFrom::End(0))?;
    let scan_end = image_len - image_len % SECTOR_SIZE as u64;
    let mut buf = vec![
        0;
        usize::try_from(scan_end)
            .unwrap_or(usize::MAX)
            .min(SCAN_BYTES)
    ];
    let mut found = Vec::new();
    let mut start = 0;
    while start < scan_end {
        check_cancelled()?;
        let len = usize::try_from(scan_end - start)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        // A root probe may have moved the cursor anywhere in the image.
        source.seek(SeekFrom::Start(start))?;
        source.read_exact(&mut buf[..len])?;
        let (sectors, _) = buf[..len].as_chunks::<SECTOR_SIZE>();
        for (i, sector) in sectors.iter().enumerate() {
            if !is_redsea_signature(sector) {
                continue;
            }
            let Ok(boot) = BootSector::parse(sector) else {
                continue;
            };
            let byte_offset = start + (i * SECTOR_SIZE) as u64;
            let candidate = DetectedVolume { byte_offset, boot };
            if !candidate.fits(image_len) {
                continue;
            }
            check_cancelled()?;
            let mut image = RedSeaImage {
                source: &mut *source,
                volume_byte_offset: byte_offset,
                boot,
                writes_blocked: false,
                revision: 0,
            };
            if has_detectable_root(&mut image)? {
                found.push(candidate);
            }
        }
        start += len as u64;
    }
    Ok(found)
}
