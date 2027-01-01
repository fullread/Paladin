//! The native 5.03 disc boots through an x86 El Torito no-emulation entry.
//! The first-stage loader addresses the kernel by sector.

mod resize;

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use super::{BLOCK_SIZE, REDSEA_SECTOR_BYTES, VOLUME_BYTE_OFFSET};
use crate::{BootSector, DirEntry, RedSeaImage, Result};

type Block = [u8; BLOCK_SIZE as usize];

fn invalid(reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("invalid TempleOS bootable ISO: {reason}"),
    )
}

fn block(file: &mut (impl Read + Seek), lba: u32) -> io::Result<Block> {
    file.seek(SeekFrom::Start(u64::from(lba) * u64::from(BLOCK_SIZE)))?;
    let mut bytes = [0; BLOCK_SIZE as usize];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn descriptor(file: &mut (impl Read + Seek), lba: u32, kind: u8) -> io::Result<Block> {
    let bytes = block(file, lba)?;
    if bytes[0] != kind || &bytes[1..7] != b"CD001\x01" {
        return Err(invalid("missing native ISO volume descriptors"));
    }
    Ok(bytes)
}

fn volume_blocks(descriptor: &Block) -> Option<u32> {
    let blocks = u32::from_le_bytes(descriptor[80..84].try_into().unwrap());
    let mirror = u32::from_be_bytes(descriptor[84..88].try_into().unwrap());
    // Native optical descriptors encode 2048-byte blocks in both byte orders.
    (blocks == mirror && descriptor[128..132] == [0, 8, 8, 0]).then_some(blocks)
}

fn supplementary_volume_end(file: &mut (impl Read + Seek), length: u64) -> io::Result<u64> {
    // Kernel/BlkDev/DskCDDVD.HC compares the native CISOPriDesc publisher at byte 314.
    let supplementary = descriptor(file, 18, 2)?;
    if &supplementary[314..330] != b"TempleOS RedSea\0" {
        return Err(invalid("missing TempleOS RedSea supplementary descriptor"));
    }
    let blocks = volume_blocks(&supplementary).ok_or_else(|| {
        invalid("invalid block size or length in supplementary volume descriptor")
    })?;
    let end = u64::from(blocks) * u64::from(BLOCK_SIZE);
    if end > length {
        return Err(invalid(&format!(
            "supplementary volume descriptor ends at byte offset {end}, beyond the ISO file length {length}"
        )));
    }
    Ok(end)
}

struct Template {
    boot: BootSector,
    kernel: DirEntry,
    catalog_lba: u32,
    loader_lba: u32,
    load_size: u64,
    kernel_table: Option<usize>,
}

fn validate(file: &mut (impl Read + Seek)) -> Result<Template> {
    let length = file.seek(SeekFrom::End(0))?;
    let primary = descriptor(file, 16, 1)?;
    let disc_blocks = volume_blocks(&primary)
        .ok_or_else(|| invalid("invalid optical block size or disc length"))?;
    let disc_bytes = u64::from(disc_blocks) * u64::from(BLOCK_SIZE);
    if disc_bytes > length
        || disc_bytes <= VOLUME_BYTE_OFFSET
        || !length.is_multiple_of(u64::from(BLOCK_SIZE))
    {
        return Err(invalid("invalid optical block size or disc length").into());
    }
    let boot_record = descriptor(file, 17, 0)?;
    let id = b"EL TORITO SPECIFICATION";
    if boot_record[7..7 + id.len()] != id[..]
        || !boot_record[7 + id.len()..39]
            .iter()
            .all(|b| matches!(b, 0 | b' '))
    {
        return Err(invalid("missing El Torito boot record").into());
    }
    let supplementary_end = supplementary_volume_end(file, length)?;
    descriptor(file, 19, 255)?;
    let catalog_lba = u32::from_le_bytes(boot_record[71..75].try_into().unwrap());
    if catalog_lba >= disc_blocks {
        return Err(invalid("boot catalog lies outside the disc").into());
    }
    let catalog = block(file, catalog_lba)?;
    let (words, _) = catalog[..32].as_chunks::<2>();
    let checksum = words.iter().fold(0u16, |sum, &word| {
        sum.wrapping_add(u16::from_le_bytes(word))
    });
    if catalog[..2] != [1, 0]
        || catalog[30..32] != [0x55, 0xaa]
        || checksum != 0
        || catalog[32..34] != [0x88, 0]
    {
        return Err(invalid("invalid x86 no-emulation boot catalog entry").into());
    }
    let loader_lba = u32::from_le_bytes(catalog[40..44].try_into().unwrap());
    let load_size = u64::from(u16::from_le_bytes([catalog[38], catalog[39]])) * 512;
    let start = u64::from(loader_lba);
    let end = start + load_size.div_ceil(u64::from(BLOCK_SIZE));
    if load_size == 0 || end > u64::from(disc_blocks) {
        return Err(invalid("boot loader lies outside the disc").into());
    }
    if (start..end).contains(&u64::from(catalog_lba)) || (start < 20 && end > 16) {
        return Err(invalid("boot loader overlaps the boot catalog or a volume descriptor").into());
    }
    let loader = block(file, loader_lba)?;
    if loader.iter().all(|&byte| byte == 0) {
        return Err(invalid("boot loader is empty").into());
    }
    let mut image = RedSeaImage::mount(file, VOLUME_BYTE_OFFSET)?;
    let boot = *image.boot();
    let end_sector = boot.volume_end().unsigned_abs();
    if boot.drv_offset != 88 || end_sector > disc_bytes / u64::from(REDSEA_SECTOR_BYTES) {
        return Err(invalid("RedSea volume geometry does not fit the disc").into());
    }
    // ISOInit sets the device read limit from the supplementary descriptor.
    let volume_end = end_sector * u64::from(REDSEA_SECTOR_BYTES);
    if volume_end > supplementary_end {
        return Err(invalid(&format!(
            "RedSea volume ends at byte offset {volume_end}, beyond the supplementary volume descriptor end at byte offset {supplementary_end}"
        ))
        .into());
    }
    let kernel = image.stat("/0000Boot/0000Kernel.BIN.C")?;
    if kernel.attr.is_dir() || kernel.size <= 0 {
        return Err(invalid("missing boot kernel").into());
    }
    // Validate the live kernel's extent. Reading its last byte also checks for truncation.
    let size = kernel.size.unsigned_abs();
    image.read_file_range(&kernel, size - 1, 1)?;

    // BootDVD.HC puts the patched block, count and intra-block shift immediately
    // after this message. Reject a stale kernel pointer in the stock loader.
    let marker = b"TempleOS requires a 64-bit capable processor.\n\r\0";
    let kernel_table = loader
        .windows(marker.len())
        .position(|part| part == marker)
        .map(|pos| pos + marker.len());
    if let Some(pos) = kernel_table {
        let table = loader[pos..]
            .get(..8)
            .ok_or_else(|| invalid("short boot loader table"))?;
        let lba = u32::from_le_bytes(table[..4].try_into().unwrap());
        let count = u16::from_le_bytes([table[4], table[5]]);
        let shift = u16::from_le_bytes([table[6], table[7]]);
        if shift >= 4
            || u64::from(lba) * 4 + u64::from(shift) != kernel.clus.unsigned_abs()
            || u64::from(count) != size.div_ceil(u64::from(BLOCK_SIZE)) + u64::from(shift != 0)
        {
            return Err(invalid("boot loader no longer points to the live boot kernel").into());
        }
    }
    Ok(Template {
        boot,
        kernel,
        catalog_lba,
        loader_lba,
        load_size,
        kernel_table,
    })
}

pub(super) fn copy_template(source: &Path, destination: &mut File) -> Result<()> {
    write_template(source, destination, None)
}

pub(super) fn check(file: &mut File) -> Result<()> {
    validate(file).map(|_| ())
}

/// A native disc may have a valid catalog and kernel but an unfamiliar
/// loader. Only a recognized loader lets us check the link between them.
pub(crate) enum NativeBoot {
    Absent,
    UnknownLoader,
    Verified,
}

pub(crate) fn verify_native_boot_if_present(
    file: &mut (impl Read + Seek),
    selected_offset: u64,
) -> Result<NativeBoot> {
    if selected_offset != VOLUME_BYTE_OFFSET {
        return Ok(NativeBoot::Absent);
    }
    let boot = block(file, 17)?;
    let native_marker = b"TempleOS RedSea\0";
    let primary = block(file, 16)?;
    let supplementary = block(file, 18)?;
    // Native bootable distributions carry the marker in both descriptors;
    // Paladin data discs use it only in the supplementary descriptor and use
    // a private boot-system ID. Unrelated El Torito discs can embed a RedSea file.
    let native = &primary[314..330] == native_marker
        || (&supplementary[314..330] == native_marker
            && boot[7..39].starts_with(b"EL TORITO SPECIFICATION"));
    if !native {
        return Ok(NativeBoot::Absent);
    }
    let template = validate(file)?;
    Ok(if template.kernel_table.is_some() {
        NativeBoot::Verified
    } else {
        NativeBoot::UnknownLoader
    })
}

pub(super) fn copy_template_with_capacity(
    source: &Path,
    destination: &mut File,
    capacity_mib: u32,
) -> Result<()> {
    write_template(source, destination, Some(i64::from(capacity_mib) * 2048))
}

fn write_template(source: &Path, destination: &mut File, sectors: Option<i64>) -> Result<()> {
    if !source.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "select a TempleOS distribution ISO file",
        )
        .into());
    }
    let mut src = crate::open_image_for_stable_read(source)?;
    let before = src.metadata()?;
    let template = validate(&mut src)?;
    src.rewind()?;
    match sectors {
        Some(n) if n < template.boot.sects => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "requested capacity is too small for the source RedSea volume (minimum {} MiB)",
                    template.boot.sects.unsigned_abs().div_ceil(2048)
                ),
            )
            .into());
        }
        Some(n) if n > template.boot.sects => resize::write(&mut src, destination, &template, n)?,
        _ => copy_exact(&mut src, destination, before.len())?,
    }
    let after = src.metadata()?;
    if after.len() != before.len() || before.modified().ok() != after.modified().ok() {
        return Err(invalid("source changed while copying").into());
    }
    validate(destination).map(|_| ())
}

fn copy_exact(source: &mut File, destination: &mut File, length: u64) -> io::Result<()> {
    if io::copy(&mut source.take(length), destination)? != length {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "short ISO source",
        ));
    }
    Ok(())
}
