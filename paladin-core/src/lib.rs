//! # paladin-core
//!
//! Reader and writer for Terry A. Davis's RedSea filesystem in the
//! 2017-11-20 distribution of TempleOS 5.03.
//!
//! ## Scope
//!
//! This crate reads and writes the filesystem documented in `REDSEA-SPEC.md`.
//! It can mount a standalone volume or a volume embedded in a disc image,
//! including the stock TempleOS ISO at byte offset `0xB000`.
//! The [`writer`] module documents the bitmap convention shared with
//! the native filesystem driver.
//! The [`iso`] module creates RedSea data ISOs, copies native bootable discs,
//! and authors ISO 9660/Joliet data images from host folders.
//!
//! Applications can browse a volume through a seekable reader. Editing
//! also requires a writable stream. The GUI and the `paladinfs` command
//! both use this library.
//!
//! ## Design
//!
//! - Boot-sector parsing reads scalar fields directly from a byte slice.
//! - Each parsed directory entry owns a vector of its filename bytes.
//! - The parser uses the field offsets and widths in the TempleOS kernel headers.
//! - RedSea multi-byte integers are little-endian (x86 native).
//! - Sector = cluster = 512 bytes (RedSea makes no distinction).
//! - Address translation checks arithmetic and volume bounds before seeking
//!   to a requested cluster.
//!
//! ## Provenance
//!
//! The following references use paths relative to the optional TempleOS
//! source tree (`src-terry/`). See the workspace README for fixture setup.
//!
//! - `Kernel/KernelA.HH` — structure layouts and `RS_ATTR_*` constants
//! - `Kernel/BlkDev/FileSysRedSea.HC` — reference implementation
//! - `Kernel/BlkDev/DskClus.HC` — cluster-to-block mapping
//! - `Doc/RedSea.DD` — Terry A. Davis's design notes

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(clippy::pedantic)]
// Module names can also be part of exported type names.
#![allow(clippy::module_name_repetitions)]
// Product names such as RedSea, TempleOS and HolyC appear in prose.
#![allow(clippy::doc_markdown)]

pub mod attr;
pub mod boot;
mod cdate;
pub mod compare;
pub mod compression;
pub mod dir;
pub mod error;
pub mod fs;
mod host;
pub mod iso;
pub mod search;
pub mod transfer;
pub(crate) mod util;
pub mod verify;
pub mod walk;
pub mod writer;

// Common reader and writer types and on-disk layout constants.
pub use attr::Attr;
pub use boot::{BOOT_SECTOR_SIZE, BootSector, is_redsea_signature};
pub use cdate::{CDateTime, format_cdate};
pub use dir::{DIR_ENTRY_SIZE, DIR_FILENAME_LEN, DirEntry};
pub use error::{RedSeaError, Result};
pub use fs::{
    DetectedVolume, EntryVisibility, RedSeaImage, SECTOR_SIZE, detect_volumes, detect_volumes_while,
};
pub use host::{open_image_for_edit, open_image_for_stable_read};
pub use writer::{ConvertedFile, FileConversion, RedSeaFormatter};
