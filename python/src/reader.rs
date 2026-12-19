//! Context-managed readers of the Format API.

use crate::entries::{Batches, Cursor, Entries, Entry};
use crate::errors::detached;
use crate::source::{BLOCK, Memory, Source, WritableFile};
use crate::task::{Feed, Outlet};
use crate::types;
use gaga_core::{Pairing, ReadOptions, Result};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyBytes;
use self_cell::self_cell;
use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};

pub struct Sources {
    archive: Option<Source>,
    index: Option<Source>,
}

type Borrowed<'a> = gaga_core::Reader<'a, Source>;

self_cell!(
    /// A reader together with the sources it borrows. The root is parsed once.
    pub struct Opened {
        owner: Sources,
        #[covariant]
        dependent: Borrowed,
    }
);

/// Iterators and streams share the sources and can outlive this handle.
#[pyclass(frozen, module = "gagarchive")]
pub struct Reader(Mutex<Option<Arc<Opened>>>);

fn open(
    py: Python<'_>,
    archive: Option<Source>,
    index: Option<Source>,
    options: ReadOptions,
) -> PyResult<Reader> {
    let opened = detached(py, || {
        Opened::try_new(Sources { archive, index }, |sources| {
            match (&sources.archive, &sources.index) {
                (Some(archive), Some(index)) => Borrowed::open_pair(archive, index, options),
                (Some(archive), None) => Borrowed::open(archive, options),
                (None, Some(index)) => Borrowed::open_index(index, options),
                (None, None) => unreachable!("a reader needs a source"),
            }
        })
    })?;
    Ok(Reader(Mutex::new(Some(Arc::new(opened)))))
}

pub fn options(root: Option<u64>, output: Option<u64>, directories: Option<u64>) -> ReadOptions {
    let default = ReadOptions::default();
    ReadOptions {
        max_root_bytes: root.unwrap_or(default.max_root_bytes),
        max_output_bytes: output.unwrap_or(default.max_output_bytes),
        max_directory_bytes: directories.unwrap_or(default.max_directory_bytes),
    }
}

#[pyfunction]
#[pyo3(signature = (archive, index=None, *, max_root_bytes=None, max_output_bytes=None, max_directory_bytes=None))]
pub fn open_archive(
    archive: &Bound<'_, PyAny>,
    index: Option<&Bound<'_, PyAny>>,
    max_root_bytes: Option<u64>,
    max_output_bytes: Option<u64>,
    max_directory_bytes: Option<u64>,
) -> PyResult<Reader> {
    open(
        archive.py(),
        Some(Source::new(archive)?),
        index.map(Source::new).transpose()?,
        options(max_root_bytes, max_output_bytes, max_directory_bytes),
    )
}

#[pyfunction]
#[pyo3(signature = (index, *, max_root_bytes=None, max_directory_bytes=None))]
pub fn open_index(
    index: &Bound<'_, PyAny>,
    max_root_bytes: Option<u64>,
    max_directory_bytes: Option<u64>,
) -> PyResult<Reader> {
    open(
        index.py(),
        None,
        Some(Source::new(index)?),
        options(max_root_bytes, None, max_directory_bytes),
    )
}

impl Reader {
    fn opened(&self) -> PyResult<Arc<Opened>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| PyValueError::new_err("reader is closed"))
    }

    fn with<T: Send>(
        &self,
        py: Python<'_>,
        work: impl FnOnce(&Borrowed<'_>) -> Result<T> + Send,
    ) -> PyResult<T> {
        let opened = self.opened()?;
        detached(py, || work(opened.borrow_dependent()))
    }
}

