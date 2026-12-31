use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};

use super::{EIGHT_BIT, HEADER_SIZE, SEVEN_BIT, STORED, table::Table};
use crate::{RedSeaError, Result};

/// Compress bytes into a TempleOS `.Z` archive.
///
/// As in TempleOS, ASCII input uses a seven-bit literal alphabet and other
/// input uses eight bits. Input is stored verbatim when empty or when
/// the codes do not fit the input size. A final code-width transition can
/// add one padding byte, as in TempleOS.
///
/// # Errors
/// Returns an error if the archive length cannot be represented by the
/// signed 64-bit header fields or if allocating the archive buffer fails.
pub fn compress(input: &[u8]) -> Result<Vec<u8>> {
    let capacity = input.len().checked_add(HEADER_SIZE).ok_or_else(too_large)?;
    i64::try_from(capacity).map_err(|_| too_large())?;
    let size = u64::try_from(input.len()).map_err(|_| too_large())?;
    let literal_bits = if input.is_ascii() { 7 } else { 8 };
    let mut archive = vec![0; HEADER_SIZE];
    let encoded = encode_payload(&mut &input[..], size, literal_bits, size, |byte| {
        archive.try_reserve(1).map_err(io::Error::other)?;
        archive.push(byte);
        Ok(())
    })?;
    let mode = if encoded.is_some() {
        compressed_mode(literal_bits)
    } else {
        archive.truncate(HEADER_SIZE);
        archive
            .try_reserve_exact(input.len())
            .map_err(io::Error::other)?;
        archive.extend_from_slice(input);
        STORED
    };
    let header = header(archive.len() as u64, size, mode)?;
    archive[..HEADER_SIZE].copy_from_slice(&header);
    Ok(archive)
}

