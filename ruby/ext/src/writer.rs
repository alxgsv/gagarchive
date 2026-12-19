//! Sequential writer of the Format API.

use crate::convert::{self, ArchivePath, FilePath, argument, parse_uuid, uuid};
use crate::entries::Entry;
use crate::errors::{OrRaise, RbResult, busy, closed, raise, unavailable};
use crate::fork::{Home, Process};
use crate::gvl;
use crate::task::{Exchange, Request, Task};
use gaga_core::{Codec, EntryMetadata, Error, ErrorKind, Result, WriteOptions};
use magnus::{RString, Ruby, Symbol, TryConvert, Value, value::ReprValue};
use std::fs::File;
use std::io::{self, BufWriter, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use tempfile::{NamedTempFile, SpooledTempFile};

/// Bytes exchanged with a Ruby IO object in one call.
pub const BLOCK: usize = 256 << 10;

/// Giving up the VM lock can cost more than hashing a small file.
const SMALL: usize = 16 << 10;

/// Index pages and descriptors move to unnamed temporary files above this size.
const SPOOL: usize = 8 << 20;

/// Output for IO objects. Only Ruby can write to them. Work on the calling
/// thread leaves its output here until it returns. Work on a native thread
/// waits for Ruby whenever a block is full.
#[derive(Default)]
struct Pipe(Mutex<PipeState>);

#[derive(Default)]
struct PipeState {
    /// The connection of the native thread that uses the writer now.
    exchange: Option<Arc<Exchange>>,
    blocks: [Vec<u8>; 2],
}

impl Pipe {
    fn state(&self) -> MutexGuard<'_, PipeState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn exchange(&self) -> Option<Arc<Exchange>> {
        self.state().exchange.clone()
    }
    fn is_cancelled(&self) -> bool {
        self.exchange().is_some_and(|e| e.is_cancelled())
    }

    /// Take the waiting output if there is at least `size` of it.
    fn take(&self, sink: usize, size: usize) -> Option<Vec<u8>> {
        let block = &mut self.state().blocks[sink];
        (!block.is_empty() && block.len() >= size).then(|| std::mem::take(block))
    }

    /// Let Ruby write the waiting output if a native thread can wait for it.
    fn send(&self, sink: usize, size: usize, flush: bool) -> io::Result<()> {
        let Some(exchange) = self.exchange() else {
            return Ok(());
        };
        let call = |request| exchange.call(request).map_err(io::Error::other);
        if let Some(data) = self.take(sink, size) {
            call(Request::Write { sink, data })?;
        }
        if flush {
            call(Request::Flush { sink })?;
        }
        Ok(())
    }
}

enum Sink {
    Path(BufWriter<File>),
    Ruby(usize, Arc<Pipe>),
}

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Self::Path(file) => file.write(bytes),
            Self::Ruby(sink, pipe) => {
                pipe.state().blocks[*sink].extend_from_slice(bytes);
                pipe.send(*sink, BLOCK, false)?;
                Ok(bytes.len())
            }
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Path(file) => file.flush(),
            Self::Ruby(sink, pipe) => pipe.send(*sink, 0, true),
        }
    }
}

/// A path is staged beside its destination and appears only once complete.
struct Staged {
    file: NamedTempFile,
    path: PathBuf,
}

impl Staged {
    fn new(path: PathBuf) -> Result<(Self, Sink)> {
        Self::require_free(&path)?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let file = NamedTempFile::with_prefix_in(".gaga-", parent)
            .map_err(unavailable("stage archive output"))?;
        let sink = file
            .as_file()
            .try_clone()
            .map_err(unavailable("stage archive output"))?;
        Ok((Self { file, path }, Sink::Path(BufWriter::new(sink))))
    }

