use gaga_app::{Error, ErrorKind};
use std::{error::Error as _, io};

pub fn explain(e: Error) -> String {
    // Both allocation of a destination file and writing decoded bytes
    // can fill the disk. Only inspect the typed cause, never its message.
    if e.source()
        .and_then(|cause| cause.downcast_ref::<io::Error>())
        .is_some_and(|cause| cause.kind() == io::ErrorKind::StorageFull)
    {
        return "Not enough disk space. Free up space or choose another destination.".into();
    }
    match e.kind() {
        ErrorKind::Malformed | ErrorKind::Integrity => {
            "Could not verify this file. Check the archive and its matching index."
        }
        ErrorKind::ResourceLimit => {
            "This file exceeds a desktop limit. Try the command-line reader."
        }
        ErrorKind::AlreadyExists => "A file already exists. Choose another destination.",
        ErrorKind::SourceChanged if e.operation() == "output directory changed" => {
            "The destination folder changed. Check it before extracting again."
        }
        ErrorKind::SourceChanged => "The archive or index changed. Open it again.",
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
    }

    #[test]
    fn changed_destination_is_distinct_from_changed_archive() {
        let changed = |op| explain(Error::new(ErrorKind::SourceChanged, op));
        assert!(changed("output directory changed").contains("destination folder"));
        assert!(changed("archive or index changed since listing").contains("archive or index"));
    }
}
