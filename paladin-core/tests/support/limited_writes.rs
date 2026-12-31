use std::io::{self, Read, Seek, SeekFrom, Write};

pub(super) const WRITE_LIMIT_ERROR: &str = "storage stopped accepting writes";

// Allow writes_left full writes, then final_bytes more bytes across any writes.
pub(super) struct LimitedWrites<W> {
    pub(super) bytes: W,
    pub(super) writes_left: usize,
    pub(super) final_bytes: usize,
}

impl<W: Read> Read for LimitedWrites<W> {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        self.bytes.read(data)
    }
}

impl<W: Seek> Seek for LimitedWrites<W> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.bytes.seek(pos)
    }
}

impl<W: Write> Write for LimitedWrites<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.writes_left == 0 {
            if self.final_bytes == 0 {
                return Err(io::Error::other(WRITE_LIMIT_ERROR));
            }
            let len = data.len().min(self.final_bytes);
            let written = self.bytes.write(&data[..len])?;
            self.final_bytes -= written;
            return Ok(written);
        }
        self.writes_left -= 1;
        self.bytes.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.bytes.flush()
    }
}
