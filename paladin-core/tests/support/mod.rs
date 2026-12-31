use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};

// Fail one numbered write or flush. A failing write accepts a prefix first.
// Recovery and retries access the same bytes and can complete normally.
pub struct TornWrite {
    inner: Cursor<Vec<u8>>,
    target: usize,
    calls: usize,
    fail_next: bool,
}

impl TornWrite {
    pub fn new(bytes: &[u8], target: usize) -> Self {
        Self {
            inner: Cursor::new(bytes.to_vec()),
            target,
            calls: 0,
            fail_next: false,
        }
    }

    pub fn calls(&self) -> usize {
        self.calls
    }

    fn at_target(&mut self) -> bool {
        let index = self.calls;
        self.calls += 1;
        index == self.target
    }
}

impl Read for TornWrite {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.inner.read(out)
    }
}

impl Seek for TornWrite {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

impl Write for TornWrite {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if std::mem::take(&mut self.fail_next) {
            return Err(io::Error::other("injected write failure"));
        }
        if !self.at_target() {
            return self.inner.write(bytes);
        }
        if bytes.len() <= 1 {
            return Err(io::Error::other("injected write failure"));
        }
        self.fail_next = true;
        self.inner.write(&bytes[..bytes.len() / 2])
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.at_target() {
            return Err(io::Error::other("injected flush failure"));
        }
        self.inner.flush()
    }
}
