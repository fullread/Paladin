//! Small shared helpers used across parsing modules.

/// Read a signed 64-bit little-endian integer from `bytes[off..off+8]`.
///
/// The caller is responsible for ensuring `bytes.len() >= off + 8`. This
/// function does not bounds-check because every call site has already
/// validated the buffer against a fixed-size structure (boot sector, dir
/// entry, etc.) before reaching for specific offsets.
pub(crate) fn read_i64_le(bytes: &[u8], off: usize) -> i64 {
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&bytes[off..off + 8]);
    i64::from_le_bytes(buf)
}
