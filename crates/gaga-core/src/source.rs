use crate::{Error, ErrorKind, Result};

/// A sequential reader for one exact file range. Fill each requested chunk
/// completely or fail. Dropping this callback closes an unfinished transfer.
pub type PayloadStream = Box<dyn FnMut(&mut [u8]) -> Result<()> + Send>;

/// One immutable object. All offsets are relative to its first byte.
pub trait ByteSource {
    fn byte_len(&self) -> u64;

    /// Fill the entire buffer or return an error. Discard its contents on error.
    fn read_exact_at(&self, offset: u64, buffer: &mut [u8]) -> Result<()>;

    /// Optionally open one sequential transfer per file. The default reads
    /// bounded chunks with `read_exact_at`.
    fn open_payload(&self, _range: std::ops::Range<u64>) -> Result<Option<PayloadStream>> {
        Ok(None)
    }

    /// Called after each decompressed chunk of at most 64 KiB, because a single
    /// read can expand to gigabytes. Return an error to stop the operation.
    fn checkpoint(&self) -> Result<()> {
        Ok(())
    }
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

/// A stable-length source backed by a caller-supplied file. Keep the file
/// immutable while the reader is in use. Reads may move its seek position.
pub struct FileSource {
    file: std::sync::Mutex<std::fs::File>,
    len: u64,
}

impl FileSource {
    pub fn new(file: std::fs::File) -> Result<Self> {
        let len = file
            .metadata()
            .map_err(|e| Error::new(ErrorKind::Unavailable, "stat archive file").with_source(e))?
            .len();
        Ok(Self {
            file: std::sync::Mutex::new(file),
            len,
        })
    }
}

impl ByteSource for FileSource {
    fn byte_len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        use std::io::{Read, Seek, SeekFrom};
        if offset
            .checked_add(buffer.len() as u64)
            .is_none_or(|end| end > self.len)
        {
            return Err(Error::new(ErrorKind::Unavailable, "read archive file"));
        }
        let mut file = self
            .file
            .lock()
            .map_err(|_| Error::new(ErrorKind::Unavailable, "lock archive file"))?;
        file.seek(SeekFrom::Start(offset))
            .and_then(|_| file.read_exact(buffer))
            .map_err(|e| Error::new(ErrorKind::Unavailable, "read archive file").with_source(e))
    }
}

/// Runtime-independent counterpart to ByteSource. The object version and size
/// must stay fixed. Fill the entire range or fail, even after a partial read.
pub trait AsyncByteSource {
    fn size(&self) -> u64;
    fn read_range(&self, offset: u64, buffer: &mut [u8]) -> impl Future<Output = Result<()>>;

    /// Hook for synchronous adapters. Async sources use `read_range` by default.
    fn blocking_payload(&self, _range: std::ops::Range<u64>) -> Result<Option<PayloadStream>> {
        Ok(None)
    }

    /// Called after each decompressed chunk of at most 64 KiB, because a single
    /// read can expand to gigabytes. Suspend to let other work run, or return
    /// an error to stop the operation.
    fn checkpoint_async(&self) -> impl Future<Output = Result<()>> {
        std::future::ready(Ok(()))
    }
}

impl<T: ByteSource + ?Sized> AsyncByteSource for T {
    fn size(&self) -> u64 {
        self.byte_len()
    }
    async fn read_range(&self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        self.read_exact_at(offset, buffer)
    }
    fn blocking_payload(&self, range: std::ops::Range<u64>) -> Result<Option<PayloadStream>> {
        self.open_payload(range)
    }
    async fn checkpoint_async(&self) -> Result<()> {
        self.checkpoint()
    }
}

// Only used by wrappers whose sources implement ByteSource. The blanket
// implementation above never suspends, so no executor or blocking loop is needed.
pub(crate) fn immediate<T>(future: impl Future<Output = T>) -> T {
    use std::task::{Context, Poll, Waker};
    match std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => unreachable!("synchronous byte source suspended"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_growth_does_not_extend_the_captured_range() {
        let file = std::fs::File::open(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/vectors/single.gga"
        ))
        .unwrap();
        let mut source = FileSource::new(file).unwrap();
        // Simulate growth by one byte without mutating the fixture.
        source.len -= 1;
        let error = source
            .read_exact_at(source.byte_len(), &mut [0])
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Unavailable);
    }
}