#[pymethods]
impl Reader {
    #[getter]
    fn info<'py>(&self, py: Python<'py>) -> types::Object<'py> {
        types::info(py, self.opened()?.borrow_dependent().info())
    }
    #[getter]
    fn pairing(&self) -> PyResult<&'static str> {
        Ok(match self.opened()?.borrow_dependent().pairing() {
            Pairing::Embedded => "embedded",
            Pairing::Unchecked => "unchecked",
            Pairing::Matched => "matched",
        })
    }
    #[getter]
    fn closed(&self) -> bool {
        self.opened().is_err()
    }

    fn lookup(&self, py: Python<'_>, path: &str) -> PyResult<Entry> {
        self.with(py, |reader| reader.lookup(path)).map(Entry)
    }

    #[pyo3(signature = (directory="", *, batch_size=1000))]
    fn entries(&self, py: Python<'_>, directory: &str, batch_size: usize) -> PyResult<Entries> {
        let opened = self.opened()?;
        let cursor = detached(py, || Cursor::open(opened, directory))?;
        Ok(Entries::new(
            Batches::Cursor(cursor),
            check_batch(batch_size)?,
        ))
    }

    fn read<'py>(&self, py: Python<'py>, path: &str) -> PyResult<Bound<'py, PyBytes>> {
        let data = self.with(py, |reader| {
            let mut data = Memory::default();
            reader.read_to(path, &mut data)?;
            Ok(data.0)
        })?;
        Ok(PyBytes::new(py, &data))
    }

    /// Output stays provisional until this returns, as in the Rust API.
    fn read_to(&self, py: Python<'_>, path: &str, file: &Bound<'_, PyAny>) -> PyResult<Entry> {
        let mut file = WritableFile::new(file)?;
        self.with(py, |reader| {
            let item = reader.item(path)?;
            item.read_to(&mut file)?;
            file.flush()
                .map_err(crate::source::unavailable("flush file object"))?;
            Ok(item.metadata().clone())
        })
        .map(Entry)
    }

    /// Return a buffered binary stream implemented in gagarchive/_stream.py.
    fn open<'py>(&self, py: Python<'py>, path: &str) -> types::Object<'py> {
        let opened = self.opened()?;
        // Report a missing path or a directory before returning a stream.
        let entry = detached(py, || {
            let reader = opened.borrow_dependent();
            let item = reader.item(path)?;
            if reader.pairing() == Pairing::Unchecked || item.metadata().kind != FILE {
                item.read_to(&mut io::sink())?;
            }
            Ok(item.metadata().clone())
        })?;
        let chunks = Chunks(Some(if entry.original_size <= INLINE {
            Content::Inline(opened, entry.path)
        } else {
            let path = entry.path;
            let produce = move |outlet: &Outlet<Vec<u8>>, _| {
                let mut sink = ChunkSink {
                    outlet,
                    block: Vec::new(),
                };
                opened.borrow_dependent().read_to(&path, &mut sink)?;
                // The digest has been checked. Release the withheld block.
                outlet.send(sink.block)
            };
            Content::Feed(Feed::spawn(None, produce)?)
        }));
        py.import("gagarchive._stream")?
            .getattr("buffered")?
            .call1((chunks,))
    }

    fn verify(&self, py: Python<'_>) -> PyResult<()> {
        self.with(py, |reader| reader.verify())
    }
    fn verify_index(&self, py: Python<'_>) -> PyResult<()> {
        self.with(py, |reader| reader.verify_index())
    }

    fn close(&self, py: Python<'_>) {
        let opened = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        py.detach(|| drop(opened));
    }
    fn __enter__(slf: PyRef<'_, Self>) -> PyResult<PyRef<'_, Self>> {
        slf.opened()?;
        Ok(slf)
    }
    #[pyo3(signature = (*_args))]
    fn __exit__(&self, py: Python<'_>, _args: &Bound<'_, PyAny>) {
        self.close(py);
    }
}

const FILE: gaga_core::EntryKind = gaga_core::EntryKind::File;

/// Decode small files in one step instead of starting a thread.
const INLINE: u64 = 1 << 20;

pub fn check_batch(size: usize) -> PyResult<usize> {
    if size == 0 {
        return Err(PyValueError::new_err("batch_size must be positive"));
    }
    Ok(size)
}

/// Hold back the most recent block until the caller confirms the digest.
struct ChunkSink<'a> {
    outlet: &'a Outlet<Vec<u8>>,
    block: Vec<u8>,
}

impl Write for ChunkSink<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.block.len() >= BLOCK {
            let block = std::mem::replace(&mut self.block, Vec::with_capacity(BLOCK));
            self.outlet.send(block).map_err(io::Error::other)?;
        }
        self.block.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

enum Content {
    Inline(Arc<Opened>, String),
    Feed(Feed<Vec<u8>>),
    Failed(PyErr),
}

/// Blocks of one file. The last block follows a successful digest check.
#[pyclass(module = "gagarchive._native")]
pub struct Chunks(Option<Content>);

#[pymethods]
impl Chunks {
    fn next<'py>(&mut self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyBytes>>> {
        let data = match &mut self.0 {
            None => return Ok(None),
            // The end of a failed stream must never look like the end of the file.
            Some(Content::Failed(error)) => return Err(error.clone_ref(py)),
            Some(Content::Feed(feed)) => match feed.next(py) {
                Err(error) if feed.ended() => {
                    self.0 = Some(Content::Failed(error.clone_ref(py)));
                    return Err(error);
                }
                data => data?,
            },
            Some(Content::Inline(opened, path)) => {
                // Nothing is delivered on failure, so another call starts over.
                let data = detached(py, || {
                    let mut data = Vec::new();
                    opened.borrow_dependent().read_to(path, &mut data)?;
                    Ok(data)
                })?;
                self.0 = None;
                Some(data)
            }
        };
        Ok(data.map(|data| PyBytes::new(py, &data)))
    }
    fn close(&mut self, py: Python<'_>) {
        if let Some(Content::Feed(mut feed)) = self.0.take() {
            feed.close(py);
        }
    }
}
