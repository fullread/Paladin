//! Errors from RedSea image operations and the TempleOS archive codec.

use thiserror::Error;

/// An error encountered while reading, verifying, or editing a volume, or
/// converting a TempleOS archive.
#[derive(Debug, Error)]
pub enum RedSeaError {
    /// A TempleOS .Z archive could not be encoded or decoded.
    #[error("TempleOS .Z archive: {message}")]
    InvalidArchive {
        /// Description of the archive error.
        message: String,
    },

    /// Input buffer too small for the expected structure.
    #[error("short read: expected at least {expected} bytes, got {actual}")]
    ShortRead {
        /// Minimum bytes the caller had to provide.
        expected: usize,
        /// Bytes actually provided.
        actual: usize,
    },

    /// Boot sector signature byte (offset 3) is not 0x88.
    #[error("bad signature: expected 0x88 (MBR_PT_REDSEA), got {got:#04x}")]
    BadSignature {
        /// The value found at offset 3.
        got: u8,
    },

    /// Boot sector trailing signature (offset 510) is not 0xAA55.
    #[error("bad signature2: expected 0xAA55, got {got:#06x}")]
    BadSignature2 {
        /// The value found at offset 510.
        got: u16,
    },

    /// A field that must be positive was zero or negative.
    #[error("invalid field {field}: got {value}")]
    InvalidField {
        /// Name of the offending field.
        field: &'static str,
        /// The offending signed value.
        value: i64,
    },

    /// A structural check failed or an operation's requirements were unmet.
    ///
    /// Structural failures include a root cluster outside the volume, a bitmap
    /// too small for the declared geometry, or arithmetic overflow. A write
    /// can also return this variant on a healthy volume when a live entry
    /// already has the requested name or no contiguous free run is large enough.
    #[error("invariant violation: {message}")]
    InvariantViolation {
        /// Human-readable reason for the failure.
        message: String,
    },

    /// A path component was not found, or was the wrong kind (e.g. a file
    /// where a directory was expected).
    #[error("path not found: {path}")]
    PathNotFound {
        /// The path that could not be resolved.
        path: String,
    },

    /// Underlying I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Convenience alias used throughout the crate.
pub type Result<T> = std::result::Result<T, RedSeaError>;
