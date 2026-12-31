//! TempleOS .Z archives, as defined in `Kernel/Compress.HC`.
//! An archive contains a 17-byte header and either stored bytes or a
//! little-endian bitstream using the TempleOS LZW dictionary.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::{FileConversion, Result};

mod decode;
mod encode;
mod table;

pub use decode::{
    decompress, decompress_prefix, decompress_prefix_to, decompress_range, decompress_range_to,
    decompress_to, decompress_with_limit, expanded_size,
};
pub use encode::compress;
pub(crate) use encode::compress_to_tempfile;

const HEADER_SIZE: usize = 17;
const STORED: u8 = 1;
const SEVEN_BIT: u8 = 2;
const EIGHT_BIT: u8 = 3;

/// TempleOS's `IsDotZ` recognizes an uppercase `.Z` with an earlier dot in its argument.
/// Disk reads test the basename, such as `README..Z`. Native cache hits test the full path.
#[must_use]
pub fn has_z_suffix(name: &[u8]) -> bool {
    name.strip_suffix(b".Z")
        .is_some_and(|base| base.contains(&b'.'))
}

/// Suggest an archive filename recognized by TempleOS. The image writer
/// checks the resulting name against the RedSea filename length limit.
#[must_use]
pub fn z_filename(name: &[u8]) -> Vec<u8> {
    let mut archive = name.to_vec();
    if !has_z_suffix(name) {
        if !name.contains(&b'.') {
            archive.push(b'.');
        }
        archive.extend_from_slice(b".Z");
    }
    archive
}

/// Suggest the original filename when expanding an archive. Removes the
/// extra dot in `README..Z`, and keeps names of attribute-only archives.
#[must_use]
pub fn unz_filename(name: &[u8]) -> &[u8] {
    let Some(base) = name.strip_suffix(b".Z") else {
        return name;
    };
    base.strip_suffix(b".")
        .filter(|stem| !stem.contains(&b'.'))
        .unwrap_or(base)
}

/// Byte counts for a completed host file conversion, including any .Z header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostFileSizes {
    /// Selected source bytes for compression, or the full archive size for decompression.
    pub input_size_bytes: u64,
    /// Length of the published output file.
    pub output_size_bytes: u64,
}

/// Convert a host file and report its input and output sizes after publishing
/// the complete output to the destination.
///
/// # Errors
/// Returns an error on I/O or codec failure, or if both paths refer to the same file.
pub fn convert_file(
    source: &Path,
    destination: &Path,
    mode: FileConversion,
) -> Result<HostFileSizes> {
    match mode {
        FileConversion::Compress => compress_file_range(source, destination, 0, u64::MAX),
        FileConversion::Decompress => decompress_file_range(source, destination, 0, u64::MAX),
    }
}

/// Archive up to `max_bytes` source bytes starting at zero-based offset `skip_bytes`.
/// Reports the selected byte count and the complete archive size. An empty
/// selection produces a valid empty TempleOS archive.
///
/// # Errors
/// Returns an error on I/O or encoding failure, or if both paths refer to the same file.
pub fn compress_file_range(
    source: &Path,
    destination: &Path,
    skip_bytes: u64,
    max_bytes: u64,
) -> Result<HostFileSizes> {
    write_converted_file(source, destination, skip_bytes, max_bytes, |bytes, out| {
        Ok(out.write_all(&compress(bytes)?)?)
    })
}

/// Save up to `max_bytes` expanded bytes of a host .Z archive, starting at
/// zero-based offset `skip_bytes`. Reports the full stored input size and
/// the number of bytes saved. A skip at or beyond EOF saves an empty file.
///
/// # Errors
/// Returns an error on I/O failure, if both paths refer to the same file, or
/// if archive validation fails through the requested end. The destination
/// is published only after the requested range has decoded successfully.
pub fn decompress_file_range(
    source: &Path,
    destination: &Path,
    skip_bytes: u64,
    max_bytes: u64,
) -> Result<HostFileSizes> {
    write_converted_file(source, destination, 0, u64::MAX, |bytes, out| {
        decompress_range_to(bytes, skip_bytes, max_bytes, out)?;
        Ok(())
    })
}

fn write_converted_file(
    source: &Path,
    destination: &Path,
    input_skip: u64,
    input_limit: u64,
    convert: impl FnOnce(&[u8], &mut File) -> Result<()>,
) -> Result<HostFileSizes> {
    let mut input = File::open(source)?;
    let bytes = read_input_range(&mut input, input_skip, input_limit)?;
    let output_size_bytes =
        crate::host::write_output(&input, destination, |out| convert(&bytes, out))?;
    Ok(HostFileSizes {
        input_size_bytes: bytes.len() as u64,
        output_size_bytes,
    })
}

fn read_input_range(input: &mut File, skip: u64, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if skip != 0 || limit == 0 {
        let length = seekable_file_length(input)?;
        if limit == 0 {
            return Ok(bytes);
        }
        if let Some(length) = length {
            if skip >= length {
                return Ok(bytes);
            }
            input.seek(SeekFrom::Start(skip))?;
        } else {
            io::copy(&mut Read::by_ref(input).take(skip), &mut io::sink())?;
        }
    }
    input.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn seekable_file_length(input: &File) -> io::Result<Option<u64>> {
    // Windows pipe metadata can report a regular file and the number of bytes
    // currently buffered, even though reads ignore the file position.
    #[cfg(windows)]
    if !winapi_util::file::typ(input)?.is_disk() {
        return Ok(None);
    }
    let metadata = input.metadata()?;
    if metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            "input is a directory",
        ));
    }
    // Some virtual files supply data despite reporting a length of zero.
    let length = metadata.len();
    Ok((metadata.is_file() && length != 0).then_some(length))
}

/// Compress a host file into a TempleOS .Z archive.
///
/// # Errors
/// Returns an error on I/O or encoding failure, or if both paths refer to the same file.
pub fn compress_file(source: &Path, destination: &Path) -> Result<u64> {
    convert_file(source, destination, FileConversion::Compress).map(|sizes| sizes.output_size_bytes)
}

/// Expand a host .Z archive into a file. Publishes the result after full validation.
///
/// # Errors
/// Returns an error for an invalid archive, I/O failure or alias of the source.
pub fn decompress_file(source: &Path, destination: &Path) -> Result<u64> {
    convert_file(source, destination, FileConversion::Decompress)
        .map(|sizes| sizes.output_size_bytes)
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;

    #[test]
    fn bounded_read_from_pipe_skips_only_the_requested_prefix() {
        let (reader, mut writer) = io::pipe().unwrap();
        writer.write_all(b"0123456789").unwrap();
        drop(writer);
        #[cfg(unix)]
        let mut input = File::from(std::os::fd::OwnedFd::from(reader));
        #[cfg(windows)]
        let mut input = File::from(std::os::windows::io::OwnedHandle::from(reader));

        assert_eq!(read_input_range(&mut input, 3, 4).unwrap(), b"3456");
        assert_eq!(read_input_range(&mut input, 0, u64::MAX).unwrap(), b"789");
    }
}
