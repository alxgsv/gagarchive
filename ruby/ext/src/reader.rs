//! Readers of the Format API.

use crate::convert::{self, ArchivePath, FilePath, Info, options};
use crate::errors::{OrRaise, RbResult, closed, unavailable};
use crate::session::{Item, Operation, Session, run};
use crate::task::{Exchange, Request, Task};
use gaga_core::{
    AsyncByteSource, ByteSource, EntryKind, Error, ErrorKind, Pairing, ReadOptions, Result,
};
use magnus::{RString, Ruby, StaticSymbol, TryConvert, Value, value::ReprValue};
use ouroboros::self_referencing;
use std::fs::File;
use std::io::{self, Write};
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Mutex, PoisonError};

/// Binary data from Ruby. It is copied once and then shared by all readers.
#[magnus::wrap(class = "Gagarchive::Bytes", free_immediately, size)]
pub struct Bytes(Arc<[u8]>);

impl Bytes {
    pub fn new(ruby: &Ruby, data: Value) -> RbResult<Self> {
        let data = convert::bytes(RString::try_convert(data)?);
        // The collector cannot see this memory, so tell it.
        ruby.gc_adjust_memory_usage(data.len() as isize);
        Ok(Self(data.into()))
    }
    pub fn size(&self) -> usize {
        self.0.len()
    }
}

impl Drop for Bytes {
    fn drop(&mut self) {
        if let Ok(ruby) = Ruby::get() {
            ruby.gc_adjust_memory_usage(-(self.0.len() as isize));
        }
    }
}

/// A whole archive or index. Its length is fixed when it is opened.
#[derive(Clone)]
enum Source {
    Bytes(Arc<[u8]>),
    /// Read at explicit offsets. Threads and forked processes share the file
    /// without moving a position under each other.
    File(Arc<File>, u64),
    /// An IO object that only Ruby can read.
    Ruby(usize, u64),
}

/// How Ruby describes a source. Paths are opened without the VM lock.
enum Location {
    Path(FilePath),
    Source(Source),
}

impl Location {
    /// A path, Gagarchive::Bytes or the length of an IO object.
    fn new(ruby: &Ruby, number: usize, value: Value) -> RbResult<Option<Self>> {
        if value.is_nil() {
            return Ok(None);
        }
        let source = if let Ok(bytes) = <&Bytes>::try_convert(value) {
            Source::Bytes(Arc::clone(&bytes.0))
        } else if value.is_kind_of(ruby.class_integer()) {
            Source::Ruby(number, u64::try_convert(value)?)
        } else {
            return FilePath::try_convert(value).map(Self::Path).map(Some);
        };
        Ok(Some(Self::Source(source)))
    }

    fn open(self) -> Result<Source> {
        let path = match self {
            Self::Source(source) => return Ok(source),
            Self::Path(path) => path,
        };
        // Check before opening, which would block on a named pipe.
        let meta = path.metadata().map_err(unavailable("inspect archive"))?;
        if !meta.is_file() {
            let operation = "expected a regular archive or index file";
            return Err(Error::new(ErrorKind::Unsupported, operation));
        }
        let file = File::open(path).map_err(unavailable("open archive"))?;
        let meta = file.metadata().map_err(unavailable("stat archive file"))?;
        Ok(Source::File(Arc::new(file), meta.len()))
    }
}

impl Source {
    fn len(&self) -> u64 {
        match self {
            Self::Bytes(bytes) => bytes.len() as u64,
            Self::File(_, len) | Self::Ruby(_, len) => *len,
        }
    }

    /// Read what needs no help from Ruby. Return the number of the IO object
    /// for everything else.
    fn read(&self, offset: u64, buffer: &mut [u8]) -> Result<Option<usize>> {
        if offset
            .checked_add(buffer.len() as u64)
            .is_none_or(|end| end > self.len())
        {
            return Err(Error::new(ErrorKind::Unavailable, "bound source read"));
        }
        match self {
            Self::Bytes(bytes) => bytes[..].read_exact_at(offset, buffer)?,
            Self::File(file, _) => file
                .read_exact_at(buffer, offset)
                .map_err(unavailable("read archive file"))?,
            Self::Ruby(number, _) => return Ok(Some(*number)),
        }
        Ok(None)
    }
}

