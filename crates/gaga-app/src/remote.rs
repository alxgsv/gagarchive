//! Range planning for one immutable remote object. A transport must pin every
//! request to the original version and report SourceChanged on a mismatch.

use crate::{Error, ErrorKind, Result};
use gaga_core::{ByteSource, Footer, ObjectKind, ReadOptions};
use std::collections::VecDeque;
use std::io::Read;
use std::ops::Range;
use std::sync::Mutex;

pub(crate) type Body = Box<dyn Read + Send>;

pub(crate) trait Transport {
    fn fetch(&self, range: Range<u64>) -> Result<Body>;
}

pub(crate) fn unavailable(operation: &'static str) -> Error {
    Error::new(ErrorKind::Unavailable, operation)
}

pub(crate) fn changed() -> Error {
    Error::new(ErrorKind::SourceChanged, "remote object version changed")
}

pub(crate) fn strong(tag: &[u8]) -> bool {
    matches!(tag, [b'"', opaque @ .., b'"']
        if opaque.iter().all(|&b| matches!(b, b'!' | 0x23..=0x7e | 0x80..=0xff)))
}

pub(crate) fn number(s: &str) -> Option<u64> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

pub(crate) fn content_range(header: &str) -> Option<(Range<u64>, u64)> {
    let (unit, rest) = header.split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range, total) = rest.split_once('/')?;
    let (start, last) = range.split_once('-')?;
    let (start, end, len) = (
        number(start)?,
        number(last)?.checked_add(1)?,
        number(total)?,
    );
    (start < end && end <= len).then_some((start..end, len))
}

pub(crate) fn read_body(reader: &mut impl Read, buffer: &mut [u8], last: bool) -> Result<()> {
    reader
        .read_exact(buffer)
        .map_err(|_| unavailable("read complete range body"))?;
    if last {
        loop {
            match reader.read(&mut [0]) {
                Ok(0) => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                _ => return Err(unavailable("check end of range body")),
            }
        }
    }
    Ok(())
}

struct Block {
    offset: u64,
    bytes: Vec<u8>,
}

impl Block {
    fn end(&self) -> u64 {
        self.offset + self.bytes.len() as u64
    }
}

enum ReadPlan {
    Copied(usize),
    FetchUntil(u64),
}

struct Cache {
    suffix: Block,
    header: Option<Block>,
    root: Option<Block>,
    pages: VecDeque<Block>,
    page_bytes: usize,
}

impl Cache {
    // Cache transport bytes only. Reader still verifies the root and each
    // page on every use, including hits from another clone of this source.
    fn blocks(&self) -> impl Iterator<Item = &Block> {
        std::iter::once(&self.suffix)
            .chain(&self.header)
            .chain(&self.root)
            .chain(&self.pages)
    }

    fn remember(&mut self, block: Block, base: u64, root: u64) {
        const PAGE_BUDGET: usize = 8 << 20;
        // A concurrent request may already have populated the same gap.
        if self
            .blocks()
            .any(|b| b.offset < block.end() && block.offset < b.end())
        {
            return;
        }
        if block.offset == 0 && block.end() <= 32 && base != 0 {
            self.header = Some(block);
        } else if block.offset == root && block.bytes.len() <= 64 << 20 {
            self.root = Some(block);
        } else if block.offset >= base && block.end() <= root && block.bytes.len() <= PAGE_BUDGET {
            self.page_bytes += block.bytes.len();
            self.pages.push_back(block);
            while self.page_bytes > PAGE_BUDGET || self.pages.len() > 1024 {
                self.page_bytes -= self.pages.pop_front().unwrap().bytes.len();
            }
        }
    }
}

/// The transport owns object identity and version. Clones of the same handle
/// share this cache. A version failure discards all cached metadata.
pub(crate) struct Remote<T> {
    transport: T,
    len: u64,
    base: u64,
    root: u64,
    cache: Mutex<Option<Cache>>,
}

