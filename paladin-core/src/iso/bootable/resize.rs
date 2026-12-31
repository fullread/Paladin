//! Grow a native optical volume while retaining the mapping of its allocation bits.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

use super::{BLOCK_SIZE, Template, VOLUME_BYTE_OFFSET, block, copy_exact, invalid};
use crate::dir::CLUS_OFFSET;
use crate::{BootSector, DIR_ENTRY_SIZE, DirEntry, Result, SECTOR_SIZE};

const SECTOR: u64 = 512;
const BITS_PER_BITMAP_SECTOR: i64 = 4096;

// All callers supply validated absolute clusters from a volume limited to 4095 MiB.
fn offset(cluster: i64) -> u64 {
    cluster.unsigned_abs() * SECTOR
}

fn write_at(out: &mut File, position: u64, bytes: &[u8]) -> io::Result<()> {
    out.seek(SeekFrom::Start(position))?;
    out.write_all(bytes)
}

fn require_zeroes(source: &mut File, start: u64, length: u64, reason: &str) -> io::Result<()> {
    source.seek(SeekFrom::Start(start))?;
    let mut buf = [0; 8192];
    let mut remaining = source.take(length);
    while remaining.limit() > 0 {
        let n = remaining.read(&mut buf)?;
        if n == 0 || buf[..n].iter().any(|&b| b != 0) {
            return Err(invalid(reason));
        }
    }
    Ok(())
}

fn check_optical_layout(source: &mut File, template: &Template) -> io::Result<()> {
    // A hybrid MBR, a supplementary disc filesystem or an extra boot entry can
    // carry independent sector references that the RedSea relocation cannot update.
    require_zeroes(
        source,
        0,
        16 * u64::from(BLOCK_SIZE),
        "resizing requires a native TempleOS system area",
    )?;
    if template.catalog_lba != 20
        || template.loader_lba != 21
        || template.load_size > u64::from(BLOCK_SIZE)
        || block(source, 20)?[64..].iter().any(|&b| b != 0)
    {
        return Err(invalid(
            "resizing requires the native single-boot disc layout",
        ));
    }
    for lba in [16, 18] {
        let bytes = block(source, lba)?;
        if bytes[132..152]
            .iter()
            .chain(&bytes[160..186])
            .any(|&b| b != 0)
            || bytes[152..156].iter().ne(bytes[156..160].iter().rev())
        {
            return Err(invalid(
                "cannot resize a disc containing additional optical filesystem metadata",
            ));
        }
    }
    let end = offset(template.boot.volume_end());
    let tail_len = source
        .metadata()?
        .len()
        .checked_sub(end)
        .ok_or_else(|| invalid("volume truncated while resizing"))?;
    require_zeroes(
        source,
        end,
        tail_len,
        "cannot resize a disc with data following its RedSea volume",
    )
}

/// Read only the meaningful bits. Any padding bits in the last byte become free,
/// and the rest of the larger bitmap starts out zero in the new file.
fn allocation_bitmap(source: &mut File, boot: BootSector) -> io::Result<Vec<u8>> {
    let bits = usize::try_from(boot.sects - boot.bitmap_sects)
        .map_err(|_| invalid("invalid bitmap size"))?;
    let mut bitmap = vec![0u8; bits.div_ceil(8)];
    source.seek(SeekFrom::Start(VOLUME_BYTE_OFFSET + SECTOR))?;
    source.read_exact(&mut bitmap)?;
    if bits % 8 != 0 {
        *bitmap.last_mut().unwrap() &= (1 << (bits % 8)) - 1;
    }
    if bitmap[0] & 1 == 0 {
        return Err(invalid("the last RedSea bitmap sector is marked free"));
    }
    Ok(bitmap)
}