/// Encode an import to a temporary file with bounded buffers. The input starts
/// at offset zero. The returned file is rewound and includes the native header.
pub(crate) fn compress_to_tempfile(
    source: &mut (impl Read + Seek),
    input_len: u64,
    max_archive_bytes: u64,
) -> Result<(File, u64)> {
    i64::try_from(input_len).map_err(|_| too_large())?;
    let no_space = || RedSeaError::InvariantViolation {
        message: "compressed file cannot fit in the available contiguous space".into(),
    };
    let limit = max_archive_bytes
        .checked_sub(HEADER_SIZE as u64)
        .ok_or_else(no_space)?;
    // Each code occupies at least eight bits and represents at most 4096
    // expanded bytes in TempleOS's 12-bit dictionary.
    if input_len.div_ceil(4096) > limit {
        return Err(no_space());
    }

    source.rewind()?;
    let mut input = BufReader::new(source);
    let mut literal_bits = 7;
    let mut remaining = input_len;
    while remaining != 0 {
        let chunk = next_input(&mut input, remaining)?;
        if !chunk.is_ascii() {
            literal_bits = 8;
            break;
        }
        let count = chunk.len();
        remaining -= count as u64;
        input.consume(count);
    }
    input.rewind()?;
    let mut archive = tempfile::tempfile()?;
    archive.seek(SeekFrom::Start(HEADER_SIZE as u64))?;
    let encoded = {
        let mut output = BufWriter::new(&mut archive);
        let size = encode_payload(
            &mut input,
            input_len,
            literal_bits,
            input_len.min(limit),
            |byte| output.write_all(&[byte]),
        )?;
        output.flush()?;
        size
    };
    let (mode, payload) = match encoded {
        Some(size) if size <= limit => (compressed_mode(literal_bits), size),
        Some(_) => return Err(no_space()), // A final code-width transition can add a byte.
        None if input_len > limit => return Err(no_space()),
        None => {
            input.rewind()?;
            archive.seek(SeekFrom::Start(HEADER_SIZE as u64))?;
            if io::copy(&mut input.take(input_len), &mut archive)? != input_len {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
            (STORED, input_len)
        }
    };
    let size = HEADER_SIZE as u64 + payload;
    archive.rewind()?;
    archive.write_all(&header(size, input_len, mode)?)?;
    archive.rewind()?;
    Ok((archive, size))
}

fn compressed_mode(literal_bits: u8) -> u8 {
    if literal_bits == 7 {
        SEVEN_BIT
    } else {
        EIGHT_BIT
    }
}

fn header(stored: u64, expanded: u64, mode: u8) -> Result<[u8; HEADER_SIZE]> {
    let mut header = [0; HEADER_SIZE];
    header[..8].copy_from_slice(
        &i64::try_from(stored)
            .map_err(|_| too_large())?
            .to_le_bytes(),
    );
    header[8..16].copy_from_slice(
        &i64::try_from(expanded)
            .map_err(|_| too_large())?
            .to_le_bytes(),
    );
    header[16] = mode;
    Ok(header)
}

fn too_large() -> RedSeaError {
    RedSeaError::InvalidArchive {
        message: "input is too large for a TempleOS archive".into(),
    }
}

fn next_input(input: &mut impl BufRead, remaining: u64) -> io::Result<&[u8]> {
    let chunk = input.fill_buf()?;
    if chunk.is_empty() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let count = chunk
        .len()
        .min(usize::try_from(remaining).unwrap_or(usize::MAX));
    Ok(&chunk[..count])
}

fn check_literals(chunk: &[u8], literal_bits: u8) -> io::Result<()> {
    if literal_bits == 7 && !chunk.is_ascii() {
        return Err(io::Error::other("source changed during compression"));
    }
    Ok(())
}

fn encode_payload(
    input: &mut impl BufRead,
    input_len: u64,
    literal_bits: u8,
    capacity: u64,
    emit: impl FnMut(u8) -> io::Result<()>,
) -> Result<Option<u64>> {
    if input_len == 0 {
        return Ok(None);
    }
    let mut writer = CodeWriter {
        emit,
        pending: 0,
        bits: 0,
        written: 0,
        capacity,
    };
    let mut dictionary = Table::new(literal_bits);
    let first = next_input(input, 1)?;
    check_literals(first, literal_bits)?;
    let mut phrase = u16::from(first[0]);
    input.consume(1);
    let mut remaining = input_len - 1;
    while remaining != 0 {
        let chunk = next_input(input, remaining)?;
        check_literals(chunk, literal_bits)?;
        let count = chunk.len();
        for &byte in chunk {
            remaining -= 1;
            if let Some(longer) = dictionary.lookup(phrase, byte) {
                phrase = longer;
            } else {
                if !writer.fits(dictionary.width()) {
                    return Ok(None);
                }
                writer.push(phrase, dictionary.width())?;
                dictionary.insert(phrase, byte);
                phrase = u16::from(byte);
                // The native encoder advances when beginning the next search.
                if remaining != 0 {
                    dictionary.advance();
                }
            }
        }
        input.consume(count);
    }
    // ArcFinishCompression tests the current width but advances by the
    // next width. Its final padding bit can occupy one extra byte.
    if !writer.fits(dictionary.width()) {
        return Ok(None);
    }
    writer.push(phrase, dictionary.next_width())?;
    Ok(Some(writer.finish()?))
}

struct CodeWriter<F> {
    emit: F,
    pending: u32,
    bits: u8,
    written: u64,
    capacity: u64,
}

impl<F: FnMut(u8) -> io::Result<()>> CodeWriter<F> {
    fn fits(&self, width: u8) -> bool {
        u64::from((self.bits + width).div_ceil(8)) <= self.capacity - self.written
    }

    fn push(&mut self, code: u16, width: u8) -> io::Result<()> {
        self.pending |= u32::from(code) << self.bits;
        self.bits += width;
        while self.bits >= 8 {
            (self.emit)(self.pending.to_le_bytes()[0])?;
            self.written += 1;
            self.pending >>= 8;
            self.bits -= 8;
        }
        Ok(())
    }

    fn finish(mut self) -> io::Result<u64> {
        if self.bits != 0 {
            (self.emit)(self.pending.to_le_bytes()[0])?;
            self.written += 1;
        }
        Ok(self.written)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn seven_bit_encoding_rejects_high_bytes_after_the_ascii_scan() {
        for input in [&[0x80, b'A'][..], &[b'A', 0x80]] {
            let mut bytes = input;
            let result = encode_payload(&mut bytes, input.len() as u64, 7, 20, |_| Ok(()));
            assert!(result.unwrap_err().to_string().contains("source changed"));
        }
    }

    #[test]
    fn streamed_archive_matches_native_modes_at_the_exact_space_limit() {
        // The last byte selects eight-bit mode after several input refills.
        let mut late_binary = vec![b'A'; 100_000];
        late_binary.push(0xff);
        let padding: Vec<u8> = (0..128).collect();
        for input in [&[][..], &[0xff], b"ABABABA", &padding, &late_binary] {
            let expected = compress(input).unwrap();
            let limit = expected.len() as u64;
            let mut source = Cursor::new(input);
            let (mut file, size) =
                compress_to_tempfile(&mut source, input.len() as u64, limit).unwrap();
            let mut actual = Vec::new();
            file.read_to_end(&mut actual).unwrap();
            assert_eq!(size, limit);
            assert_eq!(actual, expected);
            assert!(compress_to_tempfile(&mut source, input.len() as u64, limit - 1).is_err());
        }
    }
}
