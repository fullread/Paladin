use std::io::{self, BufWriter, Write};

use super::table::Table;
use super::{EIGHT_BIT, HEADER_SIZE, SEVEN_BIT, STORED};
use crate::{RedSeaError, Result};

fn invalid(message: &str) -> RedSeaError {
    RedSeaError::InvalidArchive {
        message: message.into(),
    }
}

struct Archive<'a> {
    payload: &'a [u8],
    expanded_size: u64,
    method: u8,
}

impl<'a> Archive<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self> {
        let header = bytes
            .get(..HEADER_SIZE)
            .ok_or_else(|| invalid("truncated TempleOS .Z header"))?;
        let packed = i64::from_le_bytes(header[..8].try_into().expect("8-byte size"));
        if usize::try_from(packed).ok() != Some(bytes.len()) {
            return Err(invalid("stored archive size differs from the input length"));
        }
        let expanded = i64::from_le_bytes(header[8..16].try_into().expect("8-byte size"));
        let expanded_size =
            u64::try_from(expanded).map_err(|_| invalid("negative expanded archive size"))?;
        let payload = &bytes[HEADER_SIZE..];
        let method = header[16];
        match method {
            STORED if usize::try_from(expanded_size).ok() != Some(payload.len()) => {
                return Err(invalid(
                    "uncompressed payload length differs from the header",
                ));
            }
            STORED | SEVEN_BIT | EIGHT_BIT => {}
            _ => return Err(invalid("unknown TempleOS .Z compression type")),
        }
        Ok(Self {
            payload,
            expanded_size,
            method,
        })
    }

    fn collect(&self, skip: u64, limit: u64) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        // Allocate as bytes are actually decoded. A tiny truncated archive
        // must not trigger a reservation based solely on its claimed length.
        self.decode_range(skip, limit, |bytes| {
            out.try_reserve(bytes.len())
                .map_err(|e| io::Error::new(io::ErrorKind::OutOfMemory, e))?;
            out.extend_from_slice(bytes);
            Ok(())
        })?;
        Ok(out)
    }

    fn decode_range(
        &self,
        skip: u64,
        limit: u64,
        mut emit: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<u64> {
        let start = skip.min(self.expanded_size);
        let count = limit.min(self.expanded_size - start);
        let mut remaining_skip = start;
        self.decode(start + count, |bytes| {
            let discard = usize::try_from(remaining_skip)
                .unwrap_or(usize::MAX)
                .min(bytes.len());
            remaining_skip -= discard as u64;
            emit(&bytes[discard..])
        })?;
        Ok(count)
    }

    fn decode(&self, count: u64, mut emit: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        if self.method == STORED {
            // parse checked the expanded size against the length of payload.
            return emit(
                &self.payload[..usize::try_from(count).expect("count fits stored payload")],
            );
        }
        let mut bits = Codes {
            bytes: self.payload,
            buffer: 0,
            available: 0,
        };
        if count == 0 {
            if self.expanded_size == 0 && !self.payload.is_empty() {
                return Err(invalid("unexpected payload for an empty archive"));
            }
            return Ok(());
        }
        let literal_bits = if self.method == SEVEN_BIT { 7 } else { 8 };
        let first_phrase = 1u16 << literal_bits;
        let mut previous = bits.read(literal_bits + 1)?;
        if previous >= first_phrase {
            return Err(invalid("the first archive code must be a literal"));
        }
        let mut first_byte = u8::try_from(previous).expect("validated literal");
        emit(&[first_byte])?;
        let mut emitted = 1;
        let mut table = Table::new(literal_bits);
        // A phrase has at most one byte for each slot of the 12-bit dictionary.
        // Build from the end: links point toward the beginning of the phrase.
        let mut stack = [0u8; 4096];
        while emitted < count {
            let code = bits.read(table.next_width())?;
            let mut prefix_code = code;
            let mut start = stack.len();
            if code == table.current() {
                // LZW's as-yet undefined code denotes the previous phrase
                // followed by its own first byte.
                start -= 1;
                stack[start] = first_byte;
                prefix_code = previous;
            }
            while prefix_code >= first_phrase {
                let (parent, suffix) = table
                    .entry(prefix_code)
                    .ok_or_else(|| invalid("undefined dictionary code"))?;
                start = start
                    .checked_sub(1)
                    .ok_or_else(|| invalid("invalid dictionary chain"))?;
                stack[start] = suffix;
                prefix_code = parent;
            }
            start = start
                .checked_sub(1)
                .ok_or_else(|| invalid("invalid dictionary chain"))?;
            first_byte = u8::try_from(prefix_code).expect("literal code fits byte");
            stack[start] = first_byte;
            let phrase = &stack[start..];
            let phrase_len = phrase.len() as u64;
            if phrase_len > self.expanded_size - emitted {
                return Err(invalid("dictionary phrase exceeds declared expanded size"));
            }
            let take = phrase_len.min(count - emitted);
            emit(&phrase[..usize::try_from(take).expect("take fits phrase")])?;
            emitted += take;

            if previous >= first_phrase && table.entry(previous).is_none() {
                return Err(invalid("previous dictionary phrase is no longer defined"));
            }
            table.insert(previous, first_byte);
            table.advance();
            previous = code;
        }
        if emitted == self.expanded_size {
            // ArcFinishCompression can count one extra zero bit when a last
            // matched phrase ends exactly as the code width grows. If the
            // last code ended on a byte boundary this becomes a padding byte.
            let width_padding = previous >= first_phrase
                && bits.available == 0
                && table.next_width() > table.width()
                && bits.bytes == [0];
            if !bits.bytes.is_empty() && !width_padding {
                return Err(invalid("unused bytes after the last archive code"));
            }
        }
        Ok(())
    }
}

