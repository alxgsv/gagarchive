use crate::{Error, ErrorKind, Result, local::io_error};
use std::{
    fs::{self, File},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

pub(crate) fn job_root(path: &Path) -> Result<PathBuf> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(io_error("create job store"))?;
    path.canonicalize().map_err(io_error("resolve job store"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobFailure {
    Busy,
    MissingUpload,
    Cancelling,
    Cancelled,
    InvalidJournal,
    Published,
}
impl std::fmt::Display for JobFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for JobFailure {}
impl JobFailure {
    pub fn from_error(error: &Error) -> Option<Self> {
        use std::error::Error as _;
        error.source()?.downcast_ref::<Self>().cloned()
    }
    pub(crate) fn error(self) -> Error {
        let (kind, msg) = match self {
            Self::Busy => (ErrorKind::Unavailable, "another worker owns this job"),
            Self::MissingUpload => (
                ErrorKind::Unavailable,
                "multipart upload no longer exists. Start a new upload",
            ),
            Self::Cancelling => (
                ErrorKind::Cancelled,
                "cancellation unfinished. Retry cancel to finish cleanup",
            ),
            Self::Cancelled => (ErrorKind::Cancelled, "job was discarded"),
            Self::InvalidJournal => (
                ErrorKind::Integrity,
                "inconsistent or unsupported job journal",
            ),
            Self::Published => (
                ErrorKind::AlreadyExists,
                "archive publication started. Resume to preserve the index",
            ),
        };
        Error::new(kind, msg).with_source(self)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobPhase {
    Writing,
    Staging,
    Completing,
    Publishing,
    Cleanup,
    Completed,
    Cancelling,
    Cancelled,
}
impl JobPhase {
    /// Completed jobs can return their existing result without starting a worker.
    pub(crate) fn needs_resume(self) -> Result<bool> {
        match self {
            Self::Completed => Ok(false),
            Self::Cancelling => Err(JobFailure::Cancelling.error()),
            Self::Cancelled => Err(JobFailure::Cancelled.error()),
            _ => Ok(true),
        }
    }

    /// The caller holds the exclusive worker lock. Record cancellation before
    /// removing any local bytes or aborting any multipart upload. A crash can
    /// then only retry the idempotent cleanup, never restart publication.
    pub(crate) fn cancel(
        self,
        db: &rusqlite::Connection,
        check_unpublished: impl FnOnce() -> Result<()>,
        cleanup: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        match self {
            Self::Completed | Self::Cancelled => return Ok(()),
            Self::Completing | Self::Cleanup => return Err(JobFailure::Published.error()),
            Self::Publishing => check_unpublished()?,
            Self::Writing | Self::Staging | Self::Cancelling => {}
        }
        if self != Self::Cancelling {
            db.execute("UPDATE job SET phase='cancelling',pause=0", [])
                .map_err(sql)?;
        }
        cleanup()?;
        db.execute("UPDATE job SET phase='cancelled',pause=0", [])
            .map_err(sql)?;
        Ok(())
    }

    pub(crate) fn parse(value: &str) -> Result<Self> {
        match value {
            "writing" => Ok(Self::Writing),
            "staging" => Ok(Self::Staging),
            "completing" => Ok(Self::Completing),
            "publishing" => Ok(Self::Publishing),
            "cleanup" => Ok(Self::Cleanup),
            "completed" => Ok(Self::Completed),
            "cancelling" => Ok(Self::Cancelling),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(JobFailure::InvalidJournal.error()),
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Writing => "writing",
            Self::Staging => "staging",
            Self::Completing => "completing",
            Self::Publishing => "publishing",
            Self::Cleanup => "cleanup",
            Self::Completed => "completed",
            Self::Cancelling => "cancelling",
            Self::Cancelled => "cancelled",
        }
    }
}
pub(crate) fn sql(e: rusqlite::Error) -> Error {
    let kind = if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull) {
        ErrorKind::ResourceLimit
    } else {
        ErrorKind::Unavailable
    };
    Error::new(kind, "access job journal").with_source(e)
}
pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(io_error("sync job directory"))
}
pub(crate) fn valid_id(id: &str) -> bool {
    id.len() == 20 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

pub(crate) fn is_running(dir: &Path) -> Result<bool> {
    // Readers share a momentary probe and release it before SQLite I/O.
    let file = File::open(dir.join("worker.lock")).map_err(io_error("open job lock"))?;
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(e)) => Err(io_error("probe job lock")(e)),
    }
}

pub(crate) fn lock(dir: &Path) -> Result<File> {
    let file = File::options()
        .read(true)
        .write(true)
        .open(dir.join("worker.lock"))
        .map_err(io_error("open job lock"))?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if is_running(dir)? => {
                return Err(JobFailure::Busy.error());
            }
            Err(std::fs::TryLockError::WouldBlock) => std::thread::yield_now(),
            Err(std::fs::TryLockError::Error(e)) => return Err(io_error("lock job")(e)),
        }
    }
}