impl AsyncByteSource for Source {
    fn size(&self) -> u64 {
        self.len()
    }
    async fn read_range(&self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        let session = Session::current()?;
        session.pause().await;
        if let Some(number) = self.read(offset, buffer)? {
            let data = session.read(number, offset, buffer.len()).await;
            buffer.copy_from_slice(&data);
        }
        Ok(())
    }
    /// Called after each decoded chunk, however far the data expands.
    async fn checkpoint_async(&self) -> Result<()> {
        Session::current()?.pause().await;
        Ok(())
    }
}

struct Sources {
    archive: Option<Source>,
    index: Option<Source>,
    options: ReadOptions,
}

type Borrowed<'a> = gaga_core::Reader<'a, Source>;

/// A reader together with the sources it borrows. The root is parsed once.
#[self_referencing]
pub struct Opened {
    sources: Sources,
    #[borrows(sources)]
    #[covariant]
    reader: Borrowed<'this>,
}

fn missing() -> Error {
    Error::new(ErrorKind::Unsupported, "open a missing source")
}

type Building<'a> = std::pin::Pin<Box<dyn Future<Output = Result<Borrowed<'a>>> + Send + 'a>>;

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

/// Returns a Reader, or an Operation that becomes one.
pub fn open(
    ruby: &Ruby,
    archive: Value,
    index: Value,
    max_root_bytes: Option<u64>,
    max_output_bytes: Option<u64>,
    max_directory_bytes: Option<u64>,
) -> RbResult<Value> {
    let archive = Location::new(ruby, 0, archive)?;
    let index = Location::new(ruby, 1, index)?;
    let options = options(max_root_bytes, max_output_bytes, max_directory_bytes);
    run(ruby, |session| {
        Box::pin(async move {
            let sources = Sources {
                archive: archive.map(Location::open).transpose()?,
                index: index.map(Location::open).transpose()?,
                options,
            };
            let opened = Opened::try_new_async_send(sources, parse).await?;
            session.push(Item::Reader(opened));
            Ok(())
        })
    })
}

/// Operations share the sources and can outlive this handle.
#[magnus::wrap(class = "Gagarchive::Native::Reader", free_immediately)]
pub struct Reader(Mutex<Option<Arc<Opened>>>);

/// Hold back the most recent block until the caller confirms the digest.
struct Blocks {
    session: Arc<Session>,
    size: usize,
    block: Vec<u8>,
}

impl Write for Blocks {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.block.len() >= self.size {
            let block = std::mem::take(&mut self.block);
            self.block.reserve(block.len());
            self.session.push(Item::Block(block));
        }
        self.block.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Reader {
    pub fn new(opened: Opened) -> Self {
        Self(Mutex::new(Some(Arc::new(opened))))
    }

    fn opened(ruby: &Ruby, this: &Self) -> RbResult<Arc<Opened>> {
        this.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| closed(ruby, "reader"))
    }

    pub fn info(ruby: &Ruby, this: &Self) -> RbResult<Info> {
        Ok(convert::info(
            Self::opened(ruby, this)?.borrow_reader().info(),
        ))
    }
    pub fn pairing(ruby: &Ruby, this: &Self) -> RbResult<StaticSymbol> {
        let opened = Self::opened(ruby, this)?;
        Ok(ruby.sym_new(match opened.borrow_reader().pairing() {
            Pairing::Embedded => "embedded",
            Pairing::Unchecked => "unchecked",
            Pairing::Matched => "matched",
        }))
    }
    pub fn is_closed(ruby: &Ruby, this: &Self) -> bool {
        Self::opened(ruby, this).is_err()
    }
    pub fn close(&self) {
        // Other operations may still use the sources.
        let opened = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        drop(opened);
    }

    pub fn lookup(ruby: &Ruby, this: &Self, path: ArchivePath) -> RbResult<Value> {
        let opened = Self::opened(ruby, this)?;
        run(ruby, |session| {
            Box::pin(async move {
                let entry = opened.borrow_reader().lookup_async(&path.0).await?;
                session.push(Item::Entry(Box::new(entry)));
                Ok(())
            })
        })
    }

