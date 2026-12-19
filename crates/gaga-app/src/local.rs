use crate::{Error, ErrorKind, Result};
use rustix::fs::{self, Mode, OFlags};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

pub(crate) fn sidecar_path(path: &Path) -> PathBuf {
    if path.extension().is_some_and(|ext| ext == "gga") {
        path.with_extension("ggi")
    } else {
        let mut name = path.as_os_str().to_owned();
        name.push(".ggi");
        name.into()
    }
}

pub(crate) fn io_errno(error: &Error) -> Option<rustix::io::Errno> {
    use std::error::Error as _;
    let cause = error.source()?.downcast_ref::<io::Error>()?;
    rustix::io::Errno::from_io_error(cause)
}
use tempfile::NamedTempFile;

pub(crate) fn io_error(operation: &'static str) -> impl FnOnce(io::Error) -> Error {
    move |cause| {
        let kind = match cause.kind() {
            io::ErrorKind::AlreadyExists => ErrorKind::AlreadyExists,
            io::ErrorKind::StorageFull => ErrorKind::ResourceLimit,
            _ => ErrorKind::Unavailable,
        };
        Error::new(kind, operation).with_source(cause)
    }
}

pub(crate) fn os_error(operation: &'static str) -> impl FnOnce(rustix::io::Errno) -> Error {
    move |cause| io_error(operation)(cause.into())
}

pub(crate) fn limit(operation: &'static str) -> Error {
    Error::new(ErrorKind::ResourceLimit, operation)
}

pub(crate) fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub(crate) fn require_free(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(_) => Err(Error::new(
            ErrorKind::AlreadyExists,
            "destination already exists",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_error("inspect destination")(e)),
    }
}

pub(crate) fn publish(file: NamedTempFile, path: &Path) -> Result<()> {
    file.as_file().sync_all().map_err(io_error("sync output"))?;
    file.persist_noclobber(path)
        .map_err(|e| io_error("publish output")(e.error))?;
    Ok(())
}

// Open each component separately. An archive path can never cause an
// intermediate symbolic link to be followed by the kernel.
pub(crate) fn open_child(dir: &File, name: &str, directory: bool) -> Result<File> {
    let mut flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    if directory {
        flags |= OFlags::DIRECTORY;
    }
    let fd = fs::openat(dir, name, flags, Mode::empty())
        .map_err(os_error("open path without following links"))?;
    Ok(File::from(fd))
}

pub(crate) fn open_input(path: &Path) -> Result<File> {
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let fd = fs::open(path, flags, Mode::empty())
        .map_err(os_error("open input without following links"))?;
    Ok(File::from(fd))
}
