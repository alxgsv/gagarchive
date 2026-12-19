//! Local operations of the Application API.

use crate::entries::{Batches, Entries};
use crate::errors::detached;
use crate::reader::{check_batch, options};
use crate::source::path;
use crate::task::{Callback, Feed, Outlet, run};
use crate::types;
use gaga_app::{ArchiveOptions, Compression, OperationContext, PackOptions, Result};
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use std::path::PathBuf;

#[pyclass(frozen, module = "gagarchive.app")]
#[derive(Default)]
pub struct CancellationToken(pub gaga_app::CancellationToken);

#[pymethods]
impl CancellationToken {
    #[new]
    fn new() -> Self {
        Self::default()
    }
    fn cancel(&self) {
        self.0.cancel();
    }
    #[getter]
    fn cancelled(&self) -> bool {
        self.0.check().is_err()
    }
}

pub type Cancel<'py> = Option<PyRef<'py, CancellationToken>>;
pub fn token(cancel: Cancel<'_>) -> Option<gaga_app::CancellationToken> {
    cancel.map(|token| token.0.clone())
}

#[pyclass(frozen, module = "gagarchive.app")]
pub struct Limits(gaga_app::Limits);

#[pymethods]
impl Limits {
    #[new]
    #[pyo3(signature = (*, max_entries=None, max_output_bytes=None, max_root_bytes=None, max_directory_bytes=None))]
    fn new(
        max_entries: Option<u64>,
        max_output_bytes: Option<u64>,
        max_root_bytes: Option<u64>,
        max_directory_bytes: Option<u64>,
    ) -> Self {
        Self(gaga_app::Limits {
            read: options(max_root_bytes, max_output_bytes, max_directory_bytes),
            max_entries: max_entries.unwrap_or(u64::MAX),
        })
    }
}

pub type LimitsArg<'py> = Option<PyRef<'py, Limits>>;
pub fn limits(limits: LimitsArg<'_>) -> gaga_app::Limits {
    limits.map(|limits| limits.0).unwrap_or_default()
}

#[pyclass(frozen, module = "gagarchive.app")]
pub struct Selection(gaga_app::Selection);

fn paths(values: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    // A bare string would otherwise select each of its characters.
    if values.is_instance_of::<pyo3::types::PyString>() {
        return Err(PyTypeError::new_err("expected a sequence of archive paths"));
    }
    values.try_iter()?.map(|path| path?.extract()).collect()
}

#[pymethods]
impl Selection {
    #[new]
    fn new(patterns: &Bound<'_, PyAny>) -> PyResult<Self> {
        let py = patterns.py();
        let patterns = paths(patterns)?;
        detached(py, || gaga_app::Selection::new(patterns)).map(Self)
    }
    #[staticmethod]
    fn literal(paths: &Bound<'_, PyAny>) -> PyResult<Self> {
        let py = paths.py();
        let paths = self::paths(paths)?;
        detached(py, || gaga_app::Selection::literal(paths)).map(Self)
    }
}

/// An explicit archive location with its pinned remote objects.
#[pyclass(frozen, module = "gagarchive.app")]
pub struct Source(pub ArchiveOptions);

#[pymethods]
impl Source {
    #[staticmethod]
    #[pyo3(signature = (path, *, embedded_only=false))]
    fn local(path: PathBuf, embedded_only: bool) -> Self {
        let mut options = ArchiveOptions::new(path);
        options.embedded_only = embedded_only;
        Self(options)
    }

    #[cfg(feature = "http")]
    #[staticmethod]
    #[pyo3(signature = (url, index_url=None, *, suffix_bytes=None, timeout=None, retries=None))]
    fn http(
        py: Python<'_>,
        url: String,
        index_url: Option<String>,
        suffix_bytes: Option<usize>,
        timeout: Option<std::time::Duration>,
        retries: Option<u8>,
    ) -> PyResult<Self> {
        let default = gaga_app::HttpOptions::default();
        let options = gaga_app::HttpOptions {
            suffix_bytes: suffix_bytes.unwrap_or(default.suffix_bytes),
            timeout: timeout.unwrap_or(default.timeout),
            retries: retries.unwrap_or(default.retries),
        };
        run(py, None, None, move |_| {
            let open = |url: &str| gaga_app::HttpSource::open_with(url, options);
            let index = index_url.as_deref().map(open).transpose()?;
            Ok(Self(ArchiveOptions::http(open(&url)?, index)))
        })
    }
}

