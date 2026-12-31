use std::cell::Cell;
use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom, Write};

use super::{RedSeaFormatter, RedSeaImage, SECTOR_SIZE};
use crate::{RedSeaError, open_image_for_edit};

#[path = "../../tests/support/limited_writes.rs"]
mod limited_writes;
use limited_writes::{LimitedWrites, WRITE_LIMIT_ERROR};

thread_local! {
    static NEXT_FORMAT_BYTE_LIMIT: Cell<Option<usize>> = const { Cell::new(None) };
    static AFTER_FIRST_STAGING_WRITE: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
}

pub(super) fn staging_writer(file: &mut File) -> impl Write + Seek + '_ {
    LimitedWrites {
        bytes: StagingFile(file),
        writes_left: 0,
        final_bytes: NEXT_FORMAT_BYTE_LIMIT.take().unwrap_or(usize::MAX),
    }
}

#[test]
fn interrupted_create_image_file_replace_preserves_the_existing_volume() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("disk.img");
    RedSeaFormatter::create_image_file(&path, 16, false).unwrap();
    {
        let mut original = RedSeaImage::mount(open_image_for_edit(&path).unwrap(), 0).unwrap();
        original
            .add_file(b"KEEP.TXT", b"original contents")
            .unwrap();
    }
    let before = fs::read(&path).unwrap();

    for limit in 0..FORMAT_BYTES {
        assert_format_interrupted(&path, true, limit);

        assert_eq!(
            fs::read(&path).unwrap(),
            before,
            "image changed after {limit} bytes"
        );
        let mut original = RedSeaImage::mount(File::open(&path).unwrap(), 0)
            .unwrap_or_else(|err| panic!("original failed to mount after {limit} bytes ({err})"));
        assert_eq!(original.boot().sects, 16, "geometry after {limit} bytes");
        assert_eq!(
            original.open("/KEEP.TXT").unwrap(),
            b"original contents",
            "file contents after {limit} bytes"
        );
        assert_eq!(
            fs::read_dir(directory.path()).unwrap().count(),
            1,
            "staging file left behind after {limit} bytes"
        );
    }

    NEXT_FORMAT_BYTE_LIMIT.set(Some(FORMAT_BYTES));
    RedSeaFormatter::create_image_file(&path, 32, true).unwrap();
    let replacement = RedSeaImage::mount(File::open(&path).unwrap(), 0).unwrap();
    assert_eq!(replacement.boot().sects, 32);
}

#[test]
fn interrupted_create_image_file_without_replace_leaves_the_directory_empty() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("disk.img");

    for limit in 0..FORMAT_BYTES {
        assert_format_interrupted(&path, false, limit);
        assert!(
            !path.try_exists().unwrap(),
            "destination published after {limit} bytes"
        );
        assert!(
            fs::read_dir(directory.path()).unwrap().next().is_none(),
            "staging file left behind after {limit} bytes"
        );
    }

    NEXT_FORMAT_BYTE_LIMIT.set(Some(FORMAT_BYTES));
    RedSeaFormatter::create_image_file(&path, 32, false).unwrap();
    let image = RedSeaImage::mount(File::open(&path).unwrap(), 0).unwrap();
    assert_eq!(image.boot().sects, 32);
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

// A 32-sector image needs one bitmap sector, one root sector, one boot sector,
// and one final signature byte.
const FORMAT_BYTES: usize = 3 * SECTOR_SIZE + 1;

fn assert_format_interrupted(path: &std::path::Path, replace: bool, limit: usize) {
    NEXT_FORMAT_BYTE_LIMIT.set(Some(limit));
    let error = RedSeaFormatter::create_image_file(path, 32, replace).unwrap_err();
    assert!(
        matches!(&error, RedSeaError::Io(e) if e.to_string() == WRITE_LIMIT_ERROR),
        "expected the staging write to fail after {limit} bytes, got {error}"
    );
}

struct StagingFile<'a>(&'a mut File);

impl Write for StagingFile<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.0.write(bytes)?;
        if written > 0
            && let Some(action) = AFTER_FIRST_STAGING_WRITE.take()
        {
            action();
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl Seek for StagingFile<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.0.seek(pos)
    }
}

#[test]
fn create_image_file_without_replace_preserves_destination_created_during_format() {
    const COMPETING_BYTES: &[u8] = b"\0another writer's file\xff\n";
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("disk.img");
    let competing_path = path.clone();
    AFTER_FIRST_STAGING_WRITE.set(Some(Box::new(move || {
        let mut competing =
            File::create_new(competing_path).expect("destination must still be free");
        competing.write_all(COMPETING_BYTES).unwrap();
    })));

    let error = RedSeaFormatter::create_image_file(&path, 32, false).unwrap_err();
    assert!(
        matches!(&error, RedSeaError::Io(e) if e.kind() == io::ErrorKind::AlreadyExists),
        "expected publication to report the competing destination, got {error}"
    );
    assert_eq!(fs::read(&path).unwrap(), COMPETING_BYTES);
    assert_eq!(
        fs::read_dir(directory.path()).unwrap().count(),
        1,
        "staging file left behind"
    );
}

#[test]
fn create_image_file_with_replace_preserves_both_files_when_destination_changes() {
    const COMPETING_BYTES: &[u8] = b"\x00file created after formatting started\xff";
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("disk.img");
    let moved_path = directory.path().join("original.img");
    RedSeaFormatter::create_image_file(&path, 16, false).unwrap();
    let original_bytes = fs::read(&path).unwrap();

    let destination = path.clone();
    let moved = moved_path.clone();
    AFTER_FIRST_STAGING_WRITE.set(Some(Box::new(move || {
        fs::rename(&destination, moved).expect("move the original image aside during formatting");
        let mut competing = File::create_new(destination).unwrap();
        competing.write_all(COMPETING_BYTES).unwrap();
    })));

    let error = RedSeaFormatter::create_image_file(&path, 32, true).unwrap_err();
    assert!(
        matches!(&error, RedSeaError::Io(e)
            if e.kind() == io::ErrorKind::Other && e.to_string().contains("output changed")),
        "expected publication to report the destination change, got {error}"
    );
    assert_eq!(fs::read(&moved_path).unwrap(), original_bytes);
    assert_eq!(fs::read(&path).unwrap(), COMPETING_BYTES);
    assert_eq!(
        fs::read_dir(directory.path()).unwrap().count(),
        2,
        "staging file left behind"
    );
}
