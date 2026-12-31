//! Stream a host file into a staged RedSea directory entry.

use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::Path;

use super::{RedSeaImage, Result, SECTOR_SIZE, validate_new_filename};
use crate::{compression, host::FileStamp, verify::space_usage};

const IMPORT_CHUNK_BYTES: usize = 64 * 1024;

fn open_regular_file(path: &Path) -> io::Result<File> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "select a regular host file");
    if !fs::metadata(path)?.is_file() {
        return Err(invalid());
    }
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid());
    }
    Ok(file)
}

impl<RW: Read + Write + Seek> RedSeaImage<RW> {
    /// Import a host file into a live parent and return its cluster after growth.
    /// With compression enabled, derive a native archive name from `name` and
    /// allocate space using the actual stored archive size. Ordinary files are
    /// streamed in sector-aligned chunks after checking their complete allocation.
    ///
    /// # Errors
    /// Rejects invalid or duplicate destination names, non-file inputs, changed
    /// sources and insufficient space. Propagates staging, compression and I/O
    /// errors. A source read or validation failure discards the staged operation.
    pub fn import_host_file_in(
        &mut self,
        parent: i64,
        name: &[u8],
        path: &Path,
        compress: bool,
    ) -> Result<i64> {
        let archive_name;
        let name = if compress {
            archive_name = compression::z_filename(name);
            archive_name.as_slice()
        } else {
            name
        };
        self.with_staged_growth(|img| {
            let (parent, slot) = img.prepare_import_slot(parent, name)?;
            let mut input = open_regular_file(path)?;
            let stamp = FileStamp::read(&input)?;
            if compress {
                let max = space_usage(img)?.largest_free_extent_bytes;
                let (mut archive, size) =
                    compression::compress_to_tempfile(&mut input, stamp.size, max)?;
                img.insert_from_reader(parent, slot, name, size, &mut archive)?;
            } else {
                img.insert_from_reader(parent, slot, name, stamp.size, &mut input)?;
            }
            if FileStamp::read(&open_regular_file(path)?)? != stamp {
                return Err(io::Error::other("host file changed during import").into());
            }
            Ok(parent)
        })
    }

    /// Stream one member within an existing staged folder import.
    pub(crate) fn add_reader_in_staged(
        &mut self,
        parent: i64,
        name: &[u8],
        source: &mut impl Read,
        size: u64,
    ) -> Result<i64> {
        let (parent, slot) = self.prepare_import_slot(parent, name)?;
        self.insert_from_reader(parent, slot, name, size, source)?;
        Ok(parent)
    }

    fn prepare_import_slot(&mut self, parent: i64, name: &[u8]) -> Result<(i64, usize)> {
        validate_new_filename(name)?;
        let slot = self.next_creation_slot(parent, name)?;
        let parent = if self.append_needs_growth(parent, slot)? {
            self.grow_dir(parent)?
        } else {
            parent
        };
        Ok((parent, slot))
    }

    fn insert_from_reader(
        &mut self,
        parent: i64,
        slot: usize,
        name: &[u8],
        size: u64,
        source: &mut impl Read,
    ) -> Result<()> {
        self.insert_file_with(parent, slot, name, size, |img, mut sector| {
            let capacity = usize::try_from(size)
                .unwrap_or(usize::MAX)
                .min(IMPORT_CHUNK_BYTES);
            let mut bytes = vec![0; capacity.next_multiple_of(SECTOR_SIZE).max(SECTOR_SIZE)];
            let mut remaining = size;
            loop {
                let len = usize::try_from(remaining)
                    .unwrap_or(usize::MAX)
                    .min(bytes.len());
                source.read_exact(&mut bytes[..len])?;
                let padded = len.next_multiple_of(SECTOR_SIZE).max(SECTOR_SIZE);
                bytes[len..padded].fill(0);
                img.write_sectors(sector, &bytes[..padded])?;
                remaining -= len as u64;
                if remaining == 0 {
                    return Ok(());
                }
                sector += i64::try_from(padded / SECTOR_SIZE).expect("bounded import chunk");
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RedSeaFormatter;
    use std::io::Cursor;

    #[derive(Default)]
    struct CountingInput {
        remaining: u64,
        consumed: u64,
        largest_request: usize,
    }

    impl Read for CountingInput {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            self.largest_request = self.largest_request.max(out.len());
            let count = usize::try_from(self.remaining)
                .unwrap_or(usize::MAX)
                .min(out.len());
            out[..count].fill(0xab);
            self.remaining -= count as u64;
            self.consumed += count as u64;
            Ok(count)
        }
    }

    #[test]
    fn invalid_and_duplicate_names_fail_before_opening_the_host_file() {
        let mut disk = Cursor::new(vec![0; 64 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut disk, 64, 0, 0).unwrap();
        let mut img = RedSeaImage::mount(&mut disk, 0).unwrap();
        let root = img.boot().root_clus;
        img.add_file(b"notes..Z", b"original").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        for (name, compress) in [(b"A+B".as_slice(), false), (b"notes", true)] {
            let error = img
                .import_host_file_in(root, name, &missing, compress)
                .unwrap_err();
            assert!(
                matches!(error, crate::RedSeaError::InvariantViolation { .. }),
                "{error}"
            );
        }
        assert_eq!(img.open("/notes..Z").unwrap(), b"original");
    }

    #[test]
    fn preflight_precedes_input_reads_and_success_uses_bounded_chunks() {
        let mut disk = Cursor::new(vec![0; 1024 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut disk, 1024, 0, 0).unwrap();
        let before = disk.get_ref().clone();
        let mut img = RedSeaImage::mount(&mut disk, 0).unwrap();
        let root = img.boot().root_clus;
        let size = 2 * IMPORT_CHUNK_BYTES as u64 + 17;
        let mut input = CountingInput {
            remaining: size - 1,
            ..Default::default()
        };
        let oversized = img
            .insert_from_reader(root, 2, b"large", 1 << 34, &mut input)
            .unwrap_err();
        assert!(oversized.to_string().contains("volume full"), "{oversized}");
        assert_eq!(input.largest_request, 0);
        img.with_staged_growth(|staged| {
            staged.insert_from_reader(root, 2, b"file", size, &mut input)
        })
        .unwrap_err();
        assert_eq!(disk.get_ref(), &before);

        let mut img = RedSeaImage::mount(&mut disk, 0).unwrap();
        input.remaining = size;
        input.consumed = 0;
        img.with_staged_growth(|staged| {
            staged.insert_from_reader(root, 2, b"file", size, &mut input)
        })
        .unwrap();
        assert_eq!(input.consumed, size);
        assert_eq!(input.largest_request, IMPORT_CHUNK_BYTES);
        assert_eq!(
            img.open("/file").unwrap(),
            vec![0xab; usize::try_from(size).unwrap()]
        );
        let entry = img.stat("/file").unwrap();
        let last = img
            .read_sectors(
                entry.clus + i64::try_from(size / SECTOR_SIZE as u64).unwrap(),
                1,
            )
            .unwrap();
        assert!(last[17..].iter().all(|&b| b == 0));
    }
}
