//! Create editable RedSea discs, bootable TempleOS distribution copies, and host-folder data discs.

mod bootable;
pub(crate) use bootable::{NativeBoot, verify_native_boot_if_present};
mod descriptor;
mod recipe;
mod standard;
pub use recipe::BootRecipe;

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use crate::{RedSeaFormatter, Result};

const BLOCK_SIZE: u32 = 2048;
const REDSEA_SECTOR_BYTES: u32 = 512;
// Both the native distribution and TempleOS MountFile use CD block 22.
const VOLUME_LBA: u32 = 22;
/// Byte offset of the RedSea volume in Paladin data discs and native TempleOS distributions.
pub const VOLUME_BYTE_OFFSET: u64 = VOLUME_LBA as u64 * BLOCK_SIZE as u64;
/// Default RedSea volume capacity in mebibytes.
pub const DEFAULT_CAPACITY_MIB: u32 = 16;
/// Largest whole-MiB capacity that fits a single ISO 9660 file extent.
pub const MAX_CAPACITY_MIB: u32 = 4095;

/// Create a nonbootable data disc containing an empty writable RedSea volume.
/// ISO 9660 readers can extract the same volume as `REDSEA.IMG`.
///
/// # Errors
/// Returns an error for capacities outside 1–4095 MiB, an existing destination,
/// or an I/O or format failure. A failed write does not publish a partial ISO.
pub fn create_data_iso(destination: &Path, capacity_mib: u32) -> Result<()> {
    check_capacity(capacity_mib)?;
    let volume_bytes = capacity_mib * 1024 * 1024;
    publish_new_image(destination, |file, _| {
        descriptor::write_iso_structure(file, volume_bytes)?;
        RedSeaFormatter::format(
            file,
            i64::from(volume_bytes / REDSEA_SECTOR_BYTES),
            i64::from(VOLUME_LBA * BLOCK_SIZE / REDSEA_SECTOR_BYTES),
            VOLUME_BYTE_OFFSET,
        )
    })
}

/// Create an independently editable, bootable disc from a TempleOS distribution ISO.
/// Preserves the source's boot catalog, loader, kernel placement and filesystem bytes.
///
/// # Errors
/// Returns an error for an invalid template, an existing output or an I/O failure.
pub fn create_bootable_iso(source: &Path, destination: &Path) -> Result<()> {
    publish_new_image(destination, |file, _| bootable::copy_template(source, file))
}

/// Inspect the El Torito catalog, loader and RedSea kernel of a native TempleOS ISO.
///
/// # Errors
/// Returns an error if the image cannot be read or its boot layout is invalid.
pub fn check_bootable_iso(path: &Path) -> Result<()> {
    bootable::check(&mut File::open(path)?)
}

/// Create a bootable TempleOS ISO with the requested total RedSea volume capacity.
/// Additional sectors are available for files when the copy is opened in Paladin.
/// The original distribution is read only.
///
/// # Errors
/// Returns an error for a capacity outside 1–4095 MiB or smaller than the
/// source volume, an unsupported template layout, an existing output or an I/O failure.
pub fn create_bootable_iso_with_capacity(
    source: &Path,
    destination: &Path,
    capacity_mib: u32,
) -> Result<()> {
    check_capacity(capacity_mib)?;
    publish_new_image(destination, |file, _| {
        bootable::copy_template_with_capacity(source, file, capacity_mib)
    })
}

fn check_capacity(capacity_mib: u32) -> Result<()> {
    if (1..=MAX_CAPACITY_MIB).contains(&capacity_mib) {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("RedSea capacity must be 1–{MAX_CAPACITY_MIB} MiB"),
    )
    .into())
}

/// Write a standard ISO 9660 data disc from the contents of a host folder.
/// The output may be inside the source folder.
///
/// # Errors
/// Returns an error for unsupported directory entries, an existing destination,
/// data exceeding the format limits or an I/O failure.
pub fn create_standard_iso(folder: &Path, destination: &Path) -> Result<()> {
    let folder = folder.canonicalize()?;
    if !folder.is_dir() {
        return Err(
            io::Error::new(io::ErrorKind::InvalidInput, "ISO source must be a folder").into(),
        );
    }
    publish_new_image(destination, |file, staging| {
        standard::write_folder_iso(&folder, file, staging)
    })
}

/// Stage the image beside its final path and publish it without replacing any file.
pub(crate) fn publish_new_image<T>(
    destination: &Path,
    write: impl FnOnce(&mut File, &Path) -> Result<T>,
) -> Result<T> {
    publish_image(destination, false, |file, staging, _| write(file, staging))
}

pub(crate) fn publish_image<T>(
    destination: &Path,
    replace: bool,
    write: impl FnOnce(&mut File, &Path, Option<&mut same_file::Handle>) -> Result<T>,
) -> Result<T> {
    let name = destination
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "choose an image filename"))?;
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let target = parent.join(name);
    let mut existing = match fs::symlink_metadata(&target) {
        Ok(meta) if replace && meta.is_file() => {
            let file = File::options().read(true).write(true).open(&target)?;
            file.try_lock().map_err(io::Error::from)?;
            Some(same_file::Handle::from_file(file)?)
        }
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("destination already exists: {}", destination.display()),
            )
            .into());
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    let staging_path = temp.path().to_owned();
    let result = write(temp.as_file_mut(), &staging_path, existing.as_mut())?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    if let Some(original) = existing {
        if original != same_file::Handle::from_path(&target)? {
            return Err(io::Error::other("output changed while building the image").into());
        }
        let permissions = original.as_file().metadata()?.permissions();
        #[cfg(unix)]
        let permissions = {
            use std::os::unix::fs::PermissionsExt;
            fs::Permissions::from_mode(permissions.mode() & 0o777)
        };
        temp.as_file().set_permissions(permissions)?;
        // MoveFileEx cannot replace an open destination on all Windows filesystems.
        // Keep its lock through validation and staging, then close it before the rename.
        #[cfg(windows)]
        drop(original);
        temp.persist(target).map_err(|e| e.error)?;
    } else {
        temp.persist_noclobber(target).map_err(|e| e.error)?;
    }
    Ok(result)
}