fn archive(value: &Bound<'_, PyAny>, limits: LimitsArg<'_>) -> PyResult<ArchiveOptions> {
    let mut options = match (value.cast::<Source>(), path(value)?) {
        (Ok(source), _) => source.get().0.clone(),
        (_, Some(path)) => ArchiveOptions::new(path),
        _ => return Err(PyTypeError::new_err("expected a local path or a Source")),
    };
    options.limits = self::limits(limits);
    Ok(options)
}

pub fn compression(name: &str) -> PyResult<Compression> {
    match name {
        "auto" => Ok(Compression::Auto),
        "store" => Ok(Compression::Store),
        "zstd" => Ok(Compression::Zstandard),
        _ => Err(PyValueError::new_err(
            "compression must be 'auto', 'store' or 'zstd'",
        )),
    }
}

fn selection(value: Option<PyRef<'_, Selection>>) -> gaga_app::Selection {
    value
        .map(|selection| selection.0.clone())
        .unwrap_or_default()
}

/// Run an operation that reports progress and accepts cancellation.
fn read_report<'py>(
    py: Python<'py>,
    cancel: Cancel<'_>,
    progress: Option<Callback>,
    operation: impl FnOnce(&mut OperationContext<'_>) -> Result<gaga_app::ReadReport> + Send,
) -> types::Object<'py> {
    types::read(py, &run(py, token(cancel), progress, operation)?)
}

#[pyfunction]
#[pyo3(signature = (source, destination, *, index=false, compression="auto", max_inventory_bytes=None, limits=None, progress=None, cancel=None))]
#[allow(clippy::too_many_arguments)]
pub fn pack<'py>(
    py: Python<'py>,
    source: PathBuf,
    destination: PathBuf,
    index: bool,
    compression: &str,
    max_inventory_bytes: Option<u64>,
    limits: LimitsArg<'_>,
    progress: Option<Callback>,
    cancel: Cancel<'_>,
) -> types::Object<'py> {
    let options = PackOptions {
        compression: self::compression(compression)?,
        create_external_index: index,
        max_inventory_bytes,
        limits: self::limits(limits),
        ..PackOptions::new(source, destination)
    };
    let report = run(py, token(cancel), progress, |ctx| {
        gaga_app::pack(&options, ctx)
    })?;
    types::pack(py, &report)
}

#[pyfunction]
#[pyo3(signature = (archive, destination=None, *, limits=None, progress=None, cancel=None))]
pub fn build_index<'py>(
    py: Python<'py>,
    archive: &Bound<'_, PyAny>,
    destination: Option<PathBuf>,
    limits: LimitsArg<'_>,
    progress: Option<Callback>,
    cancel: Cancel<'_>,
) -> types::Object<'py> {
    let options = self::archive(archive, limits)?;
    let report = run(py, token(cancel), progress, |ctx| {
        gaga_app::index(&options, destination.as_deref(), ctx)
    })?;
    types::index(py, &report)
}

#[pyfunction]
#[pyo3(signature = (archive, selection=None, *, batch_size=1000, limits=None, cancel=None))]
pub fn list_entries(
    archive: &Bound<'_, PyAny>,
    selection: Option<PyRef<'_, Selection>>,
    batch_size: usize,
    limits: LimitsArg<'_>,
    cancel: Cancel<'_>,
) -> PyResult<Entries> {
    let size = check_batch(batch_size)?;
    let options = self::archive(archive, limits)?;
    let selection = self::selection(selection);
    let produce = move |outlet: &Outlet<Vec<gaga_core::Entry>>, token| {
        let mut ignore = |_| {};
        let mut ctx = OperationContext::new(&mut ignore);
        ctx.cancellation = token;
        let mut batch = Vec::new();
        let result = selection.list(&options, &mut ctx, |entry| {
            outlet.check()?;
            batch.push(entry.clone());
            if batch.len() == size {
                outlet.send(std::mem::take(&mut batch))?;
            }
            Ok(())
        });
        if !batch.is_empty() {
            outlet.send(batch)?;
        }
        result.map(|_| ())
    };
    let feed = Feed::spawn(token(cancel), produce)?;
    Ok(Entries::new(Batches::Feed(feed), size))
}

