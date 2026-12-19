//! Build the result dataclasses defined in gagarchive/_types.py.

use gaga_app::{IndexReport, PackJobStatus, PackReport, Progress, ReadReport};
use gaga_core::{ArchiveInfo, WritePosition};
use pyo3::call::PyCallArgs;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use uuid::Uuid;

pub type Object<'py> = PyResult<Bound<'py, PyAny>>;

pub fn make<'py>(py: Python<'py>, name: &str, args: impl PyCallArgs<'py>) -> Object<'py> {
    static MODULE: PyOnceLock<Py<PyModule>> = PyOnceLock::new();
    MODULE
        .get_or_try_init(py, || py.import("gagarchive._types").map(Bound::unbind))?
        .bind(py)
        .getattr(name)?
        .call1(args)
}

pub fn info<'py>(py: Python<'py>, info: &ArchiveInfo) -> Object<'py> {
    make(
        py,
        "ArchiveInfo",
        (
            Uuid::from_bytes(info.archive_id),
            info.archive_size,
            info.index_size,
            info.entry_count,
            info.page_count,
        ),
    )
}

pub fn position(py: Python<'_>, p: WritePosition) -> Object<'_> {
    make(
        py,
        "WritePosition",
        (
            p.archive_offset,
            p.entry_count,
            p.page_count,
            p.page_bytes,
            p.descriptor_bytes,
        ),
    )
}

pub fn progress(py: Python<'_>, p: Progress) -> Object<'_> {
    make(
        py,
        "Progress",
        (p.completed_entries, p.input_bytes, p.output_bytes),
    )
}

pub fn pack<'py>(py: Python<'py>, report: &PackReport) -> Object<'py> {
    make(
        py,
        "PackReport",
        (
            Uuid::from_bytes(report.archive_id),
            report.archive_size,
            report.index_size,
            report.entries,
        ),
    )
}

pub fn index<'py>(py: Python<'py>, report: &IndexReport) -> Object<'py> {
    make(
        py,
        "IndexReport",
        (&report.destination, info(py, &report.info)?),
    )
}

pub fn read<'py>(py: Python<'py>, report: &ReadReport) -> Object<'py> {
    make(
        py,
        "ReadReport",
        (info(py, &report.info)?, progress(py, report.progress)?),
    )
}

pub fn pack_job<'py>(py: Python<'py>, job: &PackJobStatus) -> Object<'py> {
    make(
        py,
        "PackJobStatus",
        (
            &job.id,
            job.phase.as_str(),
            job.running,
            job.pause_requested,
            job.completed_entries,
            job.total_entries,
            job.durable_bytes,
            &job.destination,
        ),
    )
}
