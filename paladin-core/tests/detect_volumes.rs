//! Discovery uses the physical position in the container for mounting, even
//! when the stored drive offset refers to a different medium.

use std::io::{self, Cursor, Read, Seek, SeekFrom};

use paladin_core::{
    RedSeaError, RedSeaFormatter, RedSeaImage, SECTOR_SIZE, detect_volumes, detect_volumes_while,
};

const SECTORS: usize = 12;
const ROOT: usize = 2 * SECTOR_SIZE;

fn volume(drv_offset: i64) -> Vec<u8> {
    let mut bytes = vec![0; SECTORS * SECTOR_SIZE];
    RedSeaFormatter::format(
        &mut Cursor::new(bytes.as_mut_slice()),
        i64::try_from(SECTORS).unwrap(),
        drv_offset,
        0,
    )
    .unwrap();
    bytes
}

fn offsets(bytes: &[u8]) -> Vec<u64> {
    detect_volumes(&mut Cursor::new(bytes))
        .unwrap()
        .iter()
        .map(|candidate| candidate.byte_offset)
        .collect()
}

#[test]
fn reports_all_physical_offsets_even_for_identical_volumes() {
    // The second boot is the last sector before a 1 MiB boundary. Its
    // root lies on the other side. Both copies have the same volume ID.
    let second = 1024 * 1024 - SECTOR_SIZE;
    let raw = volume(88);
    let mut image = raw.clone();
    image.resize(second, 0);
    image.extend(&raw);
    image.extend([0xa5; 17]);

    let mut source = Cursor::new(image.as_slice());
    source.set_position(731);
    let candidates = detect_volumes(&mut source).unwrap();
    assert_eq!(candidates.len(), 2);
    for (candidate, expected) in candidates.iter().zip([0, u64::try_from(second).unwrap()]) {
        assert_eq!(candidate.byte_offset, expected);
        assert_eq!(candidate.boot.drv_offset, 88);
        assert_eq!(candidate.boot.root_clus, 90);
        let mut mounted = RedSeaImage::mount(&mut source, candidate.byte_offset).unwrap();
        let root = mounted.root_dir().unwrap();
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, b"..");
        assert_eq!(root[0].clus, candidate.boot.root_clus);
    }
}

#[test]
fn ignores_misleading_boot_sectors_and_malformed_roots_then_continues() {
    let good = volume(0);
    let mut image = Vec::new();
    let mut append_invalid = |edit: fn(&mut [u8])| {
        let mut invalid = good.clone();
        edit(&mut invalid);
        image.extend(invalid);
    };

    append_invalid(|v| v[24..32].fill(0)); // root inside reserved sectors
    append_invalid(|v| v[ROOT + 2] = b'x'); // wrong root self-name
    append_invalid(|v| v[ROOT] = 0); // not a directory
    append_invalid(|v| v[ROOT + 1] |= 1); // DELETED
    append_invalid(|v| v[ROOT + 40..ROOT + 48].copy_from_slice(&3_i64.to_le_bytes()));
    // Root extent fits in the containing image, but crosses this volume's end.
    append_invalid(|v| v[ROOT + 48..ROOT + 56].copy_from_slice(&8192_i64.to_le_bytes()));

    let good_offset = u64::try_from(image.len()).unwrap();
    image.extend(good);
    assert_eq!(offsets(&image), [good_offset]);
}

#[test]
fn rejects_truncated_images_and_retains_manual_support_for_unaligned_volumes() {
    let good = volume(0);
    for len in [0, 3, SECTOR_SIZE - 1, good.len() - 1] {
        assert!(offsets(&good[..len]).is_empty(), "truncated to {len}");
    }

    let mut embedded = vec![0x81; 7];
    embedded.extend(good);
    assert!(offsets(&embedded).is_empty());
    let mut mounted = RedSeaImage::mount(Cursor::new(&embedded), 7).unwrap();
    let root = mounted.root_dir().unwrap();
    assert_eq!(root.len(), 1);
    assert_eq!(root[0].name, b"..");
    assert_eq!(root[0].clus, mounted.boot().root_clus);
}

/// A seekable image device can return short reads or fail even within its
/// reported length. A read error must reach the caller, not become "no match".
struct ShortReader<'a> {
    source: Cursor<&'a [u8]>,
    fail_at: u64,
}

impl Read for ShortReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let remaining = self.fail_at.saturating_sub(self.source.position());
        if remaining == 0 {
            return Err(io::Error::other("image read failed"));
        }
        let len = out
            .len()
            .min(139)
            .min(usize::try_from(remaining).unwrap_or(usize::MAX));
        self.source.read(&mut out[..len])
    }
}

impl Seek for ShortReader<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.source.seek(pos)
    }
}

#[test]
fn accepts_short_reads_and_propagates_io_errors() {
    let image = volume(88);
    let mut source = ShortReader {
        source: Cursor::new(&image),
        fail_at: u64::MAX,
    };
    let found = detect_volumes(&mut source).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].byte_offset, 0);

    source.fail_at = 3 * 512;
    assert!(matches!(
        detect_volumes(&mut source),
        Err(RedSeaError::Io(_))
    ));
}

#[test]
fn cancelled_scan_returns_an_interruption() {
    let image = volume(0);
    let mut source = Cursor::new(&image);
    let result = detect_volumes_while(&mut source, || false);
    assert!(matches!(
        result,
        Err(RedSeaError::Io(error)) if error.kind() == io::ErrorKind::Interrupted
    ));
}
