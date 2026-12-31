//! Ordered sector writes for a multi-step filesystem operation. Preimages
//! preserve the original bytes of touched sectors on a recoverable failure.

use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Bound::{Excluded, Unbounded};

use super::{READ_CHUNK, RedSeaImage, Result, SECTOR_SIZE};

const JOURNAL_MEMORY_LIMIT: usize = 1024 * 1024;

struct SectorWrite {
    offset: u64,
    // The journal stores the displaced bytes immediately before their replacement.
    journal: u64,
    before: usize,
    after: usize,
}

#[derive(Clone, Copy)]
struct StagedSpan {
    start: u64,
    journal: u64,
}

#[derive(Clone, Copy)]
struct StagedLength {
    original: u64,
    current: u64,
}

#[derive(Debug, thiserror::Error)]
enum CommitError {
    #[error(transparent)]
    Write(io::Error),
    #[error(
        "staged commit failed ({commit}) and rollback also failed ({rollback}). Further writes disabled. Remount and inspect the image."
    )]
    Rollback {
        commit: io::Error,
        rollback: io::Error,
    },
}

pub(crate) struct SectorOverlay<'a, RW> {
    base: &'a mut RW,
    origin: u64,
    position: u64,
    // Directory growth may extend a short backing. Recursive copy needs an exact
    // rollback of the entire source, including its physical length.
    length: Option<StagedLength>,
    journal: tempfile::SpooledTempFile,
    writes: Vec<SectorWrite>,
    // Disjoint spans of the latest staged bytes, keyed by their exclusive image end.
    latest: BTreeMap<u64, StagedSpan>,
}

impl<RW: Read + Write + Seek> RedSeaImage<RW> {
    /// Run the operation on an isolated mount. In particular, root relocation
    /// must update only the staged mount's boot cache until commit succeeds.
    pub(crate) fn with_staged_writes<T>(
        &mut self,
        operation: impl FnOnce(&mut RedSeaImage<SectorOverlay<'_, RW>>) -> Result<T>,
    ) -> Result<T> {
        self.stage(None, operation)
    }

    /// Stage an operation that may extend a backing store of known length.
    pub(crate) fn with_staged_growth<T>(
        &mut self,
        operation: impl FnOnce(&mut RedSeaImage<SectorOverlay<'_, RW>>) -> Result<T>,
    ) -> Result<T> {
        // A device without a measurable end can still use fully backed writes.
        let length = self
            .source
            .seek(SeekFrom::End(0))
            .ok()
            .map(|end| StagedLength {
                original: end,
                current: end,
            });
        self.stage(length, operation)
    }

    fn stage<T>(
        &mut self,
        length: Option<StagedLength>,
        operation: impl FnOnce(&mut RedSeaImage<SectorOverlay<'_, RW>>) -> Result<T>,
    ) -> Result<T> {
        self.ensure_writable()?;
        let mut staged = RedSeaImage {
            boot: self.boot,
            volume_byte_offset: self.volume_byte_offset,
            writes_blocked: false,
            revision: 0,
            source: SectorOverlay {
                base: &mut self.source,
                origin: self.volume_byte_offset,
                position: self.volume_byte_offset,
                length,
                journal: tempfile::spooled_tempfile(JOURNAL_MEMORY_LIMIT),
                writes: Vec::new(),
                latest: BTreeMap::new(),
            },
        };
        let result = operation(&mut staged)?;
        if !staged.source.writes.is_empty() {
            self.revision = self.revision.wrapping_add(1);
        }
        match staged.source.commit() {
            Ok(()) => {
                self.boot = staged.boot;
                Ok(result)
            }
            Err(CommitError::Write(error)) => Err(error.into()),
            Err(error @ CommitError::Rollback { .. }) => {
                self.writes_blocked = true;
                Err(io::Error::other(error).into())
            }
        }
    }
}

impl<RW: Read + Seek> SectorOverlay<'_, RW> {
    fn original_bytes(&self, requested: usize) -> usize {
        self.length.map_or(requested, |length| {
            usize::try_from(length.original.saturating_sub(self.position))
                .unwrap_or(usize::MAX)
                .min(requested)
        })
    }

    fn range_end(&self, len: usize) -> io::Result<u64> {
        let len = u64::try_from(len).map_err(|_| io::ErrorKind::InvalidInput)?;
        let sector = SECTOR_SIZE as u64;
        if !self
            .position
            .checked_sub(self.origin)
            .is_some_and(|p| p.is_multiple_of(sector))
            || !len.is_multiple_of(sector)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unaligned staged sector access",
            ));
        }
        self.position
            .checked_add(len)
            .ok_or(io::ErrorKind::InvalidInput.into())
    }

    fn read_at_position(&mut self, out: &mut [u8], end: u64) -> io::Result<()> {
        let original = self.original_bytes(out.len());
        if original > 0 {
            self.base.seek(SeekFrom::Start(self.position))?;
            self.base.read_exact(&mut out[..original])?;
        }
        // A seek followed by a write can create a zero-filled gap inside
        // the staged length. Previously written sectors below override it.
        out[original..].fill(0);
        for (&span_end, span) in self.latest.range((Excluded(self.position), Unbounded)) {
            if span.start >= end {
                break;
            }
            let start = self.position.max(span.start);
            let dest = usize::try_from(start - self.position).expect("offset within output slice");
            let len = usize::try_from(span_end.min(end) - start).expect("span within output slice");
            self.journal
                .seek(SeekFrom::Start(span.journal + (start - span.start)))?;
            self.journal.read_exact(&mut out[dest..dest + len])?;
        }
        Ok(())
    }

    /// Install the new span, preserving visible prefixes and suffixes of older writes.
    fn index_write(&mut self, start: u64, end: u64, journal: u64) {
        while let Some((&old_end, &span)) = self.latest.range((Excluded(start), Unbounded)).next() {
            if span.start >= end {
                break;
            }
            self.latest.remove(&old_end);
            if span.start < start {
                self.latest.insert(start, span);
            }
            if old_end > end {
                self.latest.insert(
                    old_end,
                    StagedSpan {
                        start: end,
                        journal: span.journal + (end - span.start),
                    },
                );
                break;
            }
        }
        self.latest.insert(end, StagedSpan { start, journal });
    }
}

