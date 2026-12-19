//! Byte sources and sinks backed by paths, Python bytes or file objects.

use crate::errors::{attached, detached, poll};
use gaga_core::{ByteSource, Error, ErrorKind, FileSource, Result};
use pyo3::exceptions::{PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::pybacked::PyBackedBytes;
use pyo3::sync::MutexExt;
use pyo3::types::{PyByteArray, PyBytes, PyMemoryView, PyString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::thread::{self, ThreadId};

/// Bytes exchanged with a Python file object in one call.
pub const BLOCK: usize = 256 << 10;

pub fn unavailable(operation: &'static str) -> impl FnOnce(io::Error) -> Error {
    move |cause| {
        let kind = match cause.kind() {
            io::ErrorKind::AlreadyExists => ErrorKind::AlreadyExists,
            io::ErrorKind::StorageFull => ErrorKind::ResourceLimit,
            _ => ErrorKind::Unavailable,
        };
        Error::new(kind, operation).with_source(cause)
    }
}

pub fn path(value: &Bound<'_, PyAny>) -> PyResult<Option<PathBuf>> {
    if value.is_instance_of::<PyString>() || value.hasattr("__fspath__")? {
        return value.extract().map(Some);
    }
    Ok(None)
}

/// Borrow immutable bytes. Copy the mutable buffer types once.
pub fn buffer(value: &Bound<'_, PyAny>) -> PyResult<Option<PyBackedBytes>> {
    if value.is_instance_of::<PyBytes>() || value.is_instance_of::<PyByteArray>() {
        return Ok(Some(value.extract()?));
    }
    if value.is_instance_of::<PyMemoryView>() {
        return Ok(Some(value.call_method0("tobytes")?.extract()?));
    }
    Ok(None)
}

fn require(value: &Bound<'_, PyAny>, methods: &[&str], message: &'static str) -> PyResult<()> {
    for name in methods {
        if !value.hasattr(*name)? {
            return Err(PyTypeError::new_err(message));
        }
    }
    Ok(())
}

/// Call read(size) and require between zero and size bytes.
fn read(file: &Bound<'_, PyAny>, size: usize) -> PyResult<PyBackedBytes> {
    let data = file.call_method1("read", (size,))?;
    let data = buffer(&data)?.ok_or_else(|| {
        PyTypeError::new_err(
            "read() must return bytes. Open the file in binary mode without O_NONBLOCK",
        )
    })?;
    if data.len() > size {
        return Err(PyValueError::new_err(
            "read() returned more bytes than requested",
        ));
    }
    Ok(data)
}

pub enum Source {
    Bytes(PyBackedBytes),
    Path(FileSource),
    File(SeekableFile),
}

impl Source {
    pub fn new(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        if let Some(path) = path(value)? {
            return detached(value.py(), || {
                // Check before opening, which would block on a named pipe.
                let meta = path.metadata().map_err(unavailable("inspect archive"))?;
                if !meta.is_file() {
                    return Err(Error::new(
                        ErrorKind::Unsupported,
                        "expected a regular archive or index file",
                    ));
                }
                let file = File::open(path).map_err(unavailable("open archive"))?;
                FileSource::new(file).map(Self::Path)
            });
        }
        if let Some(bytes) = buffer(value)? {
            return Ok(Self::Bytes(bytes));
        }
        SeekableFile::new(value).map(Self::File)
    }
}

impl ByteSource for Source {
    fn byte_len(&self) -> u64 {
        match self {
            Self::Bytes(bytes) => bytes.len() as u64,
            Self::Path(file) => file.byte_len(),
            Self::File(file) => file.len,
        }
    }

    fn read_exact_at(&self, offset: u64, out: &mut [u8]) -> Result<()> {
        poll()?;
        match self {
            Self::Bytes(bytes) => bytes[..].read_exact_at(offset, out),
            Self::Path(file) => file.read_exact_at(offset, out),
            Self::File(file) => file.read_exact_at(offset, out),
        }
    }
}

/// A borrowed binary file object. Its length is fixed when it is opened.
pub struct SeekableFile {
    file: Py<PyAny>,
    len: u64,
    // Keep each seek together with its reads. Wait for it without the GIL,
    // because the holder may need the GIL to finish.
    position: Mutex<()>,
    // The thread that holds the position.
    holder: Mutex<Option<ThreadId>>,
}

/// Marks this thread as the holder of the file position.
struct Turn<'a>(&'a SeekableFile);

impl<'a> Turn<'a> {
    fn start(file: &'a SeekableFile) -> Self {
        file.set_holder(Some(thread::current().id()));
        Self(file)
    }
}
impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.0.set_holder(None);
    }
}

