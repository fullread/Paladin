//! Directory entry attribute bitfield (`RS_ATTR_*`).
//!
//! The 16-bit `attr` field in a `CDirEntry` carries the DOS-compatible
//! attribute bits in the low byte plus RedSea-specific flags in the high
//! byte. See §6.1 of `REDSEA-SPEC.md` for the authoritative table; the
//! constants here are lifted verbatim from `Kernel/KernelA.HH`.

use std::fmt::{self, Write as _};

/// Raw attribute flag values, matching Terry's `RS_ATTR_*` defines.
pub mod raw {
    /// Stored DOS read-only flag. Paladin permits edits to flagged files on a writable mount.
    pub const READ_ONLY: u16 = 0x0001;
    /// DOS hidden.
    pub const HIDDEN: u16 = 0x0002;
    /// DOS system.
    pub const SYSTEM: u16 = 0x0004;
    /// DOS volume label.
    pub const VOL_ID: u16 = 0x0008;
    /// Entry describes a subdirectory.
    pub const DIR: u16 = 0x0010;
    /// DOS archive.
    pub const ARCHIVE: u16 = 0x0020;
    /// Soft-delete marker. Ordinary live listings skip this record.
    pub const DELETED: u16 = 0x0100;
    /// Participate in Adam's in-memory file cache, populated on file reads and writes.
    pub const RESIDENT: u16 = 0x0200;
    /// Stored compression flag. Use [`crate::DirEntry::is_archive`] for Paladin recognition.
    pub const COMPRESSED: u16 = 0x0400;
    /// Always set on RedSea (files are always contiguous).
    pub const CONTIGUOUS: u16 = 0x0800;
    /// Kernel-defined flag for fixed-position storage described in TempleOS's design notes.
    pub const FIXED: u16 = 0x1000;
}

/// Strongly-typed wrapper over the 16-bit `attr` field.
///
/// Prefer `Attr::from_raw(u16)` for construction; prefer the `is_*` helpers
/// over manual bit tests so the intent reads cleanly at call sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Attr(u16);

impl Attr {
    /// Wrap a raw `attr` value straight from the on-disk entry.
    #[must_use]
    pub const fn from_raw(v: u16) -> Self {
        Self(v)
    }

    /// The underlying raw bitfield.
    #[must_use]
    pub const fn raw(self) -> u16 {
        self.0
    }

    /// True if **any** bit in `mask` is set. Equivalent to
    /// `self.0 & mask != 0`. Use for single-bit checks where "any" and
    /// "all" collapse to the same semantics.
    #[must_use]
    pub const fn has_any(self, mask: u16) -> bool {
        self.0 & mask != 0
    }

    /// True if **all** bits in `mask` are set. Equivalent to
    /// `self.0 & mask == mask`. Required for compound checks like
    /// `RS_ATTR_LONG_NAME = READ_ONLY | HIDDEN | SYSTEM | VOL_ID`,
    /// where a single-bit match would give a false positive.
    #[must_use]
    pub const fn has_all(self, mask: u16) -> bool {
        self.0 & mask == mask
    }

    /// Entry describes a subdirectory.
    #[must_use]
    pub const fn is_dir(self) -> bool {
        self.has_any(raw::DIR)
    }

    /// Tests the soft-delete marker. Raw directory listings retain these records.
    #[must_use]
    pub const fn is_deleted(self) -> bool {
        self.has_any(raw::DELETED)
    }

    /// Tests the stored compression bit. The archive codec validates the file bytes.
    #[must_use]
    pub const fn is_compressed(self) -> bool {
        self.has_any(raw::COMPRESSED)
    }

    /// File occupies contiguous sectors on disk (always true for RedSea).
    #[must_use]
    pub const fn is_contiguous(self) -> bool {
        self.has_any(raw::CONTIGUOUS)
    }

    /// Tests the stored DOS read-only flag. The mount mode controls editing in the GUI.
    #[must_use]
    pub const fn is_read_only(self) -> bool {
        self.has_any(raw::READ_ONLY)
    }

    /// DOS hidden flag.
    #[must_use]
    pub const fn is_hidden(self) -> bool {
        self.has_any(raw::HIDDEN)
    }
}

impl fmt::Display for Attr {
    /// Terry-style 11-character flag string, e.g. `----D----C-` for a
    /// plain directory (DIR + CONTIGUOUS, with all other bits clear).
    ///
    /// Order matches Terry's comment in `KernelA.HH`: R H S V D A X T Z C F
    /// — one character per slot, `-` for unset bits. Every `Attr` renders
    /// as exactly 11 characters so columns line up in debug output.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pairs: [(u16, char); 11] = [
            (raw::READ_ONLY, 'R'),
            (raw::HIDDEN, 'H'),
            (raw::SYSTEM, 'S'),
            (raw::VOL_ID, 'V'),
            (raw::DIR, 'D'),
            (raw::ARCHIVE, 'A'),
            (raw::DELETED, 'X'),
            (raw::RESIDENT, 'T'),
            (raw::COMPRESSED, 'Z'),
            (raw::CONTIGUOUS, 'C'),
            (raw::FIXED, 'F'),
        ];
        for (bit, ch) in pairs {
            if self.has_any(bit) {
                f.write_char(ch)?;
            } else {
                f.write_char('-')?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_predicates() {
        let a = Attr::from_raw(raw::DIR | raw::CONTIGUOUS);
        assert!(a.is_dir());
        assert!(a.is_contiguous());
        assert!(!a.is_deleted());
        assert!(!a.is_compressed());
        assert_eq!(a.raw(), 0x0810);
    }

    #[test]
    fn display_format() {
        // DIR | CONTIGUOUS: positions 4 (D) and 9 (C) of "RHSVDAXTZCF"
        let a = Attr::from_raw(raw::DIR | raw::CONTIGUOUS);
        assert_eq!(a.to_string(), "----D----C-");
        // ARCHIVE | COMPRESSED | CONTIGUOUS: positions 5, 8, 9
        let b = Attr::from_raw(raw::ARCHIVE | raw::COMPRESSED | raw::CONTIGUOUS);
        assert_eq!(b.to_string(), "-----A--ZC-");
        // Empty attr = all dashes
        let c = Attr::from_raw(0);
        assert_eq!(c.to_string(), "-----------");
    }

    #[test]
    fn deleted_is_detected() {
        let a = Attr::from_raw(raw::ARCHIVE | raw::DELETED);
        assert!(a.is_deleted());
        assert!(!a.is_dir());
    }
}