impl<RW: Read + Seek> Read for SectorOverlay<'_, RW> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let end = self.range_end(out.len())?;
        if self.length.is_some_and(|length| end > length.current) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.read_at_position(out, end)?;
        self.position = end;
        Ok(out.len())
    }
}

impl<RW: Read + Seek> Write for SectorOverlay<'_, RW> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        self.range_end(data.len())?;
        // write_all repeats for larger callers. Bound preimage and replay buffers
        // regardless of how much data one writer supplies.
        let data = &data[..data.len().min(READ_CHUNK)];
        let end = self.position + data.len() as u64;
        // Only bytes present on entry require restoration. A generic
        // Write + Seek sink can restore them but cannot truncate a tail.
        let mut before = vec![0; self.original_bytes(data.len())];
        let before_end = self.position + before.len() as u64;
        self.read_at_position(&mut before, before_end)?;
        let journal = self.journal.seek(SeekFrom::End(0))?;
        self.journal.write_all(&before)?;
        self.journal.write_all(data)?;
        self.writes.push(SectorWrite {
            offset: self.position,
            journal,
            before: before.len(),
            after: data.len(),
        });
        self.index_write(self.position, end, journal + before.len() as u64);
        if let Some(length) = &mut self.length {
            length.current = length.current.max(end);
        }
        self.position = end;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<RW: Seek> Seek for SectorOverlay<'_, RW> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.position = match pos {
            SeekFrom::Start(p) => p,
            SeekFrom::Current(delta) => self
                .position
                .checked_add_signed(delta)
                .ok_or(io::ErrorKind::InvalidInput)?,
            SeekFrom::End(delta) => match self.length {
                Some(length) => length
                    .current
                    .checked_add_signed(delta)
                    .ok_or(io::ErrorKind::InvalidInput)?,
                None => self.base.seek(SeekFrom::End(delta))?,
            },
        };
        Ok(self.position)
    }
}

