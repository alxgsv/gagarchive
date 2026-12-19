//! Asynchronous operations on one archive.

use crate::producer::Queue;
use crate::session::Session;
use gaga_core::{
    AsyncByteSource, ByteSource, Codec, Entry, EntryKind, Error, ErrorKind, FileSource, Pairing,
    ReadOptions, Reader, Result,
};
use ouroboros::self_referencing;
use std::future::poll_fn;
use std::io::{self, Write};
use std::task::Poll;

/// WebAssembly works on the thread of the page. A request with this target
/// only asks for a pause, in which the page can do something else.
#[cfg(target_family = "wasm")]
const PAUSE: u32 = u32::MAX;

/// A whole archive or index. Offsets in JavaScript sources stay exact u64.
pub enum Source {
    File(FileSource),
    JavaScript { target: u32, size: u64 },
}

impl Source {
    /// Find the JavaScript side of a read, after checking its bounds.
    fn request(&self, offset: u64, buffer: &[u8]) -> Result<Option<(u32, u32)>> {
        let Self::JavaScript { target, size } = self else {
            return Ok(None);
        };
        let end = offset.checked_add(buffer.len() as u64);
        match u32::try_from(buffer.len()) {
            Ok(length) if end.is_some_and(|end| end <= *size) => Ok(Some((*target, length))),
            _ => Err(Error::new(ErrorKind::Unavailable, "bound source read")),
        }
    }
}

fn fill(buffer: &mut [u8], data: &[u8]) -> Result<()> {
    if data.len() != buffer.len() {
        let operation = "read complete range from source";
        return Err(Error::new(ErrorKind::Unavailable, operation));
    }
    buffer.copy_from_slice(data);
    Ok(())
}