impl<T: Transport> Remote<T> {
    pub(crate) fn new(transport: T, len: u64, suffix: Vec<u8>) -> Result<Self> {
        let offset = len
            .checked_sub(suffix.len() as u64)
            .ok_or_else(|| unavailable("bound suffix"))?;
        let (_, bytes) = suffix
            .split_last_chunk::<64>()
            .ok_or_else(|| Error::new(ErrorKind::Malformed, "missing footer"))?;
        // Infer archive vs detached index from the validated footer, never the URL.
        let options = ReadOptions::new(u64::MAX);
        let footer = Footer::parse(bytes, len, ObjectKind::Archive, options)
            .or_else(|_| Footer::parse(bytes, len, ObjectKind::ExternalIndex, options))?;
        let source = Self {
            transport,
            len,
            base: len - footer.index_size,
            root: len - 64 - footer.root_size,
            cache: Mutex::new(Some(Cache {
                suffix: Block {
                    offset,
                    bytes: suffix,
                },
                header: None,
                root: None,
                pages: VecDeque::new(),
                page_bytes: 0,
            })),
        };
        if !source.is_index() {
            source.read_exact_at(0, &mut [0; 32])?;
        }
        Ok(source)
    }

    pub(crate) fn is_index(&self) -> bool {
        self.base == 0
    }

    fn access<R>(&self, read: impl FnOnce(&mut Cache) -> Result<R>) -> Result<R> {
        let mut state = self
            .cache
            .lock()
            .map_err(|_| unavailable("lock range cache"))?;
        let result = read(state.as_mut().ok_or_else(changed)?);
        if result
            .as_ref()
            .is_err_and(|e| e.kind() == ErrorKind::SourceChanged)
        {
            *state = None;
        }
        result
    }

    fn fetch(&self, range: Range<u64>) -> Result<Body> {
        // The caller has already checked the version. Do network I/O outside
        // the mutex and reject a late response if another request invalidated it.
        let result = self.transport.fetch(range);
        self.access(|_| result)
    }

    fn metadata(&self, mut pos: u64, mut out: &mut [u8]) -> Result<()> {
        let end = pos
            .checked_add(out.len() as u64)
            .filter(|&n| n <= self.len)
            .ok_or_else(|| unavailable("bound remote read"))?;
        if out.is_empty() {
            return self.access(|_| Ok(()));
        }
        while pos < end {
            let plan = self.access(|cache| {
                if let Some(block) = cache.blocks().find(|b| b.offset <= pos && pos < b.end()) {
                    let start = (pos - block.offset) as usize;
                    let n = out.len().min(block.bytes.len() - start);
                    out[..n].copy_from_slice(&block.bytes[start..start + n]);
                    return Ok(ReadPlan::Copied(n));
                }
                // Coalesce a small page region with its adjacent index marker.
                let until =
                    if pos == self.base && end == pos + 8 && self.root - pos <= 8 + (64 << 10) {
                        self.root
                    } else {
                        end
                    };
                let stop = cache
                    .blocks()
                    .filter(|b| b.offset > pos)
                    .map(|b| b.offset)
                    .min()
                    .unwrap_or(until)
                    .min(until);
                Ok(ReadPlan::FetchUntil(stop))
            })?;
            let stop = match plan {
                ReadPlan::Copied(n) => {
                    out = &mut out[n..];
                    pos += n as u64;
                    continue;
                }
                ReadPlan::FetchUntil(stop) => stop,
            };
            let mut body = self.fetch(pos..stop)?;
            let n = (stop - pos) as usize;
            let used = n.min(out.len());
            if n > 64 << 20 {
                read_body(&mut body, &mut out[..n], true)?;
                self.access(|_| Ok(()))?;
            } else {
                let mut bytes = vec![0; n];
                read_body(&mut body, &mut bytes, true)?;
                out[..used].copy_from_slice(&bytes[..used]);
                self.access(|cache| {
                    cache.remember(Block { offset: pos, bytes }, self.base, self.root);
                    Ok(())
                })?;
            }
            out = &mut out[used..];
            pos += used as u64;
        }
        Ok(())
    }
}