/// Consume the original allocation bits as each live extent is visited. A
/// repeated directory (including a cycle) or file/directory overlap is rejected
/// before bytes at the overlapping sector can be interpreted a second time.
fn claim(bitmap: &mut [u8], boot: BootSector, start: i64, sectors: i64) -> io::Result<()> {
    if start < boot.data_area() || start > boot.volume_end() || sectors > boot.volume_end() - start
    {
        return Err(invalid("live RedSea extent lies outside the data area"));
    }
    let first = start - (boot.data_area() - 1);
    for i in first..first + sectors {
        let bit = usize::try_from(i).map_err(|_| invalid("invalid allocation bit"))?;
        let mask = 1 << (bit % 8);
        if bitmap[bit / 8] & mask == 0 {
            return Err(invalid(
                "overlapping live RedSea extents or a live extent marked free",
            ));
        }
        bitmap[bit / 8] &= !mask;
    }
    Ok(())
}

fn sector_count(size: i64) -> io::Result<i64> {
    if size < 0 {
        return Err(invalid("negative size in a live RedSea record"));
    }
    // Avoid rounding up a possibly untrusted i64::MAX before division.
    Ok(size / 512 + i64::from(size % 512 != 0))
}

fn relocate_directories(
    source: &mut File,
    out: &mut File,
    boot: BootSector,
    delta: i64,
    mut unvisited: Vec<u8>,
) -> Result<()> {
    let mut dirs = vec![boot.root_clus];
    claim(&mut unvisited, boot, boot.root_clus, 1)?;
    while let Some(dir) = dirs.pop() {
        source.seek(SeekFrom::Start(offset(dir)))?;
        let mut buf = [0; SECTOR_SIZE];
        source.read_exact(&mut buf)?;
        let own = DirEntry::parse(&buf)?;
        if own.name.is_empty() || !own.attr.is_dir() || own.attr.is_deleted() || own.clus != dir {
            return Err(invalid("invalid RedSea directory self record").into());
        }
        let count = sector_count(own.size)?.max(1);
        claim(&mut unvisited, boot, dir + 1, count - 1)?;
        // Slot zero is always structural. Use its own size (native parent
        // entries can carry an old size) and stop at the first native terminator.
        let mut remaining = own.size.max(64);
        for i in 0..count {
            if i != 0 {
                source.read_exact(&mut buf)?;
            }
            let limit = usize::try_from(remaining.min(512)).expect("at most one sector");
            let mut finished = false;
            let (slots, _) = buf[..limit].as_chunks_mut::<DIR_ENTRY_SIZE>();
            for (j, slot) in slots.iter_mut().enumerate() {
                if DirEntry::is_terminator(slot) {
                    finished = true;
                    break;
                }
                let entry = DirEntry::parse(slot)?;
                let structural =
                    (i == 0 && j == 0) || matches!(entry.name.as_slice(), b"." | b"..");
                if !structural && !entry.attr.is_deleted() {
                    if entry.attr.is_dir() {
                        claim(&mut unvisited, boot, entry.clus, 1)?;
                        dirs.push(entry.clus);
                    } else {
                        let sectors = sector_count(entry.size)?;
                        // Native empty files can use -1 (whole-file writes) or 0
                        // (stream creation). Paladin reserves one sector for each.
                        if sectors > 0 || !matches!(entry.clus, -1 | 0) {
                            claim(&mut unvisited, boot, entry.clus, sectors.max(1))?;
                        }
                    }
                }
                // A deleted entry or a stale native ".." may refer to freed
                // storage. Rebase that location too, without traversing it.
                if (boot.data_area()..boot.volume_end()).contains(&entry.clus) {
                    slot[CLUS_OFFSET..CLUS_OFFSET + 8]
                        .copy_from_slice(&(entry.clus + delta).to_le_bytes());
                }
            }
            if delta != 0 {
                write_at(out, offset(dir + i + delta), &buf)?;
            }
            if finished {
                break;
            }
            remaining -= i64::try_from(limit).unwrap();
        }
    }
    Ok(())
}

