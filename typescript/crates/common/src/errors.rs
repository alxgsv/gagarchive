//! Reduce library errors to what may reach JavaScript. Their sources can hold
//! signed URLs or SDK diagnostics, so only fixed messages, typed causes and
//! errno leave this module.

use gaga_core::{Error, ErrorKind};
use std::error::Error as _;
use std::{fmt, io};

pub fn cancelled() -> Error {
    Error::new(ErrorKind::Cancelled, "continue operation")
}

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

/// Marks an exception that stays in JavaScript under this request number.
#[derive(Debug)]
pub struct Raised(pub u32);

impl fmt::Display for Raised {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "JavaScript exception {}", self.0)
    }
}
impl std::error::Error for Raised {}

/// The wire form of an error. See src/shared/errors.ts.
pub struct Failure<'a> {
    kind: &'static str,
    errno: i32,
    raised: Option<u32>,
    message: &'a str,
}

impl Failure<'_> {
    /// Text after the fixed prefix and before the message, set by the host.
    pub fn encode(&self, detail: &str) -> String {
        let raised = self.raised.map(|id| id.to_string()).unwrap_or_default();
        format!(
            "gaga:{}:{}:{raised}:{detail}:{}",
            self.kind, self.errno, self.message
        )
    }

    pub fn message<'b>(&self, message: &'b str) -> Failure<'b> {
        Failure { message, ..*self }
    }
}

/// A stream can only fail with an io::Error. Find our own error inside it.
pub fn original(error: &Error) -> &Error {
    error
        .source()
        .and_then(|cause| cause.downcast_ref::<io::Error>()?.get_ref())
        .and_then(|inner| inner.downcast_ref::<Error>())
        .map_or(error, original)
}

impl<'a> From<&'a Error> for Failure<'a> {
    fn from(error: &'a Error) -> Self {
        let error = original(error);
        let kind = match error.kind() {
            ErrorKind::NotFound => "not_found",
            ErrorKind::Unavailable => "unavailable",
            ErrorKind::Malformed => "malformed",
            ErrorKind::Integrity => "integrity",
            ErrorKind::Unsupported => "unsupported",
            ErrorKind::ResourceLimit => "resource_limit",
            ErrorKind::Cancelled => "cancelled",
            ErrorKind::AlreadyExists => "already_exists",
            ErrorKind::SourceChanged => "source_changed",
            _ => "other",
        };
        let cause = error.source();
        Self {
            kind,
            errno: cause
                .and_then(|cause| cause.downcast_ref::<io::Error>()?.raw_os_error())
                .unwrap_or(0),
            raised: cause.and_then(|cause| Some(cause.downcast_ref::<Raised>()?.0)),
            message: error.operation(),
        }
    }
}
