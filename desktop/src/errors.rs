use gaga_app::{Error, ErrorKind};
use std::{error::Error as _, io};

#[cfg(target_os = "macos")]
const SYMLINK_LOOP: i32 = 62;
#[cfg(all(unix, not(target_os = "macos")))]
const SYMLINK_LOOP: i32 = 40;
#[cfg(not(unix))]
const SYMLINK_LOOP: i32 = -1;

pub fn explain(e: Error) -> String {
    let io_cause = e
        .source()
        .and_then(|cause| cause.downcast_ref::<io::Error>());
    let io_kind = io_cause.map(|cause| cause.kind());
    let io_raw = io_cause.and_then(|cause| cause.raw_os_error());
    // Both allocation of a destination file and writing decoded bytes
    // can fill the disk. Only inspect the typed cause, never its message.
    if io_kind == Some(io::ErrorKind::StorageFull) {
        return "Not enough disk space. Free up space or choose another destination.".into();
    }
    if let Some(failure) = gaga_app::JobFailure::from_error(&e) {
        return match failure {
            gaga_app::JobFailure::Busy => "Another worker is already running this job.",
            gaga_app::JobFailure::MissingUpload => {
                "The upload no longer exists. Start a new upload."
            }
            gaga_app::JobFailure::Cancelling => {
                "Cancellation is unfinished. Cancel the job again to finish cleanup."
            }
            gaga_app::JobFailure::Cancelled => "The job was discarded.",
            gaga_app::JobFailure::InvalidJournal => "The job journal is damaged or unsupported.",
            gaga_app::JobFailure::Published => {
                "Archive publication already started. Resume the job to preserve the index."
            }
        }
        .into();
    }
    if let Some(aws) = gaga_app::s3::AwsError::from_error(&e) {
        return match aws {
            gaga_app::s3::AwsError::MissingRegion => {
                "AWS region missing. Enter a region or configure it in the AWS profile or environment."
            }
            gaga_app::s3::AwsError::Credentials => {
                "AWS credentials unavailable. Check the profile or sign in with the AWS CLI."
            }
            gaga_app::s3::AwsError::ExpiredSession => {
                "AWS session expired. Renew the profile sign-in and try again."
            }
            gaga_app::s3::AwsError::AccessDenied => {
                "AWS access denied. Check the profile permissions for this archive or index."
            }
            gaga_app::s3::AwsError::RestoreRequired => {
                "This archive is in cold storage. Choose Restore… to check availability or open its .ggi index."
            }
        }
        .into();
    }
    if e.kind() == ErrorKind::Unavailable {
        match e.operation() {
            "AWS object or bucket unavailable" => {
                return "The S3 object or bucket is unavailable. Check the key, version and permissions."
                    .into();
            }
            "AWS request failed. Check connectivity, endpoint and region" => {
                return "Could not reach AWS. Check connectivity, endpoint and region.".into();
            }
            _ => {}
        }
    }
    match e.kind() {
        ErrorKind::ResourceLimit
            if matches!(
                e.operation(),
                "store local inventory"
                    | "access job journal"
                    | "insufficient disk space for S3 part and index spools"
            ) =>
        {
            return "Not enough disk space. Free up space or choose another destination.".into();
        }
        ErrorKind::Unsupported if e.operation() == "set GAGA_JOBS_DIR for persistent jobs" => {
            return "Set GAGA_JOBS_DIR to use persistent jobs.".into();
        }
        ErrorKind::Unsupported if e.operation() == "choose a job store outside the source tree" => {
            return "Choose a job store outside the source tree with GAGA_JOBS_DIR, or turn off Resumable.".into();
        }
        ErrorKind::Unsupported
            if e.operation() == "resume with the recorded Zstandard version" =>
        {
            return "This job requires the recorded Zstandard version to resume.".into();
        }
        ErrorKind::Cancelled if e.operation() == "packing paused" => "Packing paused.",
        ErrorKind::Cancelled if e.operation() == "upload paused" => "Upload paused.",
        ErrorKind::NotFound if e.operation() == "unknown upload job" => {
            return "The S3 job no longer exists. Refresh Jobs.".into();
        }
        ErrorKind::NotFound if e.operation() == "unknown pack job" => {
            return "The pack job no longer exists. Refresh Jobs.".into();
        }
        ErrorKind::Integrity if e.operation() == "verify published S3 object" => {
            return "The published S3 object could not be verified. Check the upload in S3 before starting a new upload."
                .into();
        }
        ErrorKind::Integrity
            if matches!(
                e.operation(),
                "verify journaled upload bytes"
                    | "a confirmed direct upload part is missing or changed"
                    | "verify S3 part checksum"
                    | "check S3 upload length"
            ) =>
        {
            return "The upload job's local or remote part data is damaged or changed. Start a new upload."
                .into();
        }
        ErrorKind::Malformed | ErrorKind::Integrity => {
            "Could not verify this file. Check the archive and its matching index."
        }
        ErrorKind::ResourceLimit
            if matches!(
                e.operation(),
                "bound archive entries" | "bound desktop entry names"
            ) =>
        {
            "This archive exceeds a desktop limit. Try the command-line reader."
        }
        ErrorKind::ResourceLimit => "The operation exceeds a supported archive limit.",
        ErrorKind::AlreadyExists => {
            "The destination already exists and will not be overwritten. Choose another location."
        }
        ErrorKind::SourceChanged if e.operation() == "local archive changed since upload estimate" => {
            "The local archive changed after review. Review a new estimate before uploading."
        }
        ErrorKind::SourceChanged if e.operation() == "local archive changed since opening" => {
            "The local archive changed. Reopen it before uploading."
        }
        ErrorKind::SourceChanged if e.operation() == "source changed during packing" => {
            "The source changed while creating the archive. Start a new archive or upload."
        }
        ErrorKind::SourceChanged if e.operation() == "local archive changed during transfer" => {
            "The local archive changed during upload. Start a new upload."
        }
        ErrorKind::SourceChanged if e.operation() == "local archive changed since job creation" => {
            "The local archive changed after this upload job was created. Start a new upload."
        }
        ErrorKind::SourceChanged if e.operation() == "output directory changed" => {
            "The destination folder changed. Check it before extracting again."
        }
        ErrorKind::SourceChanged => "The archive or index changed. Open it again.",
        ErrorKind::Unsupported if e.operation() == "expected an S3 destination ending in .gga" => {
            "Enter a full S3 destination with a filename ending in .gga."
        }
        ErrorKind::Unsupported if e.operation() == "upload a regular archive file" => {
            "Choose a regular .gga file to upload."
        }
        ErrorKind::Unsupported if e.operation() == "source contains a link or special file" => {
            "The selected folder contains a link or special file, which cannot be archived."
        }
        ErrorKind::Unsupported
            if matches!(
                e.operation(),
                "source is a link or special file" | "archive regular files and directories only"
            ) =>
        {
            "Links and special files cannot be archived. Choose a regular file or folder instead."
        }
        ErrorKind::Unsupported
            if matches!(
                e.operation(),
                "represent modification time" | "represent file timestamp"
            ) =>
        {
            "A file timestamp cannot be represented on this system."
        }
        ErrorKind::Unsupported
            if matches!(
                e.operation(),
                "source name is not UTF-8" | "source path cannot be represented in v1"
            ) =>
        {
            "Some names cannot be represented in this archive format."
        }
        ErrorKind::Unavailable
            if matches!(e.operation(), "open input without following links" | "resolve source path") =>
        {
            if io_raw == Some(SYMLINK_LOOP) {
                "Links and special files are not supported. Choose a regular file instead."
            } else {
                match io_kind {
                    Some(io::ErrorKind::NotFound) => "The selected path no longer exists.",
                    Some(io::ErrorKind::PermissionDenied) => {
                        "Permission denied while opening the selected path."
                    }
                    _ => "Could not open the selected path.",
                }
            }
        }
        ErrorKind::Cancelled => "Operation cancelled.",
        _ => return e.to_string(),
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_full_is_distinct_from_desktop_limits_and_redacts_io_details() {
        for kind in [ErrorKind::ResourceLimit, ErrorKind::Unavailable] {
            let cause = std::io::Error::new(std::io::ErrorKind::StorageFull, "private-path");
            let message = explain(Error::new(kind, "write decoded bytes").with_source(cause));
            assert!(message.contains("disk space"));
            assert!(!message.contains("private-path"));
        }
        let limit = Error::new(ErrorKind::ResourceLimit, "bound desktop entry names");
        assert!(explain(limit).contains("desktop limit"));
        let inventory = Error::new(ErrorKind::ResourceLimit, "store local inventory");
        assert!(explain(inventory).contains("disk space"));
        let input_limit = Error::new(ErrorKind::ResourceLimit, "bound input size");
        assert!(!explain(input_limit).contains("command-line"));
        let journal = Error::new(ErrorKind::ResourceLimit, "access job journal");
        assert!(explain(journal).contains("disk space"));
        let scratch = Error::new(
            ErrorKind::ResourceLimit,
            "insufficient disk space for S3 part and index spools",
        );
        assert!(explain(scratch).contains("disk space"));
        assert!(
            explain(Error::new(
                ErrorKind::Unsupported,
                "choose a job store outside the source tree"
            ))
            .contains("GAGA_JOBS_DIR")
        );
        assert!(
            explain(Error::new(
                ErrorKind::Unsupported,
                "resume with the recorded Zstandard version"
            ))
            .contains("recorded Zstandard version")
        );
    }

    #[test]
    fn changed_destination_is_distinct_from_changed_archive() {
        let changed = |op| explain(Error::new(ErrorKind::SourceChanged, op));
        assert!(changed("output directory changed").contains("destination folder"));
        assert!(changed("source changed during packing").contains("creating the archive"));
        assert!(changed("archive or index changed since listing").contains("archive or index"));
        assert!(
            explain(Error::new(
                ErrorKind::Unsupported,
                "source contains a link or special file"
            ))
            .contains("selected folder contains")
        );
        assert!(
            explain(Error::new(
                ErrorKind::Unsupported,
                "represent modification time"
            ))
            .contains("timestamp")
        );
        let loop_errno = if cfg!(target_os = "macos") { 62 } else { 40 };
        assert!(
            explain(
                Error::new(ErrorKind::Unavailable, "open input without following links")
                    .with_source(io::Error::from_raw_os_error(loop_errno))
            )
            .contains("Links and special files")
        );
        for operation in ["open input without following links", "resolve source path"] {
            assert!(
                explain(
                    Error::new(ErrorKind::Unavailable, operation)
                        .with_source(io::Error::new(io::ErrorKind::NotFound, "missing"))
                )
                .contains("no longer exists")
            );
        }
        assert!(
            explain(
                Error::new(ErrorKind::Unavailable, "open input without following links")
                    .with_source(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
            )
            .contains("Permission denied")
        );
        assert!(
            explain(Error::new(
                ErrorKind::AlreadyExists,
                "destination already exists"
            ))
            .contains("will not be overwritten")
        );
        assert!(
            explain(
                Error::new(ErrorKind::Unavailable, "another worker owns this job")
                    .with_source(gaga_app::JobFailure::Busy)
            )
            .contains("Another worker")
        );
        assert!(
            explain(Error::new(ErrorKind::Cancelled, "packing paused")).contains("Packing paused")
        );
        assert!(
            explain(
                Error::new(
                    ErrorKind::AlreadyExists,
                    "archive publication started. Resume to preserve the index"
                )
                .with_source(gaga_app::JobFailure::Published)
            )
            .contains("Resume the job")
        );
    }

    #[test]
    fn upload_job_failures_are_distinct_and_actionable() {
        let missing = explain(
            Error::new(
                ErrorKind::Unavailable,
                "multipart upload no longer exists. Start a new upload",
            )
            .with_source(gaga_app::JobFailure::MissingUpload),
        );
        assert!(missing.contains("upload no longer exists"), "{missing}");
        let busy = explain(
            Error::new(ErrorKind::Unavailable, "another worker owns this job")
                .with_source(gaga_app::JobFailure::Busy),
        );
        assert!(busy.contains("Another worker"), "{busy}");
        assert!(
            explain(Error::new(ErrorKind::Cancelled, "upload paused")).contains("Upload paused")
        );
        assert!(
            explain(Error::new(ErrorKind::NotFound, "unknown upload job"))
                .contains("S3 job no longer exists")
        );
        assert_eq!(
            explain(Error::new(
                ErrorKind::SourceChanged,
                "local archive changed since job creation"
            )),
            "The local archive changed after this upload job was created. Start a new upload."
        );
        for operation in [
            "verify journaled upload bytes",
            "a confirmed direct upload part is missing or changed",
            "verify S3 part checksum",
            "check S3 upload length",
        ] {
            let message = explain(Error::new(ErrorKind::Integrity, operation));
            assert!(
                message.contains("Start a new upload"),
                "{operation}: {message}"
            );
        }
        assert!(
            explain(Error::new(ErrorKind::NotFound, "unknown pack job"))
                .contains("pack job no longer exists")
        );
        assert!(
            explain(Error::new(
                ErrorKind::Integrity,
                "verify published S3 object"
            ))
            .contains("published S3 object could not be verified")
        );
        assert_eq!(
            explain(Error::new(
                ErrorKind::SourceChanged,
                "local archive changed during transfer"
            )),
            "The local archive changed during upload. Start a new upload."
        );
    }

    #[test]
    fn aws_failures_are_actionable_and_keep_credentials_out_of_messages() {
        let cases = [
            (
                gaga_app::s3::AwsError::MissingRegion,
                "configure it in the aws profile",
            ),
            (
                gaga_app::s3::AwsError::Credentials,
                "credentials unavailable",
            ),
            (gaga_app::s3::AwsError::ExpiredSession, "session expired"),
            (gaga_app::s3::AwsError::AccessDenied, "access denied"),
            (gaga_app::s3::AwsError::RestoreRequired, ".ggi index"),
        ];
        for (aws, expected) in cases {
            let message =
                explain(Error::new(ErrorKind::Unavailable, "AWS request failed").with_source(aws));
            assert!(message.to_lowercase().contains(expected), "{message}");
            assert!(!message.contains("(Unavailable)"), "{message}");
        }
        for (operation, expected) in [
            (
                "AWS object or bucket unavailable",
                "Check the key, version and permissions",
            ),
            (
                "AWS request failed. Check connectivity, endpoint and region",
                "Could not reach AWS",
            ),
        ] {
            let message = explain(Error::new(ErrorKind::Unavailable, operation));
            assert!(message.contains(expected), "{message}");
            assert!(!message.contains("(Unavailable)"), "{message}");
        }
    }
}
