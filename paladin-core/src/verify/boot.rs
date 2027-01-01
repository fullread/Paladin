//! Structural boot checks for the selected volume, independent of its filename.

use std::io::{ErrorKind, Read, Seek, SeekFrom};

use crate::iso::NativeBoot;
use crate::{BOOT_SECTOR_SIZE, RedSeaError, RedSeaImage, Result};

/// Recognition of TempleOS boot structures. This does not execute the loader.
#[derive(Debug, PartialEq, Eq)]
pub enum BootStatus {
    /// The native El Torito catalog, loader and live kernel passed validation.
    BootableIso,
    /// The partition loader references the live root kernel and its sector count.
    BootablePartition,
    /// No optical loader or partition boot code was found.
    NoLoader,
    /// A recognized loader or one of its required references is damaged.
    Invalid(String),
    /// Boot code is present but does not match a supported TempleOS layout.
    Unrecognized,
}

impl BootStatus {
    /// Human-readable explanation of the boot check, including any validation failure.
    #[must_use]
    pub fn detail(&self) -> &str {
        match self {
            Self::BootableIso => {
                "TempleOS ISO boot catalog, loader and kernel references passed inspection."
            }
            Self::BootablePartition => {
                "TempleOS partition loader points to the live kernel. Disk boot order and partition selection are not checked."
            }
            Self::NoLoader => "No TempleOS boot loader found for this volume.",
            Self::Invalid(reason) => reason,
            Self::Unrecognized => "This volume contains unrecognized boot code.",
        }
    }
}

/// Inspect only the mounted volume's boot path. Keep the backing bytes stable
/// while reading. A positive result concerns the volume, not BIOS boot order,
/// partition selection, or the behavior of the kernel when executed.
///
/// # Errors
///
/// Returns an error if reading or seeking in the underlying image fails.
/// Malformed boot structures are reported as [`BootStatus::Invalid`].
pub fn boot_status<R: Read + Seek>(image: &mut RedSeaImage<R>) -> Result<BootStatus> {
    match inspect(image) {
        // Preserve real read failures rather than reporting a damaged loader.
        Err(RedSeaError::Io(e)) if e.kind() != ErrorKind::InvalidData => Err(e.into()),
        Err(e) => Ok(BootStatus::Invalid(e.to_string())),
        result => result,
    }
}

fn inspect<R: Read + Seek>(image: &mut RedSeaImage<R>) -> Result<BootStatus> {
    let (source, offset) = image.inspection_source();
    match crate::iso::verify_native_boot_if_present(source, offset)? {
        NativeBoot::Verified => return Ok(BootStatus::BootableIso),
        NativeBoot::UnknownLoader => return Ok(BootStatus::Unrecognized),
        NativeBoot::Absent => {}
    }
    let mut sector = [0; BOOT_SECTOR_SIZE];
    source.seek(SeekFrom::Start(offset))?;
    source.read_exact(&mut sector)?;
    if sector[..3] == [0; 3] && sector[48..510].iter().all(|&b| b == 0) {
        return Ok(BootStatus::NoLoader);
    }

    // Adam/Opt/Boot/BootHDIns.HC uses CFAT32Boot.code (byte 90) even on
    // RedSea. BootHD.HC begins with CLD and stores BHD_BLK_CNT immediately
    // before the 16-byte BIOS disk address packet for single-sector reads.
    if sector[..3] != [0xeb, 88, 0x90] || sector[90] != 0xfc {
        return Ok(BootStatus::Unrecognized);
    }
    // The loader's far jump skips its saved drive, block count and packet.
    // Check the destination as well as the packet to avoid matching data
    // elsewhere in an unfamiliar loader.
    let Some(pos) = (90..510 - 24).find(|&i| {
        sector[i] == 0xea
            && usize::from(u16::from_le_bytes([sector[i + 1], sector[i + 2]])) == i + 24
            && sector[i + 8..i + 16] == [16, 0, 1, 0, 0, 0, 0, 0]
            && sector[i + 24..510].windows(2).any(|w| w == [0xcd, 0x13])
    }) else {
        return Ok(BootStatus::Unrecognized);
    };
    let count = u16::from_le_bytes(sector[pos + 6..pos + 8].try_into().unwrap());
    let start = i64::from_le_bytes(sector[pos + 16..pos + 24].try_into().unwrap());
    let kernel = image.stat("/Kernel.BIN.C")?;
    if kernel.attr.is_dir()
        || kernel.size <= 0
        || kernel.clus != start
        || kernel.size.unsigned_abs().div_ceil(512) != u64::from(count)
    {
        return Ok(BootStatus::Invalid(
            "Partition loader does not point to the live /Kernel.BIN.C extent.".into(),
        ));
    }
    image.read_file_range(&kernel, kernel.size.unsigned_abs() - 1, 1)?;
    Ok(BootStatus::BootablePartition)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RedSeaFormatter;
    use std::io::Cursor;

    #[test]
    fn partition_check_requires_the_installed_loader_and_live_kernel_extent() {
        let mut disk = Cursor::new(vec![0; 64 * 512]);
        RedSeaFormatter::format(&mut disk, 64, 0, 0).unwrap();
        let mut volume = RedSeaImage::mount(&mut disk, 0).unwrap();
        volume.add_file(b"Kernel.BIN.C", &[1; 700]).unwrap();
        let kernel = volume.stat("/Kernel.BIN.C").unwrap().clus;
        assert_eq!(boot_status(&mut volume).unwrap(), BootStatus::NoLoader);

        // Synthetic boot metadata only. No loader is executed by this test.
        let bytes = disk.get_mut();
        bytes[..3].copy_from_slice(&[0xeb, 88, 0x90]);
        bytes[90] = 0xfc;
        let mut volume = RedSeaImage::mount(&mut disk, 0).unwrap();
        assert_eq!(boot_status(&mut volume).unwrap(), BootStatus::Unrecognized);

        let bytes = disk.get_mut();
        bytes[140..143].copy_from_slice(&[0xea, 164, 0]);
        bytes[146..148].copy_from_slice(&2u16.to_le_bytes());
        bytes[148..152].copy_from_slice(&[16, 0, 1, 0]);
        bytes[156..164].copy_from_slice(&kernel.to_le_bytes());
        bytes[185..187].copy_from_slice(&[0xcd, 0x13]);
        let mut volume = RedSeaImage::mount(&mut disk, 0).unwrap();
        assert_eq!(
            boot_status(&mut volume).unwrap(),
            BootStatus::BootablePartition
        );
        disk.get_mut()[146] = 1;
        let mut volume = RedSeaImage::mount(&mut disk, 0).unwrap();
        assert!(matches!(
            boot_status(&mut volume).unwrap(),
            BootStatus::Invalid(_)
        ));
    }
}
