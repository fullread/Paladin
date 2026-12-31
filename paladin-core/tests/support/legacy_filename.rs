use std::io::{Read, Seek, Write};

use paladin_core::{DIR_ENTRY_SIZE, DirEntry, RedSeaImage};

/// Change the name bytes of an existing test record to simulate an older
/// image. All fixture records touched here fit in their first directory sector.
pub fn patch(
    image: &mut RedSeaImage<impl Read + Write + Seek>,
    directory: i64,
    from: &[u8],
    to: &[u8],
) {
    assert_eq!(from.len(), to.len());
    let mut sector = image.read_sectors(directory, 1).unwrap();
    let (slots, _) = sector.as_chunks_mut::<DIR_ENTRY_SIZE>();
    let slot = slots
        .iter_mut()
        .find(|slot| DirEntry::parse(slot.as_slice()).unwrap().name == from)
        .expect("fixture record to patch");
    slot[2..2 + to.len()].copy_from_slice(to);
    image.write_sectors(directory, &sector).unwrap();
}