fn both_endian(n: u32) -> [u8; 8] {
    let mut bytes = [0; 8];
    bytes[..4].copy_from_slice(&n.to_le_bytes());
    bytes[4..].copy_from_slice(&n.to_be_bytes());
    bytes
}

fn update_geometry(
    out: &mut File,
    template: &Template,
    sectors: i64,
    delta: i64,
) -> io::Result<()> {
    let root = template.boot.root_clus + delta;
    let bitmap_sectors = template.boot.bitmap_sects + delta;
    write_at(out, VOLUME_BYTE_OFFSET + 16, &sectors.to_le_bytes())?;
    write_at(out, VOLUME_BYTE_OFFSET + 24, &root.to_le_bytes())?;
    write_at(out, VOLUME_BYTE_OFFSET + 32, &bitmap_sectors.to_le_bytes())?;
    let length = VOLUME_BYTE_OFFSET + offset(sectors);
    let disc_blocks =
        u32::try_from(length / u64::from(BLOCK_SIZE)).map_err(|_| invalid("disc too large"))?;
    let root = u32::try_from(root).map_err(|_| invalid("root cluster too large"))?;
    for lba in [16u64, 18] {
        let base = lba * u64::from(BLOCK_SIZE);
        write_at(out, base + 80, &both_endian(disc_blocks))?;
        // DskISORedSea.HC stores the root cluster at the start of the native
        // CISOPriDesc.root_dir_record, four bytes before ECMA-119's record.
        write_at(out, base + 152, &both_endian(root))?;
    }
    if delta != 0 {
        let position = template
            .kernel_table
            .ok_or_else(|| invalid("cannot relocate the kernel for an unrecognized boot loader"))?;
        let cluster = template.kernel.clus.unsigned_abs() + delta.unsigned_abs();
        let shift = u16::try_from(cluster % 4).unwrap();
        let lba = u32::try_from(cluster / 4).map_err(|_| invalid("kernel LBA too large"))?;
        let count = template
            .kernel
            .size
            .unsigned_abs()
            .div_ceil(u64::from(BLOCK_SIZE))
            + u64::from(shift != 0);
        let count =
            u16::try_from(count).map_err(|_| invalid("kernel too large for native boot loader"))?;
        let mut table = [0; 8];
        table[..4].copy_from_slice(&lba.to_le_bytes());
        table[4..6].copy_from_slice(&count.to_le_bytes());
        table[6..].copy_from_slice(&shift.to_le_bytes());
        write_at(
            out,
            u64::from(template.loader_lba) * u64::from(BLOCK_SIZE) + position as u64,
            &table,
        )?;
    }
    Ok(())
}

pub(super) fn write(
    source: &mut File,
    out: &mut File,
    template: &Template,
    sectors: i64,
) -> Result<()> {
    check_optical_layout(source, template)?;
    let boot = template.boot;
    let bitmap_sectors = (sectors + BITS_PER_BITMAP_SECTOR - 1) / BITS_PER_BITMAP_SECTOR;
    let delta = (bitmap_sectors - boot.bitmap_sects).max(0);
    let bitmap = allocation_bitmap(source, boot)?;
    out.set_len(VOLUME_BYTE_OFFSET + offset(sectors))?;
    source.rewind()?;
    out.rewind()?;
    copy_exact(source, out, VOLUME_BYTE_OFFSET + SECTOR)?;
    out.write_all(&bitmap)?;

    // Shifting every original data sector by exactly the bitmap growth
    // preserves its bit index relative to the new bitmap origin.
    source.seek(SeekFrom::Start(offset(boot.data_area())))?;
    out.seek(SeekFrom::Start(offset(boot.data_area() + delta)))?;
    copy_exact(source, out, offset(boot.volume_end() - boot.data_area()))?;
    relocate_directories(source, out, boot, delta, bitmap)?;
    update_geometry(out, template, sectors, delta)?;
    Ok(())
}