/// Let other operations use this thread. Local reads never suspend, and one
/// verification must not delay every small lookup behind it.
async fn pause() {
    let mut paused = false;
    poll_fn(|cx| {
        if paused {
            return Poll::Ready(());
        }
        paused = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await
}

impl AsyncByteSource for Source {
    fn size(&self) -> u64 {
        match self {
            Self::File(file) => file.byte_len(),
            Self::JavaScript { size, .. } => *size,
        }
    }

    async fn read_range(&self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        let session = Session::current()?;
        session.check()?;
        if let Some((target, length)) = self.request(offset, buffer)? {
            return fill(buffer, &session.read(target, offset, length).await?);
        }
        if let Self::File(file) = self {
            file.read_exact_at(offset, buffer)?;
        }
        pause().await;
        Ok(())
    }

    /// A producer takes this opportunity to hand over the decoded block.
    async fn checkpoint_async(&self) -> Result<()> {
        let session = Session::current()?;
        session.check()?;
        #[cfg(target_family = "wasm")]
        session.read(PAUSE, 0, 0).await?;
        #[cfg(not(target_family = "wasm"))]
        pause().await;
        Ok(())
    }
}

struct Sources {
    archive: Option<Source>,
    index: Option<Source>,
    options: ReadOptions,
}

type Borrowed<'a> = Reader<'a, Source>;

/// A reader together with the sources it borrows. The root is parsed once.
#[self_referencing]
pub struct Opened {
    sources: Sources,
    #[borrows(sources)]
    #[covariant]
    reader: Borrowed<'this>,
}

const BLOCK: usize = 64 << 10;

/// Hold back the most recent block until the caller confirms the digest.
struct Blocks<F> {
    block: Vec<u8>,
    sink: F,
}

impl<F: FnMut(Vec<u8>) -> Result<()>> Write for Blocks<F> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.block.len() >= BLOCK {
            let block = std::mem::replace(&mut self.block, Vec::with_capacity(BLOCK));
            (self.sink)(block).map_err(io::Error::other)?;
        }
        self.block.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Entries in columns. Creating one array per field is much cheaper than
/// creating every property of every entry across the language boundary.
#[derive(Default)]
pub struct Batch {
    pub paths: Vec<String>,
    /// Data offset, stored size, original size and the bits of the time.
    pub numbers: Vec<u64>,
    /// The mode, then one bit each for directories and for Zstandard.
    pub flags: Vec<u32>,
    pub digests: Vec<u8>,
}

impl Batch {
    pub fn push(&mut self, entry: &Entry) {
        self.paths.push(entry.path.clone());
        self.numbers.extend([
            entry.data_offset,
            entry.stored_size,
            entry.original_size,
            entry.mtime_ns.unwrap_or(i64::MIN).cast_unsigned(),
        ]);
        let directory = u32::from(entry.kind == EntryKind::Directory);
        let compressed = u32::from(entry.codec == Codec::Zstandard);
        let mode = u32::from(entry.mode.unwrap_or(u16::MAX));
        self.flags.push(mode | directory << 16 | compressed << 17);
        self.digests.extend(entry.content_digest);
    }

    pub fn add(&mut self, entry: Entry) {
        self.push(&entry);
    }

    pub fn one(entry: &Entry) -> Self {
        let mut batch = Self::default();
        batch.push(entry);
        batch
    }
}

impl Opened {
    pub async fn open(
        archive: Option<Source>,
        index: Option<Source>,
        options: ReadOptions,
    ) -> Result<Self> {
        let sources = Sources {
            archive,
            index,
            options,
        };
        #[cfg(not(target_family = "wasm"))]
        return Self::try_new_async_send(sources, parse).await;
        #[cfg(target_family = "wasm")]
        return Self::try_new_async(sources, parse).await;
    }

    pub fn reader(&self) -> &Borrowed<'_> {
        self.borrow_reader()
    }

    pub async fn lookup(&self, path: &str) -> Result<Batch> {
        Ok(Batch::one(&self.reader().lookup_async(path).await?))
    }

    /// Deliver batches in order, including a short one before a failure.
    pub async fn entries(&self, directory: &str, size: usize, queue: Queue<Batch>) -> Result<()> {
        let mut entries = self.reader().entries(directory)?;
        loop {
            let mut batch = Batch::default();
            let mut end = Ok(false);
            while batch.paths.len() < size && matches!(end, Ok(false)) {
                match entries.next_async().await {
                    Some(Ok(entry)) => batch.push(&entry),
                    Some(Err(error)) => end = Err(error),
                    None => end = Ok(true),
                }
            }
            if !batch.paths.is_empty() {
                queue.send(batch).await;
            }
            if end? {
                return Ok(());
            }
        }
    }

    /// Bytes in the sink are provisional. The last block follows the digest
    /// check, so a reader that sees the end of the data can trust all of it.
    pub async fn read(&self, path: &str, sink: impl FnMut(Vec<u8>) -> Result<()>) -> Result<()> {
        let mut blocks = Blocks {
            block: Vec::new(),
            sink,
        };
        self.reader().read_to_async(path, &mut blocks).await?;
        match blocks.block.is_empty() {
            true => Ok(()),
            false => (blocks.sink)(blocks.block),
        }
    }

    pub async fn verify(&self) -> Result<()> {
        self.reader().verify_async().await
    }

    /// The library offers this check to synchronous sources only. Parse the
    /// small root again for them and occupy the calling thread.
    #[cfg(not(target_family = "wasm"))]
    pub fn verify_index(&self, session: &Session) -> Result<()> {
        let Sources {
            archive,
            index,
            options,
        } = self.borrow_sources();
        let blocking = |source| Blocking { source, session };
        let archive = archive.as_ref().map(blocking);
        let index = index.as_ref().map(blocking);
        match (&archive, &index) {
            (Some(archive), Some(index)) => Reader::open_pair(archive, index, *options),
            (Some(source), None) => Reader::open(source, *options),
            (_, Some(source)) => Reader::open_index(source, *options),
            (None, None) => return Err(missing()),
        }?
        .verify_index()
    }
}

#[cfg(not(target_family = "wasm"))]
struct Blocking<'a> {
    source: &'a Source,
    session: &'a Session,
}

#[cfg(not(target_family = "wasm"))]
impl ByteSource for Blocking<'_> {
    fn byte_len(&self) -> u64 {
        self.source.size()
    }
    fn read_exact_at(&self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        self.session
            .block_on(self.source.read_range(offset, buffer))
    }
}

fn missing() -> Error {
    Error::new(ErrorKind::Unsupported, "open a missing source")
}

#[cfg(not(target_family = "wasm"))]
type Building<'a> = std::pin::Pin<Box<dyn Future<Output = Result<Borrowed<'a>>> + Send + 'a>>;
#[cfg(target_family = "wasm")]
type Building<'a> = std::pin::Pin<Box<dyn Future<Output = Result<Borrowed<'a>>> + 'a>>;

fn parse(sources: &Sources) -> Building<'_> {
    let options = sources.options;
    Box::pin(async move {
        match (&sources.archive, &sources.index) {
            (Some(archive), Some(index)) => {
                Borrowed::open_pair_async(archive, index, options).await
            }
            (Some(archive), None) => Borrowed::open_async(archive, options).await,
            (None, Some(index)) => Borrowed::open_index_async(index, options).await,
            (None, None) => Err(missing()),
        }
    })
}

pub fn pairing(pairing: Pairing) -> &'static str {
    match pairing {
        Pairing::Embedded => "embedded",
        Pairing::Unchecked => "unchecked",
        Pairing::Matched => "matched",
    }
}
