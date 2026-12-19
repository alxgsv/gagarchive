//! Sequential writing on a thread of its own. See src/node/writer.ts.

use crate::errors::{raise, stopped, unavailable};
use crate::reader::Columns;
use crate::session::Session;
use crate::types::{self, ArchiveInfo};
use gaga_core::{Codec, EntryMetadata, Error, ErrorKind, Result, WriteOptions};
use gaga_js_common::Batch;
use napi::Env;
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError, mpsc};
use std::thread;
use tempfile::{NamedTempFile, SpooledTempFile};
use tokio::sync::oneshot;

/// Index pages and descriptors move to unnamed temporary files above this size.
const SPOOL: usize = 8 << 20;
const BUFFER: usize = 64 << 10;

type Calls = gaga_js_common::Session;

/// The object that receives or provides the data of a request.
const ARCHIVE: u32 = 0;
const INDEX: u32 = 1;
const INPUT: u32 = 2;

/// An output stream in JavaScript. A write returns once it has been taken.
struct Remote {
    calls: Calls,
    target: u32,
}

impl Write for Remote {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.calls
            .wait(self.target, 0, Some(bytes.to_vec()))
            .map_err(io::Error::other)?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type Sink = BufWriter<Box<dyn Write + Send>>;

/// Parts of an input in JavaScript. They can have any size.
struct Input {
    calls: Calls,
    part: Vec<u8>,
    used: usize,
}

impl Read for Input {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.used == self.part.len() {
            let part = self.calls.wait(INPUT, BUFFER as u32, None);
            match part.map_err(io::Error::other)? {
                Some(part) => (self.part, self.used) = (part, 0),
                None => return Ok(0),
            }
        }
        let n = (&self.part[self.used..]).read(buffer)?;
        self.used += n;
        Ok(n)
    }
}

/// A path is staged beside its destination and appears only once complete.
struct Staged {
    file: NamedTempFile,
    path: PathBuf,
}

impl Staged {
    fn new(path: PathBuf) -> Result<(Self, Box<dyn Write + Send>)> {
        match path.symlink_metadata() {
            Ok(_) => {
                let operation = "destination already exists";
                return Err(Error::new(ErrorKind::AlreadyExists, operation));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(unavailable("inspect destination")(e)),
        }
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
        Ok((Self { file, path }, Box::new(sink)))
    }

    fn publish(self) -> Result<()> {
        let sync = File::sync_all(self.file.as_file());
        sync.map_err(unavailable("sync archive output"))?;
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

impl Active {
    /// Without a path, an output belongs to JavaScript.
    fn new(
        calls: &Calls,
        archive: Option<String>,
        index: Option<Option<String>>,
        options: WriteOptions,
    ) -> Result<Self> {
        let mut staged = Vec::new();
        let mut open = |target, path: Option<String>| {
            let calls = calls.clone();
            let sink: Box<dyn Write + Send> = match path {
                Some(path) => {
                    let (file, sink) = Staged::new(path.into())?;
                    staged.push(file);
                    sink
                }
                None => Box::new(Remote { calls, target }),
            };
            Ok(BufWriter::with_capacity(BUFFER, sink))
        };
        let archive = open(ARCHIVE, archive)?;
        let index = index.map(|index| open(INDEX, index)).transpose()?;
        let spool = || SpooledTempFile::new(SPOOL);
        let mut writer = gaga_core::Writer::with_spools(archive, options, spool(), spool())?;
        let calls = calls.clone();
        writer.set_cancel_check(move || calls.check().is_err());
        Ok(Self {
            writer,
            index,
            staged,
        })
    }

    fn finish(self) -> Result<gaga_core::ArchiveInfo> {
        let info = match self.index {
            Some(index) => self.writer.finish_with_index(index),
            None => self.writer.finish(),
        }?;
        for file in self.staged {
            file.publish()?;
        }
        Ok(info)
    }
}

type Command = Box<dyn FnOnce(&mut Option<Active>) + Send>;

/// Dropping this abandons unfinished output and ends the thread.
#[napi]
pub struct Writer {
    commands: Mutex<Option<mpsc::Sender<Command>>>,
    id: [u8; 16],
}

#[napi(object)]
pub struct WriterOptions {
    pub archive_id: Option<Uint8Array>,
    pub page_size: Option<u32>,
    pub zstd_level: Option<i32>,
}

/// Outputs without a path belong to JavaScript, the archive as target 0 and
/// the index as target 1 of all requests.
#[napi]
pub fn open_writer<'env>(
    env: &'env Env,
    session: &Session,
    archive: Option<String>,
    with_index: bool,
    index: Option<String>,
    options: WriterOptions,
) -> napi::Result<PromiseRaw<'env, Writer>> {
    let default = WriteOptions::default();
    let id = options.archive_id.map(|id| <[u8; 16]>::try_from(&id[..]));
    let options = WriteOptions {
        archive_id: id
            .transpose()
            .map_err(|_| raise(Error::new(ErrorKind::Malformed, "check UUIDv4")))?,
        page_size: options.page_size.map_or(default.page_size, |n| n as usize),
        zstd_level: options.zstd_level.unwrap_or(default.zstd_level),
    };
    let calls = session.calls.clone();
    let index = with_index.then_some(index);
    let (opened, result) = oneshot::channel();
    thread::Builder::new()
        .name("gagarchive writer".into())
        .spawn(move || {
            let (mut active, writer) = match Active::new(&calls, archive, index, options) {
                Ok(active) => {
                    let (commands, received) = mpsc::channel::<Command>();
                    let id = active.writer.archive_id();
                    (Some(active), Ok((commands, id, received)))
                }
                Err(error) => (None, Err(error)),
            };
            let received = writer.map(|(commands, id, received)| {
                let writer = Writer {
                    commands: Mutex::new(Some(commands)),
                    id,
                };
                (writer, received)
            });
            match received {
                Err(error) => {
                    let _ = opened.send(Err(error));
                }
                Ok((writer, received)) => {
                    let _ = opened.send(Ok(writer));
                    for command in received {
                        command(&mut active);
                    }
                }
            }
        })
        .map_err(|cause| raise(unavailable("start a thread")(cause)))?;
    env.spawn_future(async {
        let writer = result.await.unwrap_or_else(|_| Err(stopped()));
        writer.map_err(raise)
    })
}

#[napi(object, object_from_js = false)]
pub struct WritePosition {
    pub archive_offset: u64,
    pub entry_count: u64,
    pub page_count: u64,
    pub page_bytes: u64,
    pub descriptor_bytes: u64,
}

fn metadata(mode: Option<u16>, mtime_ns: Option<BigInt>) -> napi::Result<EntryMetadata> {
    let mtime_ns = mtime_ns.map(|time| match time.get_i64() {
        (time, true) => Ok(time),
        _ => Err(raise(Error::new(
            ErrorKind::Malformed,
            "check entry metadata",
        ))),
    });
    Ok(EntryMetadata {
        mode,
        mtime_ns: mtime_ns.transpose()?,
    })
}

impl Writer {
    /// Queue work for the writer's thread and wait without one.
    fn send<'env, T: Send + 'static, R: ToNapiValue + Send + 'static>(
        &self,
        env: &'env Env,
        work: impl FnOnce(&mut Option<Active>) -> Result<T> + Send + 'static,
        convert: impl FnOnce(T) -> R + Send + 'static,
    ) -> napi::Result<PromiseRaw<'env, R>> {
        let (done, result) = oneshot::channel();
        let command: Command = Box::new(move |active| {
            let _ = done.send(work(active));
        });
        let commands = self.commands.lock().unwrap_or_else(PoisonError::into_inner);
        // A failure drops the command, and its sender reports that below.
        if let Some(commands) = &*commands {
            let _ = commands.send(command);
        }
        env.spawn_future(async {
            let result = result.await.unwrap_or_else(|_| Err(stopped()));
            result.map(convert).map_err(raise)
        })
    }
}