/// Little-endian bit codes, with at most seven unused bits after each read.
struct Codes<'a> {
    bytes: &'a [u8],
    buffer: u32,
    available: u8,
}

impl Codes<'_> {
    fn read(&mut self, width: u8) -> Result<u16> {
        while self.available < width {
            let (byte, rest) = self
                .bytes
                .split_first()
                .ok_or_else(|| invalid("truncated archive code"))?;
            self.buffer |= u32::from(*byte) << self.available;
            self.available += 8;
            self.bytes = rest;
        }
        let code = self.buffer & ((1u32 << width) - 1);
        self.buffer >>= width;
        self.available -= width;
        Ok(u16::try_from(code).expect("archive codes are at most 12 bits"))
    }
}

/// Read the declared expanded byte count from the TempleOS `.Z` header.
///
/// # Errors
/// Reports invalid header lengths, compression types, or stored payload sizes.
/// The compressed code stream is validated during decompression.
pub fn expanded_size(archive: &[u8]) -> Result<u64> {
    Ok(Archive::parse(archive)?.expanded_size)
}

/// Expand a complete TempleOS `.Z` archive into its original bytes.
///
/// # Errors
/// Rejects invalid headers, incomplete or inconsistent code streams, and
/// allocation failures. Use [`decompress_with_limit`] to enforce a byte budget.
pub fn decompress(archive: &[u8]) -> Result<Vec<u8>> {
    decompress_with_limit(archive, usize::MAX)
}

/// Expand a complete archive whose declared output fits `max_expanded_size`.
///
/// # Errors
/// Reports oversized archives before expanding them, and propagates decode errors.
pub fn decompress_with_limit(archive: &[u8], max_expanded_size: usize) -> Result<Vec<u8>> {
    let archive = Archive::parse(archive)?;
    if archive.expanded_size > max_expanded_size as u64 {
        return Err(invalid("expanded archive exceeds the requested byte limit"));
    }
    archive.collect(0, archive.expanded_size)
}

/// Expand at most `limit` bytes for preview. Validates the header and the
/// phrases read. When the limit is reached early, later codes remain unchecked.
///
/// # Errors
/// Returns format and allocation errors encountered while reading the prefix.
pub fn decompress_prefix(archive: &[u8], limit: usize) -> Result<Vec<u8>> {
    decompress_range(archive, 0, limit as u64)
}

/// Skip `skip` expanded bytes and collect up to `limit` bytes that follow.
/// Decodes through the requested end without retaining the skipped bytes.
///
/// # Errors
/// Returns archive validation and allocation errors while reading the range.
pub fn decompress_range(archive: &[u8], skip: u64, limit: u64) -> Result<Vec<u8>> {
    Archive::parse(archive)?.collect(skip, limit)
}

/// Write the full expanded archive incrementally using bounded decoder memory.
///
/// # Errors
/// A malformed archive or an output error can leave a partial result in the writer.
pub fn decompress_to(archive: &[u8], output: &mut impl Write) -> Result<()> {
    decompress_prefix_to(archive, u64::MAX, output).map(|_| ())
}

/// Write up to `max_bytes` expanded bytes and return the number written.
/// Stops decoding once the requested prefix is available. A limit at or
/// beyond the expanded length validates the complete archive.
///
/// # Errors
/// Returns header, decoding, and I/O errors encountered while writing the
/// prefix. An error can leave a partial result in the writer.
pub fn decompress_prefix_to(
    archive: &[u8],
    max_bytes: u64,
    output: &mut impl Write,
) -> Result<u64> {
    decompress_range_to(archive, 0, max_bytes, output)
}

/// Skip `skip_bytes` of expanded data, then write up to `max_bytes` more.
/// Returns the number of bytes written. Decoding validates all codes through
/// the requested end, including those needed to skip to the start. A range
/// reaching or starting beyond the expanded length validates the full archive.
///
/// # Errors
/// Returns header, decoding, and I/O errors encountered while processing the
/// range. An error can leave a partial result in the writer.
pub fn decompress_range_to(
    archive: &[u8],
    skip_bytes: u64,
    max_bytes: u64,
    output: &mut impl Write,
) -> Result<u64> {
    let archive = Archive::parse(archive)?;
    let mut writer = BufWriter::new(output);
    let count =
        archive.decode_range(skip_bytes, max_bytes, |bytes| Ok(writer.write_all(bytes)?))?;
    writer
        .into_inner()
        .map_err(io::IntoInnerError::into_error)?;
    Ok(count)
}
