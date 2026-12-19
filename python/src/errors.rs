//! Translate library errors. Their sources can contain signed URLs or SDK
//! diagnostics, so only fixed messages, typed causes and errno reach Python.

use gaga_core::{Error, ErrorKind, Result};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use std::cell::{Cell, RefCell};
use std::error::Error as _;
use std::time::{Duration, Instant};

/// How long native code can run before noticing a signal or new progress.
pub const TICK: Duration = Duration::from_millis(50);

thread_local! {
    // A callback's exception, kept while its Rust error unwinds to the
    // boundary. No other Python code runs on this thread in between.
    static RAISED: RefCell<Option<PyErr>> = const { RefCell::new(None) };
    static POLLED: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// An error on its way to Python, possibly from another thread.
pub struct Failure {
    error: Error,
    raised: Option<PyErr>,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self {
            error,
            raised: RAISED.take(),
        }
    }
}

impl Failure {
    /// Use for work that cannot have called into Python.
    pub fn native(error: Error) -> Self {
        Self {
            error,
            raised: None,
        }
    }

    /// A file object's own exception always wins over our description of it.
    pub fn into_py(self, py: Python<'_>) -> PyErr {
        match self.raised {
            Some(raised) => raised,
            None => raise(py, &self.error).unwrap_or_else(|e| e),
        }
    }
}

/// Run native work without the GIL. Python callbacks attach by themselves.
pub fn detached<T: Send>(py: Python<'_>, work: impl FnOnce() -> Result<T> + Send) -> PyResult<T> {
    py.detach(|| {
        RAISED.take();
        work().map_err(Failure::from)
    })
    .map_err(|failure| failure.into_py(py))
}

/// Call into Python from native code and remember its exception.
pub fn attached<T>(
    operation: &'static str,
    call: impl FnOnce(Python<'_>) -> PyResult<T>,
) -> Result<T> {
    let result = Python::try_attach(call)
        .ok_or_else(|| Error::new(ErrorKind::Cancelled, "Python is shutting down"))?;
    result.map_err(|raised| {
        RAISED.set(Some(raised));
        Error::new(ErrorKind::Unavailable, operation)
    })
}

/// Let Ctrl+C stop a long native operation. Only the main thread has signal
/// handlers, elsewhere the check does nothing.
pub fn poll() -> Result<()> {
    let now = Instant::now();
    match POLLED.get() {
        Some(last) if now - last < TICK => return Ok(()),
        _ => POLLED.set(Some(now)),
    }
    attached("handle a Python signal", |py| py.check_signals())
}

fn errno(error: &Error) -> Option<i32> {
    error
        .source()?
        .downcast_ref::<std::io::Error>()?
        .raw_os_error()
}

struct Class {
    name: &'static str,
    kind: &'static str,
}

fn class(kind: ErrorKind) -> Class {
    let (name, kind) = match kind {
        ErrorKind::NotFound => ("NotFoundError", "not_found"),
        ErrorKind::Unavailable => ("UnavailableError", "unavailable"),
        ErrorKind::Malformed => ("MalformedError", "malformed"),
        ErrorKind::Integrity => ("IntegrityError", "integrity"),
        ErrorKind::Unsupported => ("UnsupportedError", "unsupported"),
        ErrorKind::ResourceLimit => ("ResourceLimitError", "resource_limit"),
        ErrorKind::Cancelled => ("CancelledError", "cancelled"),
        ErrorKind::AlreadyExists => ("AlreadyExistsError", "already_exists"),
        ErrorKind::SourceChanged => ("SourceChangedError", "source_changed"),
        _ => ("GagaError", "other"),
    };
    Class { name, kind }
}

/// Replace hints about CLI flags and commands with their Python counterparts.
#[cfg(feature = "s3")]
fn aws(error: &Error) -> Option<(&'static str, &'static str)> {
    use gaga_app::s3::AwsError::*;
    Some(match gaga_app::s3::AwsError::from_error(error)? {
        MissingRegion => (
            "MissingRegionError",
            "AWS region missing. Pass region to S3Client or configure one in the AWS profile",
        ),
        Credentials => ("CredentialsError", error.operation()),
        ExpiredSession => (
            "ExpiredSessionError",
            "AWS session expired. Renew it with aws login or aws sso login, or refresh the \
             workload credentials, then create a new S3Client and retry",
        ),
        AccessDenied => (
            "AccessDeniedError",
            "AWS access denied. Check S3Client.identity() and the permissions for this operation",
        ),
        RestoreRequired => ("RestoreRequiredError", error.operation()),
    })
}
#[cfg(not(feature = "s3"))]
fn aws(_: &Error) -> Option<(&'static str, &'static str)> {
    None
}

fn raise(py: Python<'_>, error: &Error) -> PyResult<PyErr> {
    static MODULE: PyOnceLock<Py<PyModule>> = PyOnceLock::new();
    let module = MODULE
        .get_or_try_init(py, || py.import("gagarchive._errors").map(Bound::unbind))?
        .bind(py);
    let Class { name, kind } = class(error.kind());
    let (name, message) = aws(error).unwrap_or((name, error.operation()));
    let message = message.replace("with gaga head", "with S3Client.head()");
    let value = module.getattr(name)?.call1((message,))?;
    value.setattr("kind", kind)?;
    value.setattr("errno", errno(error))?;
    let reason = gaga_app::JobFailure::from_error(error).map(|failure| {
        use gaga_app::JobFailure::*;
        match failure {
            Busy => "busy",
            MissingUpload => "missing_upload",
            Cancelling => "cancelling",
            Cancelled => "cancelled",
            InvalidJournal => "invalid_journal",
            Published => "published",
        }
    });
    value.setattr("reason", reason)?;
    Ok(PyErr::from_value(value))
}
