use std::cell::{Cell, RefCell};
use std::io;

use gaga_core::{ByteSource, Error, ErrorKind, Result};

/// Only the suffix exists in memory. Any request outside it fails the test.
pub struct RecordingSource<'a> {
    len: u64,
    suffix: &'a [u8],
    pub requests: RefCell<Vec<(u64, usize)>>,
    pub short_read: Cell<bool>,
}

impl<'a> RecordingSource<'a> {
    pub fn new(len: u64, suffix: &'a [u8]) -> Self {
        assert!(len >= suffix.len() as u64);
        Self {
            len,
            suffix,
            requests: RefCell::default(),
            short_read: Cell::new(false),
        }
    }
}

impl ByteSource for RecordingSource<'_> {
    fn byte_len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        self.requests.borrow_mut().push((offset, buffer.len()));
        let base = self.len - self.suffix.len() as u64;
        let start = offset
            .checked_sub(base)
            .expect("read before supplied suffix");
        let start = usize::try_from(start).expect("read past supplied suffix");
        let bytes = self
            .suffix
            .get(start..)
            .and_then(|tail| tail.get(..buffer.len()))
            .expect("read past supplied suffix");
        if self.short_read.get() && !bytes.is_empty() {
            let n = bytes.len() - 1;
            buffer[..n].copy_from_slice(&bytes[..n]);
            return Err(Error::new(ErrorKind::Unavailable, "read fixture")
                .with_source(io::Error::from(io::ErrorKind::UnexpectedEof)));
        }
        buffer.copy_from_slice(bytes);
        Ok(())
    }
}