    /// Batches of entries. Entries read before a failure come first.
    pub fn entries(
        ruby: &Ruby,
        this: &Self,
        directory: ArchivePath,
        size: usize,
    ) -> RbResult<Operation> {
        let opened = Self::opened(ruby, this)?;
        Ok(Operation::new(|session| {
            Box::pin(async move {
                let mut entries = opened.borrow_reader().entries(&directory.0)?;
                loop {
                    let mut batch = Vec::new();
                    let mut end = None;
                    while batch.len() < size && end.is_none() {
                        match entries.next_async().await {
                            Some(Ok(entry)) => batch.push(entry),
                            Some(Err(error)) => end = Some(Err(error)),
                            None => end = Some(Ok(())),
                        }
                    }
                    if !batch.is_empty() {
                        session.send(Item::Entries(batch)).await;
                    }
                    if let Some(result) = end {
                        return result;
                    }
                }
            })
        }))
    }

    /// Blocks of about `size` bytes. With `entry`, the entry comes first, but
    /// only if there is a file to read.
    pub fn blocks(
        ruby: &Ruby,
        this: &Self,
        path: ArchivePath,
        size: usize,
        entry: bool,
    ) -> RbResult<Operation> {
        let opened = Self::opened(ruby, this)?;
        Ok(Operation::new(|session| {
            Box::pin(async move {
                let reader = opened.borrow_reader();
                if entry {
                    let entry = reader.lookup_async(&path.0).await?;
                    if entry.kind == EntryKind::File && reader.pairing() != Pairing::Unchecked {
                        session.send(Item::Entry(Box::new(entry))).await;
                    }
                }
                let mut blocks = Blocks {
                    session: Arc::clone(&session),
                    size,
                    block: Vec::new(),
                };
                reader.read_to_async(&path.0, &mut blocks).await?;
                // The digest has been checked. Release the withheld block.
                if !blocks.block.is_empty() {
                    session.push(Item::Block(blocks.block));
                }
                Ok(())
            })
        }))
    }

    pub fn verify(ruby: &Ruby, this: &Self) -> RbResult<Value> {
        let opened = Self::opened(ruby, this)?;
        run(ruby, |session| {
            Box::pin(async move {
                opened.borrow_reader().verify_async().await?;
                session.push(Item::Verified);
                Ok(())
            })
        })
    }

    /// The library offers this check to synchronous sources only. Parse the
    /// small root again on a thread that can wait for Ruby.
    pub fn verify_index(ruby: &Ruby, this: &Self) -> RbResult<Task> {
        let opened = Self::opened(ruby, this)?;
        Task::exchange(move |exchange| {
            let Sources {
                archive,
                index,
                options,
            } = opened.borrow_sources();
            let blocking = |source: &Source| Blocking(source.clone(), Arc::clone(exchange));
            let archive = archive.as_ref().map(blocking);
            let index = index.as_ref().map(blocking);
            use gaga_core::Reader;
            match (&archive, &index) {
                (Some(archive), Some(index)) => Reader::open_pair(archive, index, *options),
                (Some(source), None) => Reader::open(source, *options),
                (_, Some(source)) => Reader::open_index(source, *options),
                (None, None) => return Err(missing()),
            }?
            .verify_index()
        })
        .or_raise(ruby)
    }
}

struct Blocking(Source, Arc<Exchange>);

impl ByteSource for Blocking {
    fn byte_len(&self) -> u64 {
        self.0.len()
    }
    fn read_exact_at(&self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        self.1.check()?;
        if let Some(source) = self.0.read(offset, buffer)? {
            let length = buffer.len();
            let data = self.1.call(Request::Read {
                source,
                offset,
                length,
            })?;
            if data.len() != length {
                let operation = "read complete range from IO object";
                return Err(Error::new(ErrorKind::Unavailable, operation));
            }
            buffer.copy_from_slice(&data);
        }
        Ok(())
    }
}
