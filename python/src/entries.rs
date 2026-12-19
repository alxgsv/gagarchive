//! Archive entries and their batched iterator.

use crate::errors::{Failure, detached};
use crate::reader::Opened;
use crate::task::Feed;
use gaga_core::{Codec, EntryKind, Result};
use pyo3::prelude::*;
use pyo3::types::PyBytes;
use self_cell::self_cell;
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

#[pyclass(frozen, eq, module = "gagarchive")]
#[derive(Clone, PartialEq)]
pub struct Entry(pub gaga_core::Entry);

#[pymethods]
impl Entry {
    #[getter]
    fn path(&self) -> &str {
        &self.0.path
    }
    #[getter]
    fn kind(&self) -> &'static str {
        match self.0.kind {
            EntryKind::File => "file",
            EntryKind::Directory => "directory",
        }
    }
    #[getter]
    fn codec(&self) -> &'static str {
        match self.0.codec {
            Codec::Store => "store",
            Codec::Zstandard => "zstd",
        }
    }
    #[getter]
    fn mode(&self) -> Option<u16> {
        self.0.mode
    }
    #[getter]
    fn mtime_ns(&self) -> Option<i64> {
        self.0.mtime_ns
    }
    #[getter]
    fn data_offset(&self) -> u64 {
        self.0.data_offset
    }
    #[getter]
    fn stored_size(&self) -> u64 {
        self.0.stored_size
    }
    #[getter]
    fn original_size(&self) -> u64 {
        self.0.original_size
    }
    #[getter]
    fn content_digest<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.0.content_digest)
    }
    fn is_file(&self) -> bool {
        self.0.kind == EntryKind::File
    }
    fn is_dir(&self) -> bool {
        self.0.kind == EntryKind::Directory
    }
    fn __hash__(&self) -> u64 {
        let mut hash = DefaultHasher::new();
        self.0.path.hash(&mut hash);
        self.0.content_digest.hash(&mut hash);
        hash.finish()
    }
    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "Entry(path={}, kind='{}', original_size={})",
            self.0.path.as_str().into_pyobject(py)?.repr()?,
            self.kind(),
            self.0.original_size
        ))
    }
}

type Borrowed<'a> = gaga_core::Entries<'a, 'a, crate::source::Source, crate::source::Source>;

self_cell!(
    /// An iterator together with the reader it borrows.
    pub struct Cursor {
        owner: Arc<Opened>,
        #[not_covariant]
        dependent: Borrowed,
    }
);

impl Cursor {
    pub fn open(reader: Arc<Opened>, directory: &str) -> Result<Self> {
        Self::try_new(reader, |reader| {
            reader.borrow_dependent().entries(directory)
        })
    }

    fn fetch(&mut self, size: usize) -> (Vec<gaga_core::Entry>, Option<Failure>) {
        self.with_dependent_mut(|_, entries| {
            let mut batch = Vec::new();
            for entry in entries.take(size) {
                match entry {
                    Ok(entry) => batch.push(entry),
                    Err(error) => return (batch, Some(error.into())),
                }
            }
            (batch, None)
        })
    }
}

pub enum Batches {
    Cursor(Cursor),
    Feed(Feed<Vec<gaga_core::Entry>>),
}

/// Deliver entries read before a failure first, then raise it once.
#[pyclass(module = "gagarchive")]
pub struct Entries {
    source: Option<Batches>,
    size: usize,
    ready: VecDeque<gaga_core::Entry>,
    failure: Option<PyErr>,
}

impl Entries {
    pub fn new(source: Batches, size: usize) -> Self {
        Self {
            source: Some(source),
            size,
            ready: VecDeque::new(),
            failure: None,
        }
    }

    fn fill(&mut self, py: Python<'_>) -> PyResult<()> {
        if !self.ready.is_empty() {
            return Ok(());
        }
        if let Some(failure) = self.failure.take() {
            self.source = None;
            return Err(failure);
        }
        let size = self.size;
        let batch = match &mut self.source {
            None => return Ok(()),
            Some(Batches::Feed(feed)) => feed.next(py)?.unwrap_or_default(),
            Some(Batches::Cursor(cursor)) => {
                let (batch, failure) = detached(py, || Ok(cursor.fetch(size)))?;
                self.failure = failure.map(|f| f.into_py(py));
                batch
            }
        };
        if batch.is_empty() {
            self.source = None;
            if let Some(failure) = self.failure.take() {
                return Err(failure);
            }
        }
        self.ready = batch.into();
        Ok(())
    }
}

#[pymethods]
impl Entries {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }
    fn __next__(&mut self, py: Python<'_>) -> PyResult<Option<Entry>> {
        self.fill(py)?;
        Ok(self.ready.pop_front().map(Entry))
    }
    /// Take everything that is ready, or an empty list at the end.
    fn next_batch(&mut self, py: Python<'_>) -> PyResult<Vec<Entry>> {
        self.fill(py)?;
        Ok(self.ready.drain(..).map(Entry).collect())
    }
    fn close(&mut self, py: Python<'_>) {
        if let Some(Batches::Feed(mut feed)) = self.source.take() {
            feed.close(py);
        }
        self.ready.clear();
        self.failure = None;
    }
    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }
    #[pyo3(signature = (*_args))]
    fn __exit__(&mut self, py: Python<'_>, _args: &Bound<'_, PyAny>) {
        self.close(py);
    }
}
