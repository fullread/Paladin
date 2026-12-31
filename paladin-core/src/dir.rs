//! Parsing of directory entries (`CDirEntry`).
//!
//! Each on-disk entry is exactly 64 bytes. A directory is a contiguous run
//! of sectors containing an array of these entries. The first 64-byte
//! slot of every directory is a structural *self-entry* whose `size`
//! field records the directory's own total bytes — this lets a reader
//! discover the directory's length after reading just its first sector.
//! TempleOS gives the root the name `.` and initially gives a subdirectory
//! its name from the parent entry. Deleting a child in the first sector
//! can write `.` back into the subdirectory's self-record. Its position
//! identifies the self-record throughout the directory's lifetime.
//!
//! See §6 of `REDSEA-SPEC.md` for the authoritative layout.

use crate::attr::Attr;
use crate::error::{RedSeaError, Result};
use crate::util::read_i64_le;

/// On-disk size of a single directory entry, in bytes (`CDIR_SIZE`).
pub const DIR_ENTRY_SIZE: usize = 64;

/// Maximum filename length in bytes, including the null terminator
/// (`CDIR_FILENAME_LEN`).
pub const DIR_FILENAME_LEN: usize = 38;

/// Byte offset of the `name` field within a 64-byte directory entry.
/// Named so that reads like `bytes[NAME_OFFSET]` are self-documenting
/// without needing to mentally compute "attr is 2 bytes, so name starts at 2".
pub(crate) const NAME_OFFSET: usize = 2;

/// Byte offset of the `clus` field within a directory entry.
pub(crate) const CLUS_OFFSET: usize = 40;

/// Byte offset of the `size` field within a directory entry.
pub(crate) const SIZE_OFFSET: usize = 48;

/// Byte offset of the `datetime` field within a directory entry.
pub(crate) const DATETIME_OFFSET: usize = 56;

/// A parsed directory entry.
///
/// The `name` vector holds the on-disk bytes before the first NUL.
/// The name field occupies 38 bytes. A writer can store up to 37
/// filename bytes, followed by a NUL and padding to the end of the field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    /// Attribute bitfield.
    pub attr: Attr,
    /// Filename bytes up to the first NUL, excluding the terminator.
    /// TempleOS permits extended bytes from 0x80 through 0xFF.
    pub name: Vec<u8>,
    /// First absolute sector. Native empty files can use the unallocated sentinels `-1` or `0`.
    pub clus: i64,
    /// Stored file bytes, or a directory's allocated byte capacity including
    /// structural and unused slots. The structural `..` record has size zero.
    pub size: i64,
    /// Little-endian `CDate`. All-zero bytes mean unset in Paladin entry metadata.
    pub datetime: [u8; 8],
}

impl DirEntry {
    /// Whether the file's attributes or uppercase `.Z` suffix identify an
    /// archive for preview and conversion. The codec validates its contents.
    #[must_use]
    pub fn is_archive(&self) -> bool {
        !self.attr.is_dir() && (self.attr.is_compressed() || self.name.ends_with(b".Z"))
    }

    /// Does this record returned by `read_dir` lead to an ordinary live subdirectory?
    #[must_use]
    pub fn is_live_child_dir(&self) -> bool {
        self.attr.is_dir()
            && !self.attr.is_deleted()
            && !matches!(self.name.as_slice(), b"." | b"..")
    }