    fn require_free(path: &Path) -> Result<()> {
        match path.symlink_metadata() {
            Ok(_) => Err(Error::new(
                ErrorKind::AlreadyExists,
                "destination already exists",
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(unavailable("inspect destination")(e)),
        }
    }

    fn publish(self) -> Result<()> {
        self.file
            .as_file()
            .sync_all()
            .map_err(unavailable("sync archive output"))?;
        self.file
            .persist_noclobber(self.path)
            .map_err(|e| unavailable("publish archive output")(e.error))?;
        Ok(())
    }
}

struct Active {
    writer: gaga_core::Writer<Sink, SpooledTempFile>,
    index: Option<Sink>,
    // The archive precedes its index.
    staged: Vec<Staged>,
}

enum State {
    Open(Box<Home<Active>>),
    /// Native code is using the writer. With `closing`, it ends with that.
    Busy {
        closing: bool,
    },
    Closed,
}

struct Shared {
    state: Mutex<State>,
    /// Signals the end of `Busy`.
    changed: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn is_closing(&self) -> bool {
        matches!(*self.state(), State::Busy { closing: true })
    }
    fn wait_until_idle(&self) {
        let mut state = self.state();
        while matches!(*state, State::Busy { .. }) {
            let woken = self.changed.wait(state);
            state = woken.unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Exclusive use of an open writer, which is put back afterwards.
struct Lease {
    shared: Arc<Shared>,
    pipe: Arc<Pipe>,
    active: Option<Box<Home<Active>>>,
}

impl Lease {
    fn get(&mut self) -> Result<&mut Active> {
        self.active.as_mut().ok_or_else(abandoned)?.get()
    }
    /// The writer will be closed afterwards.
    fn take(&mut self) -> Result<Active> {
        self.active.take().ok_or_else(abandoned)?.take()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = self.shared.state();
        if matches!(*state, State::Busy { closing: true }) {
            drop(state);
            // This removes the staged files. It needs no lock.
            drop(self.active.take());
            state = self.shared.state();
        }
        // Whoever uses the writer next has another connection or none.
        self.pipe.state().exchange = None;
        *state = self.active.take().map_or(State::Closed, State::Open);
        drop(state);
        self.shared.changed.notify_all();
    }
}

fn abandoned() -> Error {
    Error::new(ErrorKind::Unavailable, "use an abandoned writer")
}

#[magnus::wrap(class = "Gagarchive::Native::Writer", free_immediately)]
pub struct Writer {
    /// Checked before any lock, which a thread of the parent may have held.
    process: Process,
    shared: Arc<Shared>,
    /// Whether a method of the Ruby class is using the writer. It lasts longer
    /// than `Busy`, because Ruby reads the input and writes the output.
    entered: AtomicBool,
    pipe: Arc<Pipe>,
    archive_id: String,
}

/// Input for a file that is too large to compress in one go.
struct Incoming {
    exchange: Arc<Exchange>,
    block: Cursor<Vec<u8>>,
    ended: bool,
}

impl Read for Incoming {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if !self.ended && self.block.position() == self.block.get_ref().len() as u64 {
            let request = Request::Read {
                source: 0,
                offset: 0,
                length: BLOCK,
            };
            let data = self.exchange.call(request).map_err(io::Error::other)?;
            self.ended = data.is_empty();
            self.block = Cursor::new(data);
        }
        self.block.read(out)
    }
}

fn codec(ruby: &Ruby, name: Symbol) -> RbResult<Codec> {
    match &*name.name()? {
        "store" => Ok(Codec::Store),
        "zstd" => Ok(Codec::Zstandard),
        _ => Err(argument(ruby, "codec must be :store or :zstd")),
    }
}

enum Destination {
    Path(FilePath),
    Ruby,
}

impl Destination {
    /// A path, or true for an IO object.
    fn new(ruby: &Ruby, value: Value) -> RbResult<Self> {
        if value.equal(ruby.qtrue())? {
            return Ok(Self::Ruby);
        }
        FilePath::try_convert(value).map(Self::Path)
    }

    fn open(self, sink: usize, pipe: &Arc<Pipe>, staged: &mut Vec<Staged>) -> Result<Sink> {
        match self {
            Self::Ruby => Ok(Sink::Ruby(sink, Arc::clone(pipe))),
            Self::Path(path) => {
                let (file, sink) = Staged::new(path)?;
                staged.push(file);
                Ok(sink)
            }
        }
    }
}

impl Writer {
    pub fn new(
        ruby: &Ruby,
        archive: Value,
        index: Value,
        archive_id: Option<String>,
        page_size: Option<usize>,
        zstd_level: Option<i32>,
    ) -> RbResult<Self> {
        let default = WriteOptions::default();
        let options = WriteOptions {
            archive_id: archive_id.map(|id| parse_uuid(ruby, &id)).transpose()?,
            page_size: page_size.unwrap_or(default.page_size),
            zstd_level: zstd_level.unwrap_or(default.zstd_level),
        };
        let archive = Destination::new(ruby, archive)?;
        let index = match index.is_nil() {
            true => None,
            false => Some(Destination::new(ruby, index)?),
        };
        let pipe = Arc::<Pipe>::default();
        let active = gvl::brief(ruby, || {
            let mut staged = Vec::new();
            let sink = archive.open(0, &pipe, &mut staged)?;
            let index = index
                .map(|index| index.open(1, &pipe, &mut staged))
                .transpose()?;
            let spool = || SpooledTempFile::new(SPOOL);
            let mut writer = gaga_core::Writer::with_spools(sink, options, spool(), spool())?;
            let cancel = Arc::clone(&pipe);
            writer.set_cancel_check(move || cancel.is_cancelled());
            Ok(Active {
                writer,
                index,
                staged,
            })
        })?
        .or_raise(ruby)?;
        Ok(Self {
            archive_id: uuid(active.writer.archive_id()),
            process: Process::current(),
            shared: Arc::new(Shared {
                state: Mutex::new(State::Open(Box::new(Home::new(active)))),
                changed: Condvar::new(),
            }),
            entered: AtomicBool::new(false),
            pipe,
        })
    }

    pub fn archive_id(&self) -> &str {
        &self.archive_id
    }

    fn lease(&self, ruby: &Ruby) -> RbResult<Lease> {
        self.process.require().or_raise(ruby)?;
        let mut state = self.shared.state();
        let active = match std::mem::replace(&mut *state, State::Busy { closing: false }) {
            State::Open(active) => active,
            State::Busy { closing } => {
                *state = State::Busy { closing };
                drop(state);
                return Err(busy(ruby, "writer"));
            }
            State::Closed => {
                *state = State::Closed;
                drop(state);
                return Err(closed(ruby, "writer"));
            }
        };
        drop(state);
        Ok(Lease {
            shared: Arc::clone(&self.shared),
            pipe: Arc::clone(&self.pipe),
            active: Some(active),
        })
    }

    pub fn is_closed(&self) -> bool {
        !self.process.is_current()
            || matches!(
                *self.shared.state(),
                State::Closed | State::Busy { closing: true }
            )
    }

    /// Refuse everybody else until `leave`. Return true.
    pub fn enter(ruby: &Ruby, this: &Self) -> RbResult<bool> {
        this.lease(ruby)?;
        match this.entered.swap(true, Ordering::Relaxed) {
            true => Err(busy(ruby, "writer")),
            false => Ok(true),
        }
    }
    pub fn leave(&self) {
        self.entered.store(false, Ordering::Relaxed);
    }

    /// Reject unsuitable arguments before the input is read. An error of
    /// gaga-core comes too late for that and ends the archive.
    pub fn check(
        ruby: &Ruby,
        path: ArchivePath,
        codec: Symbol,
        mode: Option<u16>,
        mtime_ns: Option<i64>,
    ) -> RbResult<()> {
        self::codec(ruby, codec)?;
        // The format has nine permission bits and a time that means "unknown".
        if mode.is_some_and(|mode| mode > 0o777) || mtime_ns == Some(i64::MIN) {
            let error = Error::new(ErrorKind::Malformed, "check entry metadata");
            return Err(raise(ruby, error));
        }
        convert::check_path(ruby, path)
    }

    /// Add a directory or a file with little data on the calling thread.
    pub fn add(
        ruby: &Ruby,
        this: &Self,
        path: ArchivePath,
        data: Option<RString>,
        codec: Symbol,
        mode: Option<u16>,
        mtime_ns: Option<i64>,
    ) -> RbResult<Entry> {
        let codec = self::codec(ruby, codec)?;
        let metadata = EntryMetadata { mode, mtime_ns };
        let data = data.map(convert::bytes);
        let size = data.as_ref().map_or(0, Vec::len);
        let mut lease = this.lease(ruby)?;
        let mut work = || {
            let writer = &mut lease.get()?.writer;
            match &data {
                Some(data) => writer.add_file(&path.0, metadata, codec, &data[..]),
                None => writer.add_directory(&path.0, metadata),
            }
        };
        let result = match size < SMALL {
            true => work(),
            false => gvl::brief(ruby, work)?,
        };
        result.map(Entry).or_raise(ruby)
    }

    fn start<T: magnus::IntoValue + Send + 'static>(
        &self,
        ruby: &Ruby,
        work: impl FnOnce(&mut Lease, &Arc<Exchange>) -> Result<T> + Send + 'static,
    ) -> RbResult<Task> {
        let mut lease = self.lease(ruby)?;
        Task::exchange(move |exchange| {
            lease.pipe.state().exchange = Some(Arc::clone(exchange));
            // `close` cancels the exchange unless it came before this line.
            if lease.shared.is_closing() {
                exchange.cancel();
            }
            // Errors of the outputs hide that they were cancelled.
            work(&mut lease, exchange).map_err(|error| exchange.check().err().unwrap_or(error))
        })
        .or_raise(ruby)
    }

    /// Add a file that starts with `data` and continues with an IO object.
    pub fn add_stream(
        ruby: &Ruby,
        this: &Self,
        path: ArchivePath,
        data: RString,
        codec: Symbol,
        mode: Option<u16>,
        mtime_ns: Option<i64>,
    ) -> RbResult<Task> {
        let codec = self::codec(ruby, codec)?;
        let metadata = EntryMetadata { mode, mtime_ns };
        let block = Cursor::new(convert::bytes(data));
        this.start(ruby, move |lease, exchange| {
            let mut input = Incoming {
                exchange: Arc::clone(exchange),
                block,
                ended: false,
            };
            let writer = &mut lease.get()?.writer;
            writer
                .add_file(&path.0, metadata, codec, &mut input)
                .map(Entry)
        })
    }

    pub fn checkpoint(ruby: &Ruby, this: &Self) -> RbResult<Task> {
        this.start(ruby, |lease, _| {
            lease.get()?.writer.checkpoint().map(convert::position)
        })
    }

    /// Complete the outputs. Staged paths are published archive first.
    pub fn finish(ruby: &Ruby, this: &Self) -> RbResult<Task> {
        this.start(ruby, |lease, exchange| {
            let Active {
                writer,
                index,
                staged,
            } = lease.take()?;
            let info = match index {
                Some(index) => writer.finish_with_index(index),
                None => writer.finish(),
            }?;
            exchange.check()?;
            for file in staged {
                file.publish()?;
            }
            Ok(convert::info(&info))
        })
    }

    /// Output for an IO object, once there is enough for one call.
    pub fn output(ruby: &Ruby, this: &Self, sink: usize) -> Option<RString> {
        let block = this.pipe.take(sink, BLOCK)?;
        Some(ruby.str_from_slice(&block))
    }

    /// Abandon unfinished output. Bytes already sent to an IO object remain.
    /// In a child process this leaves the files of the parent alone.
    pub fn close(ruby: &Ruby, this: &Self) -> RbResult<()> {
        if !this.process.is_current() {
            return Ok(());
        }
        let mut state = this.shared.state();
        if let State::Busy { closing } = &mut *state {
            // Another thread is using the writer. Stop it and wait until the
            // files are gone, which needs no help from Ruby. They also go if
            // an interrupt ends the wait.
            *closing = true;
            drop(state);
            if let Some(exchange) = this.pipe.exchange() {
                exchange.cancel();
            }
            return gvl::brief(ruby, || this.shared.wait_until_idle());
        }
        let previous = std::mem::replace(&mut *state, State::Closed);
        drop(state);
        gvl::brief(ruby, || drop(previous))
    }
}