#[pyfunction]
#[pyo3(signature = (archive, *, limits=None, progress=None, cancel=None))]
pub fn verify<'py>(
    py: Python<'py>,
    archive: &Bound<'_, PyAny>,
    limits: LimitsArg<'_>,
    progress: Option<Callback>,
    cancel: Cancel<'_>,
) -> types::Object<'py> {
    let options = self::archive(archive, limits)?;
    read_report(py, cancel, progress, |ctx| gaga_app::verify(&options, ctx))
}

#[pyfunction]
#[pyo3(signature = (archive, destination, selection=None, *, limits=None, progress=None, cancel=None))]
pub fn extract<'py>(
    py: Python<'py>,
    archive: &Bound<'_, PyAny>,
    destination: PathBuf,
    selection: Option<PyRef<'_, Selection>>,
    limits: LimitsArg<'_>,
    progress: Option<Callback>,
    cancel: Cancel<'_>,
) -> types::Object<'py> {
    let options = self::archive(archive, limits)?;
    let selection = self::selection(selection);
    read_report(py, cancel, progress, |ctx| {
        selection.extract(&options, &destination, ctx)
    })
}

/// A store of durable local packing jobs.
#[pyclass(frozen, module = "gagarchive.app")]
pub struct PackJobs(gaga_app::PackJobs);

/// A handle that owns no worker. Dropping it leaves the job resumable.
#[pyclass(frozen, module = "gagarchive.app")]
pub struct PackJob {
    store: gaga_app::PackJobs,
    #[pyo3(get)]
    id: String,
}

#[pymethods]
impl PackJobs {
    #[new]
    fn new(py: Python<'_>, root: PathBuf) -> PyResult<Self> {
        detached(py, || gaga_app::PackJobs::new(root)).map(Self)
    }

    #[pyo3(signature = (source, destination, *, index=false, compression="auto", max_inventory_bytes=None, limits=None, cancel=None))]
    #[allow(clippy::too_many_arguments)]
    fn create(
        &self,
        py: Python<'_>,
        source: PathBuf,
        destination: PathBuf,
        index: bool,
        compression: &str,
        max_inventory_bytes: Option<u64>,
        limits: LimitsArg<'_>,
        cancel: Cancel<'_>,
    ) -> PyResult<PackJob> {
        let options = PackOptions {
            compression: self::compression(compression)?,
            create_external_index: index,
            max_inventory_bytes,
            limits: self::limits(limits),
            ..PackOptions::new(source, destination)
        };
        let id = run(py, token(cancel), None, |ctx| {
            self.0.create_pack(&options, ctx)
        })?;
        Ok(PackJob {
            store: self.0.clone(),
            id,
        })
    }

    /// Reopen a job by ID, including one created by another process.
    fn open(&self, py: Python<'_>, id: String) -> PyResult<PackJob> {
        detached(py, || self.0.status(&id))?;
        Ok(PackJob {
            store: self.0.clone(),
            id,
        })
    }

    fn list<'py>(&self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyAny>>> {
        let jobs = detached(py, || self.0.list())?;
        jobs.iter().map(|job| types::pack_job(py, job)).collect()
    }
}

#[pymethods]
impl PackJob {
    fn status<'py>(&self, py: Python<'py>) -> types::Object<'py> {
        types::pack_job(py, &detached(py, || self.store.status(&self.id))?)
    }
    fn pause(&self, py: Python<'_>) -> PyResult<()> {
        detached(py, || self.store.pause(&self.id))
    }
    #[pyo3(signature = (*, progress=None, cancel=None))]
    fn resume<'py>(
        &self,
        py: Python<'py>,
        progress: Option<Callback>,
        cancel: Cancel<'_>,
    ) -> types::Object<'py> {
        let report = run(py, token(cancel), progress, |ctx| {
            self.store.resume(&self.id, ctx)
        })?;
        types::pack(py, &report)
    }
    fn cancel(&self, py: Python<'_>) -> PyResult<()> {
        detached(py, || self.store.cancel(&self.id))
    }
}
