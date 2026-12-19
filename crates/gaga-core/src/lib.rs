//! Gagarchive v1 byte-level API. Callers own storage and resource limits.

mod error;
mod footer;

pub use error::{Error, ErrorKind, Result};
pub use footer::{Footer, ObjectKind, ReadOptions};

/// One immutable object. All offsets are relative to its first byte.
pub trait ByteSource {
    fn byte_len(&self) -> u64;

    /// Fill the entire buffer or return an error. Discard its contents on error.
    fn read_exact_at(&self, offset: u64, buffer: &mut [u8]) -> Result<()>;
}

impl ByteSource for [u8] {
    fn byte_len(&self) -> u64 {
        self.len() as u64
    }

    fn read_exact_at(&self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        let bytes = usize::try_from(offset)
            .ok()
            .and_then(|start| self.get(start..))
            .and_then(|tail| tail.get(..buffer.len()))
            .ok_or_else(|| Error::new(ErrorKind::Unavailable, "read byte range"))?;
        buffer.copy_from_slice(bytes);
        Ok(())
    }
}