impl<RW: Write + Seek> SectorOverlay<'_, RW> {
    fn commit(&mut self) -> std::result::Result<(), CommitError> {
        self.journal.flush().map_err(CommitError::Write)?;
        let max_write = self
            .writes
            .iter()
            .map(|record| record.after)
            .max()
            .unwrap_or(0);
        let mut buffer = vec![0; max_write];
        let mut attempted = 0;
        let result = self
            .writes
            .iter()
            .try_for_each(|record| {
                let data = &mut buffer[..record.after];
                self.journal
                    .seek(SeekFrom::Start(record.journal + record.before as u64))?;
                self.journal.read_exact(data)?;
                self.base.seek(SeekFrom::Start(record.offset))?;
                // write_all may fail after a short write, so include this record.
                attempted += 1;
                self.base.write_all(data)
            })
            .and_then(|()| self.base.flush());
        let Err(error) = result else { return Ok(()) };

        let mut undo_error = None;
        for record in self.writes[..attempted].iter().rev() {
            if record.before == 0 {
                continue;
            }
            let restored = (|| {
                let data = &mut buffer[..record.before];
                self.journal.seek(SeekFrom::Start(record.journal))?;
                self.journal.read_exact(data)?;
                self.base.seek(SeekFrom::Start(record.offset))?;
                self.base.write_all(data)
            })();
            if let Err(e) = restored {
                undo_error.get_or_insert(e);
            }
        }
        if let Err(e) = self.base.flush() {
            undo_error.get_or_insert(e);
        }
        if let Some(rollback) = undo_error {
            return Err(CommitError::Rollback {
                commit: error,
                rollback,
            });
        }
        Err(CommitError::Write(error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct FaultyImage {
        bytes: Cursor<Vec<u8>>,
        remaining: Option<usize>,
        persistent: bool,
    }

    impl Read for FaultyImage {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            self.bytes.read(out)
        }
    }

    impl Seek for FaultyImage {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.bytes.seek(pos)
        }
    }

    impl Write for FaultyImage {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            match self.remaining {
                None => self.bytes.write(data),
                Some(0) => {
                    if !self.persistent {
                        self.remaining = None;
                    }
                    Err(io::Error::other("injected I/O failure"))
                }
                Some(n) => {
                    let written = self.bytes.write(&data[..data.len().min(n)])?;
                    self.remaining = Some(n - written);
                    Ok(written)
                }
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn extension_rollback_restores_the_original_prefix_including_partial_sectors() {
        let origin = 17;
        let original = vec![0x79; origin + SECTOR_SIZE + 23];
        let end = original.len() as u64;
        let mut backend = FaultyImage {
            bytes: Cursor::new(original.clone()),
            remaining: Some(2 * SECTOR_SIZE + 10),
            persistent: false,
        };
        let mut overlay = SectorOverlay {
            base: &mut backend,
            origin: origin as u64,
            position: origin as u64,
            length: Some(StagedLength {
                original: end,
                current: end,
            }),
            journal: tempfile::spooled_tempfile(JOURNAL_MEMORY_LIMIT),
            latest: BTreeMap::new(),
            writes: Vec::new(),
        };
        let partly_backed = (origin + SECTOR_SIZE) as u64;
        let tail = (origin + 3 * SECTOR_SIZE) as u64;
        overlay.seek(SeekFrom::Start(tail)).unwrap();
        let mut sector = [0; SECTOR_SIZE];
        assert_eq!(
            overlay.read_exact(&mut sector).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        overlay.write_all(&[0x51; SECTOR_SIZE]).unwrap();
        let sector_len = i64::try_from(SECTOR_SIZE).unwrap();
        assert_eq!(overlay.seek(SeekFrom::End(-sector_len)).unwrap(), tail);
        overlay.read_exact(&mut sector).unwrap();
        assert_eq!(sector, [0x51; SECTOR_SIZE]);
        overlay.seek(SeekFrom::Start(partly_backed)).unwrap();
        overlay.read_exact(&mut sector).unwrap();
        assert_eq!(&sector[..23], &[0x79; 23]);
        assert!(sector[23..].iter().all(|&b| b == 0));
        for byte in [0xa8, 0xbc] {
            overlay.seek(SeekFrom::Start(partly_backed)).unwrap();
            overlay.write_all(&[byte; SECTOR_SIZE]).unwrap();
        }
        assert_eq!(overlay.base.bytes.get_ref(), &original);
        assert_eq!(
            overlay.commit().unwrap_err().to_string(),
            "injected I/O failure"
        );
        assert_eq!(&backend.bytes.get_ref()[..original.len()], &original);
        assert!(backend.bytes.get_ref().len() > original.len());
    }

    #[test]
    fn failed_creation_commit_on_short_backing_restores_root_and_allows_retry() {
        let mut formatted = Cursor::new(Vec::new());
        crate::RedSeaFormatter::format(&mut formatted, 64, 0, 0).unwrap();
        let old_root = {
            let mut image = RedSeaImage::mount(&mut formatted, 0).unwrap();
            image.mkdir(b"child").unwrap();
            for name in [b"a", b"b", b"c", b"d"] {
                image.add_file(name, b"existing").unwrap();
            }
            image.boot().root_clus
        };
        let original = formatted.into_inner();
        for n in 0..32 {
            let mut backend = FaultyImage {
                bytes: Cursor::new(original.clone()),
                remaining: Some(n * SECTOR_SIZE + 37),
                persistent: false,
            };
            let mut image = RedSeaImage::mount(&mut backend, 0).unwrap();
            if image.add_file(b"added", b"data").is_ok() {
                assert_ne!(image.boot().root_clus, old_root);
                return;
            }
            assert_eq!(image.boot().root_clus, old_root);
            assert_eq!(&image.source.bytes.get_ref()[..original.len()], &original);
            image
                .add_file(b"added", b"data")
                .expect("retry after rollback");
            assert_eq!(image.open("/added").unwrap(), b"data");
        }
        panic!("creation never completed");
    }

    #[test]
    fn staged_commit_undo_includes_partial_and_overlapping_writes() {
        // Align relative to the volume, not to the containing host file.
        let origin = 17;
        let original = vec![0x79; origin + 3 * SECTOR_SIZE + 23];
        for persistent in [false, true] {
            let mut backend = FaultyImage {
                bytes: Cursor::new(original.clone()),
                // Fail ten bytes into a rewrite of the second sector.
                remaining: Some(2 * SECTOR_SIZE + 10),
                persistent,
            };
            let mut overlay = SectorOverlay {
                base: &mut backend,
                origin: origin as u64,
                position: origin as u64,
                length: None,
                journal: tempfile::spooled_tempfile(JOURNAL_MEMORY_LIMIT),
                latest: BTreeMap::new(),
                writes: Vec::new(),
            };
            overlay.write_all(&[0x31; 2 * SECTOR_SIZE]).unwrap();
            overlay
                .seek(SeekFrom::Start((origin + SECTOR_SIZE) as u64))
                .unwrap();
            overlay.write_all(&[0x42; SECTOR_SIZE]).unwrap();
            let mut actual = vec![0; 3 * SECTOR_SIZE];
            overlay.seek(SeekFrom::Start(origin as u64)).unwrap();
            overlay.read_exact(&mut actual).unwrap();
            assert_eq!(&actual[..SECTOR_SIZE], &[0x31; SECTOR_SIZE]);
            assert_eq!(&actual[SECTOR_SIZE..2 * SECTOR_SIZE], &[0x42; SECTOR_SIZE]);
            assert_eq!(&actual[2 * SECTOR_SIZE..], &[0x79; SECTOR_SIZE]);
            assert_eq!(overlay.base.bytes.get_ref(), &original);

            let error = overlay.commit().unwrap_err();
            if persistent {
                assert!(error.to_string().contains("rollback also failed"));
            } else {
                assert_eq!(error.to_string(), "injected I/O failure");
                assert_eq!(backend.bytes.get_ref(), &original);
            }
        }
    }

    fn volume_with_full_destination() -> (Cursor<Vec<u8>>, i64) {
        let mut disk = Cursor::new(vec![0; 32 * SECTOR_SIZE]);
        crate::RedSeaFormatter::format(&mut disk, 32, 0, 0).unwrap();
        let mut image = RedSeaImage::mount(&mut disk, 0).unwrap();
        let dst = image.mkdir(b"dst").unwrap();
        // The first child takes the sector after dst, forcing relocation.
        for name in [b"a", b"b", b"c", b"d", b"e"] {
            image.add_file_in(dst, name, name).unwrap();
        }
        image.add_file(b"letter", b"contents").unwrap();
        (disk, dst)
    }

    #[test]
    fn move_relocates_a_full_destination_on_a_device_without_length() {
        struct Device(Cursor<Vec<u8>>);

        impl Seek for Device {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                match pos {
                    SeekFrom::End(_) => Err(io::ErrorKind::Unsupported.into()),
                    _ => self.0.seek(pos),
                }
            }
        }

        impl Read for Device {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.0.read(buf)
            }
        }

        impl Write for Device {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.write(buf)
            }

            fn flush(&mut self) -> io::Result<()> {
                self.0.flush()
            }
        }

        let (disk, dst) = volume_with_full_destination();
        let mut device = Device(disk);
        let mut image = RedSeaImage::mount(&mut device, 0).unwrap();
        let root = image.boot().root_clus;
        let new_dst = image
            .move_between_dirs(root, b"letter", dst, b"moved")
            .unwrap();
        assert_ne!(new_dst, dst);

        let mut remounted = RedSeaImage::mount(device, 0).unwrap();
        assert_eq!(remounted.stat("/dst").unwrap().clus, new_dst);
        assert_eq!(remounted.open("/dst/moved").unwrap(), b"contents");
        assert!(remounted.stat("/letter").is_err());
    }

    #[test]
    fn a_move_with_failed_rollback_blocks_direct_and_staged_writes_after_device_recovery() {
        let (disk, dst) = volume_with_full_destination();
        let original = disk.get_ref().clone();
        let storage = FaultyImage {
            bytes: disk,
            remaining: Some(SECTOR_SIZE + 10),
            persistent: true,
        };
        let mut image = RedSeaImage::mount(storage, 0).unwrap();
        let root = image.boot().root_clus;
        let error = image
            .move_between_dirs(root, b"letter", dst, b"moved")
            .unwrap_err();
        assert!(
            error.to_string().contains("rollback also failed"),
            "{error}"
        );
        let after_failure = image.source.bytes.get_ref().clone();
        assert_ne!(
            after_failure, original,
            "some move writes must have reached disk"
        );
        image.source.remaining = None;

        // The device now accepts writes. Either operation would change the
        // backing bytes if the mount still allowed writes after failed undo.
        let raw = image.write_sectors(31, &[0x55; SECTOR_SIZE]).unwrap_err();
        let staged = image.copy_dir_in(root, b"dst", root, b"copy").unwrap_err();
        for error in [raw, staged] {
            assert!(error.to_string().contains("writes disabled"), "{error}");
        }
        assert_eq!(image.source.bytes.get_ref(), &after_failure);
    }

    #[test]
    fn journal_spills_large_writes_indexes_runs_and_restores_overlapping_chunks() {
        let original = vec![0xa9; JOURNAL_MEMORY_LIMIT + SECTOR_SIZE];
        let body = (0..original.len())
            .map(|i| (i / SECTOR_SIZE).to_le_bytes()[0])
            .collect::<Vec<_>>();
        let mut backend = FaultyImage {
            bytes: Cursor::new(original.clone()),
            // Commit the entire payload, then tear the write that overlaps two chunks.
            remaining: Some(body.len() + 73),
            persistent: false,
        };
        let mut overlay = SectorOverlay {
            base: &mut backend,
            origin: 0,
            position: 0,
            length: None,
            journal: tempfile::spooled_tempfile(JOURNAL_MEMORY_LIMIT),
            writes: Vec::new(),
            latest: BTreeMap::new(),
        };
        overlay.write_all(&body[..READ_CHUNK]).unwrap();
        assert!(!overlay.journal.is_rolled(), "small edits stay in memory");
        overlay.write_all(&body[READ_CHUNK..]).unwrap();
        assert!(overlay.journal.is_rolled());
        assert!(overlay.latest.len() <= body.len().div_ceil(READ_CHUNK));
        let start = READ_CHUNK - SECTOR_SIZE;
        let patch = [0x43; 2 * SECTOR_SIZE];
        overlay.seek(SeekFrom::Start(start as u64)).unwrap();
        overlay.write_all(&patch).unwrap();
        overlay.rewind().unwrap();
        let mut contents = vec![0; body.len()];
        overlay.read_exact(&mut contents).unwrap();
        let mut expected = body;
        expected[start..start + patch.len()].copy_from_slice(&patch);
        assert_eq!(contents, expected);
        assert_eq!(overlay.base.bytes.get_ref(), &original);
        assert!(matches!(overlay.commit(), Err(CommitError::Write(_))));
        assert_eq!(backend.bytes.into_inner(), original);
    }

    #[test]
    fn unavailable_spill_storage_leaves_the_backing_untouched() {
        let original = [0x57; 3 * SECTOR_SIZE];
        let dir = tempfile::tempdir().unwrap();
        let mut backend = Cursor::new(original);
        let mut overlay = SectorOverlay {
            base: &mut backend,
            origin: 0,
            position: 0,
            length: None,
            journal: tempfile::spooled_tempfile_in(2 * SECTOR_SIZE, dir.path().join("missing")),
            writes: Vec::new(),
            latest: BTreeMap::new(),
        };
        // The first write and its preimage fit without opening the temporary directory.
        overlay.write_all(&[1; SECTOR_SIZE]).unwrap();
        assert!(overlay.write_all(&[2; SECTOR_SIZE]).is_err());
        assert_eq!(overlay.base.get_ref(), &original);
        overlay.rewind().unwrap();
        let mut staged = original;
        overlay.read_exact(&mut staged).unwrap();
        assert_eq!(&staged[..SECTOR_SIZE], &[1; SECTOR_SIZE]);
        assert_eq!(&staged[SECTOR_SIZE..], &original[SECTOR_SIZE..]);
    }
}
