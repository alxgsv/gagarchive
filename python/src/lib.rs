//! Python bindings for gaga-core and gaga-app. PyO3 and self_cell keep their
//! unsafe code behind safe macros, so this crate needs no exception to the
//! workspace lint.
//!
//! Format operations run on the calling thread without the GIL and attach
//! only to use a Python file object. Application operations run on a worker
//! thread that never touches Python. The caller delivers signals and progress.

mod app;
mod entries;
mod errors;
mod reader;
#[cfg(feature = "s3")]
mod s3;
mod source;
mod task;
mod types;
mod writer;

#[pyo3::pymodule]
mod _native {
    use pyo3::prelude::*;

    #[pymodule_export]
    use crate::app::{
        CancellationToken, Limits, PackJob, PackJobs, Selection, Source, build_index, extract,
        list_entries, pack, verify,
    };
    #[pymodule_export]
    use crate::entries::{Entries, Entry};
    #[pymodule_export]
    use crate::reader::{Chunks, Reader, open_archive, open_index};
    #[cfg(feature = "s3")]
    #[pymodule_export]
    use crate::s3::{Objects, S3Client, Transfer, UploadJob, UploadJobs};
    #[pymodule_export]
    use crate::writer::{Writer, check_path};

    #[pymodule_init]
    fn init(module: &Bound<'_, PyModule>) -> PyResult<()> {
        module.add("HTTP", cfg!(feature = "http"))?;
        module.add("S3", cfg!(feature = "s3"))
    }
}