impl SeekableFile {
    fn new(file: &Bound<'_, PyAny>) -> PyResult<Self> {
        require(
            file,
            &["read", "seek", "tell"],
            "expected a path, bytes or a seekable binary file object",
        )?;
        file.call_method1("seek", (0, 2))?;
        Ok(Self {
            len: file.call_method0("tell")?.extract()?,
            file: file.clone().unbind(),
            position: Mutex::new(()),
            holder: Mutex::new(None),
        })
    }

    fn set_holder(&self, holder: Option<ThreadId>) {
        *self.holder.lock().unwrap_or_else(PoisonError::into_inner) = holder;
    }

    /// A callback of this file that reads the same archive would wait for
    /// itself. If it did not, it would move the position under the outer read.
    fn reject_reentry(&self) -> PyResult<()> {
        let holder = *self.holder.lock().unwrap_or_else(PoisonError::into_inner);
        if holder == Some(thread::current().id()) {
            return Err(PyRuntimeError::new_err(
                "file object used its own reader during a read",
            ));
        }
        Ok(())
    }

    fn read_exact_at(&self, offset: u64, out: &mut [u8]) -> Result<()> {
        let short = || {
            Error::new(
                ErrorKind::Unavailable,
                "read complete range from file object",
            )
        };
        if offset
            .checked_add(out.len() as u64)
            .is_none_or(|end| end > self.len)
        {
            return Err(short());
        }
        let complete = attached("read from file object", |py| {
            self.reject_reentry()?;
            let _guard = self
                .position
                .lock_py_attached(py)
                .unwrap_or_else(PoisonError::into_inner);
            let _turn = Turn::start(self);
            let file = self.file.bind(py);
            file.call_method1("seek", (offset,))?;
            let mut filled = 0;
            while filled < out.len() {
                let data = read(file, out.len() - filled)?;
                if data.is_empty() {
                    return Ok(false);
                }
                out[filled..filled + data.len()].copy_from_slice(&data);
                filled += data.len();
            }
            Ok(true)
        })?;
        if complete { Ok(()) } else { Err(short()) }
    }
}

fn io_error(error: Error) -> io::Error {
    io::Error::other(error)
}

/// One file's contents for the writer.
pub enum Input {
    Bytes(io::Cursor<PyBackedBytes>),
    File {
        file: Py<PyAny>,
        block: io::Cursor<PyBackedBytes>,
    },
}

impl Input {
    pub fn new(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        if let Some(bytes) = buffer(value)? {
            return Ok(Self::Bytes(io::Cursor::new(bytes)));
        }
        require(
            value,
            &["read"],
            "expected bytes or a readable binary file object",
        )?;
        Ok(Self::File {
            file: value.clone().unbind(),
            block: io::Cursor::new(PyBytes::new(value.py(), b"").into()),
        })
    }
}

impl Read for Input {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Bytes(bytes) => bytes.read(out),
            Self::File { file, block } => {
                if block.position() == block.get_ref().len() as u64 {
                    let data = attached("read from file object", |py| read(file.bind(py), BLOCK))
                        .map_err(io_error)?;
                    *block = io::Cursor::new(data);
                }
                block.read(out)
            }
        }
    }
}

/// Decoded bytes in memory. One compressed block can expand to gigabytes, so
/// reading the source does not check for signals often enough.
#[derive(Default)]
pub struct Memory(pub Vec<u8>);

impl Write for Memory {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        poll().map_err(io_error)?;
        self.0.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Collect small writes before calling write() on a Python object.
pub struct WritableFile {
    file: Py<PyAny>,
    block: Vec<u8>,
}

impl WritableFile {
    pub fn new(file: &Bound<'_, PyAny>) -> PyResult<Self> {
        require(
            file,
            &["write"],
            "expected a path or a writable binary file object",
        )?;
        Ok(Self {
            file: file.clone().unbind(),
            block: Vec::new(),
        })
    }

    fn send(&mut self, flush: bool) -> io::Result<()> {
        let mut rest = &self.block[..];
        attached("write to file object", |py| {
            let file = self.file.bind(py);
            while !rest.is_empty() {
                let count = file.call_method1("write", (PyBytes::new(py, rest),))?;
                let count = count
                    .extract::<usize>()
                    .ok()
                    .filter(|n| (1..=rest.len()).contains(n))
                    .ok_or_else(|| {
                        PyTypeError::new_err("write() must return the number of bytes it accepted")
                    })?;
                rest = &rest[count..];
            }
            if flush && file.hasattr("flush")? {
                file.call_method0("flush")?;
            }
            Ok(())
        })
        .map_err(io_error)?;
        self.block.clear();
        Ok(())
    }
}

impl Write for WritableFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        poll().map_err(io_error)?;
        self.block.extend_from_slice(bytes);
        if self.block.len() >= BLOCK {
            self.send(false)?;
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.send(true)
    }
}
