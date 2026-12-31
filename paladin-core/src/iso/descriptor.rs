//! ISO 9660 directory and volume descriptors surrounding the writable RedSea extent.

use std::io::{self, Seek, SeekFrom, Write};

use super::{BLOCK_SIZE, VOLUME_LBA};

pub(super) type Block = [u8; BLOCK_SIZE as usize];

// ISO 9660 records store selected numbers twice, little-endian then big-endian.
fn both_u16(field: &mut [u8], value: u16) {
    field[..2].copy_from_slice(&value.to_le_bytes());
    field[2..].copy_from_slice(&value.to_be_bytes());
}

fn both_u32(field: &mut [u8], value: u32) {
    field[..4].copy_from_slice(&value.to_le_bytes());
    field[4..].copy_from_slice(&value.to_be_bytes());
}

pub(super) fn descriptor_header(kind: u8) -> Block {
    let mut block = [0; BLOCK_SIZE as usize];
    block[0] = kind;
    block[1..6].copy_from_slice(b"CD001");
    block[6] = 1;
    block
}

pub(super) fn directory_record(
    dst: &mut [u8],
    id: &[u8],
    lba: u32,
    length: u32,
    flags: u8,
) -> usize {
    let size = (33 + id.len()).next_multiple_of(2);
    dst[0] = u8::try_from(size).expect("ISO name was limited to 128 bytes");
    both_u32(&mut dst[2..10], lba);
    both_u32(&mut dst[10..18], length);
    // Bytes 18..25 are zero for an unspecified recording time.
    dst[25] = flags;
    both_u16(&mut dst[28..32], 1); // Volume sequence number.
    dst[32] = u8::try_from(id.len()).expect("ISO name was limited to 128 bytes");
    dst[33..33 + id.len()].copy_from_slice(id);
    size
}

pub(super) fn volume_descriptor(
    volume_id: &[u8],
    disc_blocks: u32,
    path_table_size: u32,
    path_tables: [u32; 2],
    root_lba: u32,
    root_size: u32,
) -> Block {
    let mut primary = descriptor_header(1);
    primary[8..72].fill(b' '); // System and volume identifiers.
    primary[8..15].copy_from_slice(b"PALADIN");
    primary[40..40 + volume_id.len()].copy_from_slice(volume_id);
    both_u32(&mut primary[80..88], disc_blocks);
    both_u16(&mut primary[120..124], 1); // Single volume in the set.
    both_u16(&mut primary[124..128], 1);
    both_u16(
        &mut primary[128..132],
        u16::try_from(BLOCK_SIZE).expect("2048 fits"),
    );
    both_u32(&mut primary[132..140], path_table_size);
    primary[140..144].copy_from_slice(&path_tables[0].to_le_bytes());
    primary[148..152].copy_from_slice(&path_tables[1].to_be_bytes());
    directory_record(&mut primary[156..190], &[0], root_lba, root_size, 2);
    primary[190..813].fill(b' '); // Text fields use space padding.
    primary[574..581].copy_from_slice(b"PALADIN"); // Application identifier.
    let (dates, _) = primary[813..881].as_chunks_mut::<17>();
    for date in dates {
        date[..16].fill(b'0'); // Unspecified, with a zero time-zone byte.
    }
    primary[881] = 1; // File structure version.
    primary
}

/// Write the optical filesystem metadata to a newly sized, zero-filled image.
/// The root file refers directly to the RedSea extent so later filesystem edits
/// remain visible when the image is extracted with an ordinary ISO reader.
pub(super) fn write_iso_structure(
    output: &mut (impl Write + Seek),
    volume_bytes: u32,
) -> io::Result<()> {
    let root_lba = VOLUME_LBA + volume_bytes / BLOCK_SIZE;
    let mut root = [0; BLOCK_SIZE as usize];
    let dot = directory_record(&mut root, &[0], root_lba, BLOCK_SIZE, 2);
    let parent = directory_record(&mut root[dot..], &[1], root_lba, BLOCK_SIZE, 2);
    directory_record(
        &mut root[dot + parent..],
        b"REDSEA.IMG;1",
        VOLUME_LBA,
        volume_bytes,
        0,
    );
    let primary = volume_descriptor(
        b"REDSEA",
        root_lba + 3,
        10,
        [root_lba + 1, root_lba + 2],
        root_lba,
        BLOCK_SIZE,
    );

    // ISOInit counts boot records to locate RedSea at 512-byte sector 88.
    // The data disc uses a private boot-system identifier and no boot code.
    let mut boot_record = descriptor_header(0);
    boot_record[7..22].copy_from_slice(b"TEMPLEOS REDSEA");
    let mut supplementary = primary;
    supplementary[0] = 2;
    // TempleOS CISOPriDesc has four fewer bytes before its root directory
    // record than ECMA-119. Its publisher marker therefore starts at 314.
    supplementary[314..330].copy_from_slice(b"TempleOS RedSea\0");
    let terminator = descriptor_header(255);

    output.seek(SeekFrom::Start(16 * u64::from(BLOCK_SIZE)))?;
    for descriptor in [&primary, &boot_record, &supplementary, &terminator] {
        output.write_all(descriptor)?;
    }

    output.seek(SeekFrom::Start(u64::from(root_lba) * u64::from(BLOCK_SIZE)))?;
    output.write_all(&root)?;
    let mut path_table = [0; BLOCK_SIZE as usize];
    path_table[0] = 1; // Root identifier is one zero byte at offset 8.
    path_table[2..6].copy_from_slice(&root_lba.to_le_bytes());
    path_table[6..8].copy_from_slice(&1u16.to_le_bytes());
    output.write_all(&path_table)?;
    path_table[2..6].copy_from_slice(&root_lba.to_be_bytes());
    path_table[6..8].copy_from_slice(&1u16.to_be_bytes());
    output.write_all(&path_table)
}