impl<T: Transport> ByteSource for Remote<T> {
    fn byte_len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        self.metadata(offset, buffer)
    }

    fn open_payload(&self, range: Range<u64>) -> Result<Option<gaga_core::PayloadStream>> {
        if range.is_empty() || range.end > self.len {
            return Err(unavailable("bound remote file"));
        }
        let mut remaining = range.end - range.start;
        // The body belongs to one decoder, never to the shared cache. A sink
        // error, cancellation or an early decoder failure closes it on drop.
        self.access(|_| Ok(()))?;
        let mut body = self.fetch(range)?;
        Ok(Some(Box::new(move |buffer| {
            remaining = remaining
                .checked_sub(buffer.len() as u64)
                .ok_or_else(|| unavailable("bound remote file chunk"))?;
            read_body(&mut body, buffer, remaining == 0)
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Cursor};
    use std::sync::{Arc, mpsc};

    const SINGLE: &[u8] = include_bytes!("../../../tests/vectors/single.gga");

    #[test]
    fn interrupted_end_probe_retries_and_still_rejects_extra_bytes() {
        struct Interrupted(bool, &'static [u8]);
        impl Read for Interrupted {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if buf.len() == 1 && !std::mem::replace(&mut self.0, true) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                self.1.read(buf)
            }
        }
        assert!(read_body(&mut Interrupted(false, b"abc"), &mut [0; 3], true).is_ok());
        assert!(read_body(&mut Interrupted(false, b"abcd"), &mut [0; 3], true).is_err());
    }

    struct Paused {
        started: mpsc::Sender<()>,
        resume: Mutex<mpsc::Receiver<()>>,
    }

    impl Transport for Paused {
        fn fetch(&self, range: Range<u64>) -> Result<Body> {
            match range.start {
                0 => (),
                35 => return Err(changed()),
                _ => {
                    self.started.send(()).unwrap();
                    self.resume.lock().unwrap().recv().unwrap();
                }
            }
            Ok(Box::new(Cursor::new(
                &SINGLE[range.start as usize..range.end as usize],
            )))
        }
    }

    fn in_flight(payload: bool) {
        let (started, waiting) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        let transport = Paused {
            started,
            resume: Mutex::new(paused),
        };
        let object = Arc::new(Remote::new(transport, 301, SINGLE[237..].to_vec()).unwrap());
        let other = object.clone();
        let pending = std::thread::spawn(move || {
            if payload {
                other.open_payload(32..35).map(|_| ())
            } else {
                other.read_exact_at(116, &mut [0; 121])
            }
        });
        waiting
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        // Check without blocking so the regression fails instead of deadlocking.
        let unlocked = object.cache.try_lock().is_ok();
        if unlocked {
            object.read_exact_at(0, &mut [0; 32]).unwrap();
            assert_eq!(
                object.read_exact_at(35, &mut [0; 8]).unwrap_err().kind(),
                ErrorKind::SourceChanged
            );
        }
        resume.send(()).unwrap();
        let result = pending.join().unwrap();
        assert!(unlocked, "cache locked across transport I/O");
        assert_eq!(result.unwrap_err().kind(), ErrorKind::SourceChanged);
        assert_eq!(
            object.read_exact_at(116, &mut [0; 121]).unwrap_err().kind(),
            ErrorKind::SourceChanged
        );
    }

    #[test]
    fn delayed_metadata_cannot_block_hits_or_repopulate_an_invalidated_cache() {
        in_flight(false);
    }

    #[test]
    fn delayed_payload_open_cannot_block_hits_or_ignore_invalidation() {
        in_flight(true);
    }
}
