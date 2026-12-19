//! Sequential writer of the Format API.

use crate::entries::Entry;
use crate::errors::{detached, poll};
use crate::source::{Input, WritableFile, path, unavailable};
use crate::types;
use gaga_core::{Codec, EntryMetadata, Error, ErrorKind, Result, WriteOptions};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use tempfile::{NamedTempFile, SpooledTempFile};
use uuid::Uuid;

/// Index pages and descriptors move to unnamed temporary files above this size.
const SPOOL: usize = 8 << 20;

enum Sink {
    Path(BufWriter<File>),
    File(WritableFile),
}

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Self::Path(file) => file.write(bytes),
            Self::File(file) => file.write(bytes),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Path(file) => file.flush(),
            Self::File(file) => file.flush(),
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

fn output(value: &Bound<'_, PyAny>) -> PyResult<(Option<Staged>, Sink)> {
    if let Some(path) = path(value)? {
        let (staged, sink) = detached(value.py(), || Staged::new(path))?;
        return Ok((Some(staged), sink));
    }
    Ok((None, Sink::File(WritableFile::new(value)?)))
}

struct Active {
    writer: gaga_core::Writer<Sink, SpooledTempFile>,
    index: Option<Sink>,
    // The archive precedes its index.
    staged: Vec<Staged>,
}

#[pyclass(module = "gagarchive")]
pub struct Writer {
    active: Option<Active>,
    #[pyo3(get)]
    archive_id: Uuid,
    #[pyo3(get)]
    info: Option<Py<PyAny>>,
}

impl Writer {
    fn active(&mut self) -> PyResult<&mut Active> {
        self.active
            .as_mut()
            .ok_or_else(|| PyValueError::new_err("writer is closed"))
    }
}

fn codec(name: &str) -> PyResult<Codec> {
    match name {
        "store" => Ok(Codec::Store),
        "zstd" => Ok(Codec::Zstandard),
        _ => Err(PyValueError::new_err("codec must be 'store' or 'zstd'")),
    }
}

#[pymethods]
impl Writer {
    #[new]
    #[pyo3(signature = (archive, index=None, *, archive_id=None, page_size=None, zstd_level=None))]
    fn new(
        archive: &Bound<'_, PyAny>,
        index: Option<&Bound<'_, PyAny>>,
        archive_id: Option<Uuid>,
        page_size: Option<usize>,
        zstd_level: Option<i32>,
    ) -> PyResult<Self> {
        let default = WriteOptions::default();
        let options = WriteOptions {
            archive_id: archive_id.map(Uuid::into_bytes),
            page_size: page_size.unwrap_or(default.page_size),
            zstd_level: zstd_level.unwrap_or(default.zstd_level),
        };
        let (archive_file, sink) = output(archive)?;
        let (index_file, index) = match index.map(output).transpose()? {
            Some((file, sink)) => (file, Some(sink)),
            None => (None, None),
        };
        let spool = || SpooledTempFile::new(SPOOL);
        let writer = detached(archive.py(), || {
            let mut writer = gaga_core::Writer::with_spools(sink, options, spool(), spool())?;
            // A pending signal stops native input and output too.
            writer.set_cancel_check(|| poll().is_err());
            Ok(writer)
        })?;
        Ok(Self {
            archive_id: Uuid::from_bytes(writer.archive_id()),
            active: Some(Active {
                writer,
                index,
                staged: archive_file.into_iter().chain(index_file).collect(),
            }),
            info: None,
        })
    }

    #[pyo3(signature = (path, data, *, codec="zstd", mode=None, mtime_ns=None))]
    fn add_file(
        &mut self,
        py: Python<'_>,
        path: &str,
        data: &Bound<'_, PyAny>,
        codec: &str,
        mode: Option<u16>,
        mtime_ns: Option<i64>,
    ) -> PyResult<Entry> {
        let codec = self::codec(codec)?;
        let mut data = Input::new(data)?;
        let writer = &mut self.active()?.writer;
        let metadata = EntryMetadata { mode, mtime_ns };
        detached(py, || writer.add_file(path, metadata, codec, &mut data)).map(Entry)
    }

    #[pyo3(signature = (path, *, mode=None, mtime_ns=None))]
    fn add_directory(
        &mut self,
        py: Python<'_>,
        path: &str,
        mode: Option<u16>,
        mtime_ns: Option<i64>,
    ) -> PyResult<Entry> {
        let writer = &mut self.active()?.writer;
        let metadata = EntryMetadata { mode, mtime_ns };
        detached(py, || writer.add_directory(path, metadata)).map(Entry)
    }

    fn checkpoint<'py>(&mut self, py: Python<'py>) -> types::Object<'py> {
        let writer = &mut self.active()?.writer;
        let position = detached(py, || writer.checkpoint())?;
        types::position(py, position)
    }

    /// Complete the outputs. Staged paths are published archive first.
    fn finish(&mut self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.active()?;
        let Active {
            writer,
            index,
            staged,
        } = self.active.take().unwrap();
        let info = detached(py, || {
            let info = match index {
                Some(index) => writer.finish_with_index(index),
                None => writer.finish(),
            }?;
            for file in staged {
                file.publish()?;
            }
            Ok(info)
        })?;
        let info = types::info(py, &info)?.unbind();
        self.info = Some(info.clone_ref(py));
        Ok(info)
    }

    /// Abandon unfinished output. Bytes already sent to a file object remain.
    fn close(&mut self, py: Python<'_>) {
        let active = self.active.take();
        py.detach(|| drop(active));
    }
    #[getter]
    fn closed(&self) -> bool {
        self.active.is_none()
    }

    fn __enter__(mut slf: PyRefMut<'_, Self>) -> PyResult<PyRefMut<'_, Self>> {
        slf.active()?;
        Ok(slf)
    }
    #[pyo3(signature = (exc_type, *_args))]
    fn __exit__(
        &mut self,
        py: Python<'_>,
        exc_type: Option<&Bound<'_, PyAny>>,
        _args: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        if exc_type.is_none() && self.active.is_some() {
            self.finish(py)?;
        }
        self.close(py);
        Ok(())
    }
}

#[pyfunction]
pub fn check_path(py: Python<'_>, path: &str) -> PyResult<()> {
    detached(py, || gaga_core::check_path(path))
}