    /// Parse a 64-byte directory entry blob.
    ///
    /// Checks the input length and copies the name into an owned vector.
    /// Use [`crate::RedSeaImage::read_dir`] to scan complete child slots up
    /// to the first terminator, including tombstones and the stored `..`.
    /// Use [`crate::walk::read_children`] with [`crate::EntryVisibility::LiveOnly`]
    /// for an ordinary directory listing.
    ///
    /// # Errors
    ///
    /// Returns `ShortRead` if `bytes.len() < 64`.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < DIR_ENTRY_SIZE {
            return Err(RedSeaError::ShortRead {
                expected: DIR_ENTRY_SIZE,
                actual: bytes.len(),
            });
        }

        let attr = Attr::from_raw(u16::from_le_bytes([bytes[0], bytes[1]]));

        // Ignore padding after the first NUL, including stale bytes in reused records.
        let raw_name = &bytes[NAME_OFFSET..NAME_OFFSET + DIR_FILENAME_LEN];
        let name_len = raw_name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(DIR_FILENAME_LEN);
        let name = raw_name[..name_len].to_vec();

        let clus = read_i64_le(bytes, CLUS_OFFSET);
        let size = read_i64_le(bytes, SIZE_OFFSET);

        let mut datetime = [0u8; 8];
        datetime.copy_from_slice(&bytes[DATETIME_OFFSET..DATETIME_OFFSET + 8]);

        Ok(Self {
            attr,
            name,
            clus,
            size,
            datetime,
        })
    }

    /// True iff this 64-byte slot marks end-of-directory (`name[0] == 0`).
    ///
    /// A zero first name byte ends the list of children when encountered at
    /// slot one or later. In slot zero it signals a malformed self-record.
    /// A root or subdirectory can have `.` as its self-name.
    ///
    /// [`crate::RedSeaImage::read_dir`] validates slot zero separately
    /// and begins scanning for children at slot one.
    #[must_use]
    pub fn is_terminator(bytes: &[u8]) -> bool {
        bytes.len() >= DIR_ENTRY_SIZE && bytes[NAME_OFFSET] == 0
    }

    /// Displays valid UTF-8, including non-ASCII characters, and replaces each
    /// invalid sequence with U+FFFD. Use `self.name` for the exact bytes.
    #[must_use]
    pub fn name_str(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attr::raw;

    /// Build a synthetic 64-byte directory entry.
    fn synth_entry(attr: u16, name: &[u8], clus: i64, size: i64) -> [u8; 64] {
        let mut b = [0u8; 64];
        b[0..2].copy_from_slice(&attr.to_le_bytes());
        let n = name.len().min(DIR_FILENAME_LEN - 1);
        b[NAME_OFFSET..NAME_OFFSET + n].copy_from_slice(&name[..n]);
        // b[NAME_OFFSET + n] is already 0 (null terminator) from initial zero-fill.
        b[CLUS_OFFSET..CLUS_OFFSET + 8].copy_from_slice(&clus.to_le_bytes());
        b[SIZE_OFFSET..SIZE_OFFSET + 8].copy_from_slice(&size.to_le_bytes());
        // datetime left as zeros
        b
    }

    #[test]
    fn parses_plain_file_entry() {
        let b = synth_entry(raw::ARCHIVE | raw::CONTIGUOUS, b"StartOS.HC.Z", 100, 889);
        let e = DirEntry::parse(&b).unwrap();
        assert_eq!(e.name, b"StartOS.HC.Z");
        assert_eq!(e.clus, 100);
        assert_eq!(e.size, 889);
        assert!(!e.attr.is_dir());
        assert!(e.attr.is_contiguous());
        assert!(!e.attr.is_deleted());
    }

    #[test]
    fn parses_directory_entry() {
        let b = synth_entry(raw::DIR | raw::CONTIGUOUS, b"Kernel", 500, 2048);
        let e = DirEntry::parse(&b).unwrap();
        assert_eq!(e.name, b"Kernel");
        assert!(e.attr.is_dir());
        assert_eq!(e.size, 2048);
    }

    #[test]
    fn parses_root_style_self_entry() {
        // The root's self-entry is literally named ".". Verify we parse it
        // cleanly and preserve the size field (which carries the total
        // directory bytes by convention — see fs.rs::read_dir).
        let b = synth_entry(raw::DIR | raw::CONTIGUOUS, b".", 98, 4096);
        let e = DirEntry::parse(&b).unwrap();
        assert_eq!(e.name, b".");
        assert_eq!(e.size, 4096, "size of '.' entry is total dir bytes");
        assert!(e.attr.is_dir());
    }

    #[test]
    fn parses_subdir_style_self_entry() {
        // RedSeaMkDir initially names slot zero after the new subdirectory.
        // It remains the self-entry if a later native deletion changes it to '.'.
        let b = synth_entry(raw::DIR | raw::CONTIGUOUS, b"BlkDev", 500, 2048);
        let e = DirEntry::parse(&b).unwrap();
        assert_eq!(e.name, b"BlkDev");
        assert_eq!(e.size, 2048);
        assert!(e.attr.is_dir());
    }

    #[test]
    fn trims_name_at_null() {
        let mut b = synth_entry(0, b"abc", 0, 0);
        // Put garbage after the null terminator (slot 2+3 = position 5) to
        // ensure we don't read it. Name "abc" occupies bytes 2..5; byte 5
        // is the null terminator; bytes 6+ are padding we want to confirm
        // are never included in the parsed name.
        b[NAME_OFFSET + 4] = 0xFF;
        b[NAME_OFFSET + 5] = 0xFE;
        let e = DirEntry::parse(&b).unwrap();
        assert_eq!(e.name, b"abc");
    }

    #[test]
    fn short_buffer_rejected() {
        let err = DirEntry::parse(&[0u8; 63]).unwrap_err();
        assert!(matches!(
            err,
            RedSeaError::ShortRead {
                expected: 64,
                actual: 63
            }
        ));
    }

    #[test]
    fn terminator_detection() {
        let mut b = [0u8; 64];
        assert!(DirEntry::is_terminator(&b));
        b[NAME_OFFSET] = b'a';
        assert!(!DirEntry::is_terminator(&b));
    }

    #[test]
    fn deleted_attribute_surfaces() {
        let b = synth_entry(raw::ARCHIVE | raw::DELETED, b"gone.txt", 1, 1);
        let e = DirEntry::parse(&b).unwrap();
        assert!(e.attr.is_deleted());
    }

    #[test]
    fn parses_maximum_length_filename() {
        // 37 bytes of visible name + 1 null terminator = 38-byte name field.
        let name = [b'A'; DIR_FILENAME_LEN - 1];
        let b = synth_entry(raw::ARCHIVE | raw::CONTIGUOUS, &name, 100, 100);
        let e = DirEntry::parse(&b).unwrap();
        assert_eq!(e.name.len(), DIR_FILENAME_LEN - 1);
        assert!(e.name.iter().all(|&c| c == b'A'));
    }

    #[test]
    fn parses_name_at_buffer_boundary() {
        // What if a name fills the entire 38-byte name field with no null
        // terminator? This shouldn't occur in well-formed volumes (Terry's
        // kernel always null-terminates), but a parser should not panic
        // on such input. Our implementation falls back to the full field
        // length in that case via `unwrap_or(DIR_FILENAME_LEN)`.
        let mut b = synth_entry(raw::ARCHIVE, b"", 0, 0);
        for i in 0..DIR_FILENAME_LEN {
            b[NAME_OFFSET + i] = b'X';
        }
        let e = DirEntry::parse(&b).unwrap();
        assert_eq!(e.name.len(), DIR_FILENAME_LEN);
    }

    #[test]
    fn preserves_high_bit_name_bytes() {
        // Terry's extended graphics character set uses bytes 0x80-0xFF.
        // DirEntry must preserve them exactly in the `name` field; only
        // `name_str()` does lossy UTF-8 conversion for display.
        let name = b"\xB0\xB1\xB2_test";
        let b = synth_entry(raw::ARCHIVE, name, 10, 10);
        let e = DirEntry::parse(&b).unwrap();
        assert_eq!(e.name, name, "raw bytes preserved");
        // Display conversion replaces invalid UTF-8 with U+FFFD.
        let displayed = e.name_str();
        assert!(
            displayed.contains('\u{FFFD}'),
            "non-UTF8 bytes render as replacement char"
        );
        // But the underlying bytes are unaffected.
        assert_eq!(e.name[0], 0xB0);
    }
}
