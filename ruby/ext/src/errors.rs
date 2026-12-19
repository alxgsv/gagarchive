//! Translate library errors. Their sources can contain signed URLs or SDK
//! diagnostics, so only fixed messages, typed causes and errno reach Ruby.

use gaga_core::{Error, ErrorKind};
use magnus::prelude::*;
use magnus::value::Lazy;
use magnus::{RModule, Ruby};
use std::error::Error as _;
use std::io;

/// The result of a method called by Ruby.
pub type RbResult<T> = std::result::Result<T, magnus::Error>;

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

/// What Ruby learns about an error. It can be raised more than once.
#[derive(Clone)]
pub struct Failure {
    /// The class follows from this name, see lib/gagarchive/errors.rb.
    name: &'static str,
    kind: &'static str,
    message: String,
    errno: Option<i32>,
    reason: Option<&'static str>,
}

/// Replace hints about CLI flags and commands with their Ruby counterparts.
#[cfg(feature = "s3")]
fn aws(error: &Error) -> Option<(&'static str, &str)> {
    use gaga_app::s3::AwsError::*;
    Some(match gaga_app::s3::AwsError::from_error(error)? {
        MissingRegion => (
            "missing_region",
            "AWS region missing. Pass region to S3::Client or configure one in the AWS profile",
        ),
        Credentials => ("credentials", error.operation()),
        ExpiredSession => (
            "expired_session",
            "AWS session expired. Renew it with aws login or aws sso login, or refresh the \
             workload credentials, then create a new S3::Client and retry",
        ),
        AccessDenied => (
            "access_denied",
            "AWS access denied. Check S3::Client#identity and the permissions for this operation",
        ),
        RestoreRequired => ("restore_required", error.operation()),
    })
}
#[cfg(not(feature = "s3"))]
fn aws(_: &Error) -> Option<(&'static str, &str)> {
    None
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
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
        let (name, message) = aws(&error).unwrap_or((kind, error.operation()));
        let cause = error
            .source()
            .and_then(|cause| cause.downcast_ref::<io::Error>());
        let reason = gaga_app::JobFailure::from_error(&error).map(|failure| {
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
        Self {
            name,
            kind,
            message: message.replace("with gaga head", "with S3::Client#head"),
            errno: cause.and_then(io::Error::raw_os_error),
            reason,
        }
    }
}

impl Failure {
    /// Let Gagarchive::Error.fail choose the class, the cause and the
    /// backtrace. It always raises.
    pub fn raise(&self, ruby: &Ruby) -> magnus::Error {
        static ERROR: Lazy<RModule> = Lazy::new(|ruby| {
            let error: RbResult<_> = ruby
                .define_module("Gagarchive")
                .and_then(|module| module.const_get("Failures"));
            error.expect("Gagarchive::Failures is defined before the native module is loaded")
        });
        let symbol = |name: &str| ruby.to_symbol(name);
        let raised: RbResult<magnus::Value> = ruby.get_inner(&ERROR).funcall(
            "fail",
            (
                symbol(self.name),
                symbol(self.kind),
                self.message.as_str(),
                self.errno,
                self.reason.map(symbol),
            ),
        );
        match raised {
            Err(error) => error,
            Ok(_) => magnus::Error::new(ruby.exception_runtime_error(), self.message.clone()),
        }
    }
}

pub fn raise(ruby: &Ruby, error: Error) -> magnus::Error {
    Failure::from(error).raise(ruby)
}

/// Convert the error of a finished call.
pub trait OrRaise<T> {
    fn or_raise(self, ruby: &Ruby) -> RbResult<T>;
}
impl<T> OrRaise<T> for gaga_core::Result<T> {
    fn or_raise(self, ruby: &Ruby) -> RbResult<T> {
        self.map_err(|error| raise(ruby, error))
    }
}

/// Two threads, fibers or a callback use the same handle at once.
pub fn busy(ruby: &Ruby, handle: &str) -> magnus::Error {
    magnus::Error::new(
        ruby.exception_thread_error(),
        format!("{handle} is already in use"),
    )
}

pub fn closed(ruby: &Ruby, handle: &str) -> magnus::Error {
    magnus::Error::new(ruby.exception_io_error(), format!("{handle} is closed"))
}
