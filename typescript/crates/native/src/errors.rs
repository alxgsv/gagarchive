//! Translate library errors for src/shared/errors.ts.

use gaga_core::{Error, ErrorKind, Result};
use gaga_js_common::{Failure, original};

/// Replace hints about CLI flags and commands with their counterparts here.
#[cfg(feature = "s3")]
fn aws(error: &Error) -> Option<(&'static str, &'static str)> {
    use gaga_app::s3::AwsError::*;
    Some(match gaga_app::s3::AwsError::from_error(error)? {
        MissingRegion => (
            "missing_region",
            "AWS region missing. Pass region to S3Client.create or configure one in the AWS profile",
        ),
        Credentials => ("credentials", error.operation()),
        ExpiredSession => (
            "expired_session",
            "AWS session expired. Renew it with aws login or aws sso login, or refresh the \
             workload credentials, then create a new S3Client and retry",
        ),
        AccessDenied => (
            "access_denied",
            "AWS access denied. Check S3Client.identity() and the permissions for this operation",
        ),
        RestoreRequired => ("restore_required", error.operation()),
    })
}
#[cfg(not(feature = "s3"))]
fn aws(_: &Error) -> Option<(&'static str, &'static str)> {
    None
}

fn reason(error: &Error) -> Option<&'static str> {
    use gaga_app::JobFailure::*;
    Some(match gaga_app::JobFailure::from_error(error)? {
        Busy => "busy",
        MissingUpload => "missing_upload",
        Cancelling => "cancelling",
        Cancelled => "cancelled",
        InvalidJournal => "invalid_journal",
        Published => "published",
    })
}

pub fn raise(error: Error) -> napi::Error {
    let failure = Failure::from(&error);
    let (detail, message) = match aws(&error) {
        Some(aws) => aws,
        None => (
            reason(&error).unwrap_or_default(),
            original(&error).operation(),
        ),
    };
    let message = message
        .replace("with gaga head", "with S3Client.head()")
        .replace("literal mode", "Selection.literal");
    napi::Error::from_reason(failure.message(&message).encode(detail))
}

/// A panic is a defect. Report it instead of a clean end or a hang.
pub fn stopped() -> Error {
    Error::new(ErrorKind::Unavailable, "background worker stopped")
}

pub fn unavailable(operation: &'static str) -> impl FnOnce(std::io::Error) -> Error {
    gaga_js_common::unavailable(operation)
}

pub fn joined<T, E>(result: std::result::Result<Result<T>, E>) -> napi::Result<T> {
    result.unwrap_or_else(|_| Err(stopped())).map_err(raise)
}