fn active(state: &mut Option<Active>) -> Result<&mut Active> {
    state.as_mut().ok_or_else(stopped)
}

fn column(entry: gaga_core::Entry) -> Columns {
    Batch::one(&entry).into()
}

#[napi]
impl Writer {
    #[napi]
    pub fn id(&self) -> String {
        types::uuid(&self.id)
    }

    /// Without data, parts of the input are requested as target 2.
    #[napi]
    #[allow(clippy::too_many_arguments)]
    pub fn add_file<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        path: String,
        data: Option<Uint8Array>,
        compress: bool,
        mode: Option<u16>,
        mtime_ns: Option<BigInt>,
    ) -> napi::Result<PromiseRaw<'env, Columns>> {
        let metadata = metadata(mode, mtime_ns)?;
        let codec = match compress {
            true => Codec::Zstandard,
            false => Codec::Store,
        };
        let calls = session.calls.clone();
        let data = data.map(|data| data.to_vec());
        let work = move |state: &mut Option<Active>| {
            let writer = &mut active(state)?.writer;
            match data {
                Some(data) => writer.add_file(&path, metadata, codec, &data[..]),
                None => {
                    let (part, used) = (Vec::new(), 0);
                    writer.add_file(&path, metadata, codec, Input { calls, part, used })
                }
            }
        };
        self.send(env, work, column)
    }

    #[napi]
    pub fn add_directory<'env>(
        &self,
        env: &'env Env,
        path: String,
        mode: Option<u16>,
        mtime_ns: Option<BigInt>,
    ) -> napi::Result<PromiseRaw<'env, Columns>> {
        let metadata = metadata(mode, mtime_ns)?;
        let work =
            move |state: &mut Option<Active>| active(state)?.writer.add_directory(&path, metadata);
        self.send(env, work, column)
    }

    #[napi]
    pub fn checkpoint<'env>(
        &self,
        env: &'env Env,
    ) -> napi::Result<PromiseRaw<'env, WritePosition>> {
        let work = |state: &mut Option<Active>| active(state)?.writer.checkpoint();
        self.send(env, work, |position| WritePosition {
            archive_offset: position.archive_offset,
            entry_count: position.entry_count,
            page_count: position.page_count,
            page_bytes: position.page_bytes,
            descriptor_bytes: position.descriptor_bytes,
        })
    }

    /// Complete the outputs. Staged paths are published archive first.
    #[napi]
    pub fn finish<'env>(&self, env: &'env Env) -> napi::Result<PromiseRaw<'env, ArchiveInfo>> {
        let work = |state: &mut Option<Active>| state.take().ok_or_else(stopped)?.finish();
        self.send(env, work, ArchiveInfo::from)
    }

    /// Abandon unfinished output and wait until staged files are gone.
    #[napi]
    pub fn close<'env>(&self, env: &'env Env) -> napi::Result<PromiseRaw<'env, ()>> {
        let closed = self.send(
            env,
            |state| {
                drop(state.take());
                Ok(())
            },
            |()| (),
        );
        *self.commands.lock().unwrap_or_else(PoisonError::into_inner) = None;
        closed
    }
}
