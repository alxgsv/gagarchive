//! Persistent, opt-in uploads of verified local archives.
mod worker;

use super::{ArchiveClass, AwsOptions, S3Client, S3Uri, TransferOptions};
use crate::{Error, ErrorKind, Limits, OperationContext, Result, local::io_error};
use rusqlite::{Connection, OpenFlags, params};
use std::fs::{self, File, Metadata};
use std::os::unix::{
    ffi::{OsStrExt, OsStringExt},
    fs::{DirBuilderExt, MetadataExt},
};
use std::path::{Path, PathBuf};

const PREFIX: &str = ".gaga-upload-";
const JOURNAL: &str = "job.sqlite";

#[derive(Default, Clone, Debug)]
pub struct UploadJobOptions {
    pub storage_class: ArchiveClass,
    pub part_bytes: Option<u64>,
    pub limits: Limits,
    /// Profile and region hints for the next process. The caller supplies
    /// a freshly configured client on each resume.
    pub aws: AwsOptions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobFailure {
    Busy,
    MissingUpload,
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
    fn error(self) -> Error {
        let (kind, msg) = match self {
            Self::Busy => (ErrorKind::Unavailable, "another worker owns this job"),
            Self::MissingUpload => (
                ErrorKind::Unavailable,
                "multipart upload no longer exists. Start a new upload",
            ),
            Self::Cancelled => (ErrorKind::Cancelled, "job was discarded"),
            Self::InvalidJournal => (
                ErrorKind::Integrity,
                "inconsistent or unsupported upload journal",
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
    Cancelled,
}
impl JobPhase {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "writing" => Ok(Self::Writing),
            "staging" => Ok(Self::Staging),
            "completing" => Ok(Self::Completing),
            "publishing" => Ok(Self::Publishing),
            "cleanup" => Ok(Self::Cleanup),
            "completed" => Ok(Self::Completed),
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
            Self::Cancelled => "cancelled",
        }
    }
}
#[derive(Debug, Clone)]
pub struct JobStatus {
    pub id: String,
    pub phase: JobPhase,
    pub running: bool,
    pub pause_requested: bool,
    pub confirmed_bytes: u64,
    pub archive_bytes: u64,
    pub aws: AwsOptions,
}
#[derive(Debug, Default)]
pub struct ResumeReport {
    /// Archive and index bytes sent in this invocation, excluding SDK retries.
    pub sent_bytes: u64,
    pub reused_bytes: u64,
    pub source_bytes_read: u64,
}

#[derive(Clone)]
pub struct UploadJobs {
    root: PathBuf,
}

struct Job {
    db: Connection,
    dir: PathBuf,
    id: String,
    source: PathBuf,
    identity: String,
    archive: S3Uri,
    index: S3Uri,
    stage: S3Uri,
    uuid: String,
    digest: String,
    size: u64,
    index_size: u64,
    part_bytes: u64,
    class: ArchiveClass,
    aws: AwsOptions,
}

pub(super) fn identity(m: &Metadata) -> String {
    format!(
        "{}:{}:{}:{}:{}",
        m.dev(),
        m.ino(),
        m.len(),
        m.ctime(),
        m.ctime_nsec()
    )
}

fn sql(e: rusqlite::Error) -> Error {
    let kind = if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull) {
        ErrorKind::ResourceLimit
    } else {
        ErrorKind::Unavailable
    };
    Error::new(kind, "access upload journal").with_source(e)
}
fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(io_error("sync job directory"))
}
fn valid_id(id: &str) -> bool {
    id.len() == 20 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

impl UploadJobs {
    /// Use a trusted, persistent directory on a filesystem with file locks.
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        let path = root.as_ref();
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .map_err(io_error("create job store"))?;
        Ok(Self {
            root: path.canonicalize().map_err(io_error("resolve job store"))?,
        })
    }

    pub fn create_upload(
        &self,
        client: &S3Client,
        path: impl AsRef<Path>,
        destination: S3Uri,
        options: UploadJobOptions,
        ctx: &OperationContext<'_>,
    ) -> Result<String> {
        let path = std::env::current_dir()
            .map_err(io_error("resolve local archive"))?
            .join(path);
        let transfer = client.upload(
            &path,
            destination,
            TransferOptions {
                storage_class: options.storage_class,
                part_bytes: options.part_bytes,
                work_dir: Some(self.root.clone()),
            },
            options.limits,
            ctx,
        )?;
        let (dir, plan, source_id, digest) = transfer.prepare_job(&ctx.cancellation)?;
        let id = dir
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix(PREFIX))
            .filter(|s| valid_id(s))
            .ok_or_else(|| JobFailure::InvalidJournal.error())?
            .to_owned();
        File::create_new(dir.path().join("worker.lock")).map_err(io_error("create job lock"))?;
        let mut db = Connection::open(dir.path().join("creating.sqlite")).map_err(sql)?;
        db.execute_batch("PRAGMA synchronous=FULL;").map_err(sql)?;
        let tx = db.transaction().map_err(sql)?;
        tx.execute_batch("PRAGMA user_version=1;
            CREATE TABLE job(source BLOB, identity TEXT, bucket TEXT, archive TEXT, idx TEXT, stage TEXT,
            uuid TEXT, digest TEXT, size INTEGER, index_size INTEGER, part_bytes INTEGER, class TEXT, profile TEXT, region TEXT,
            phase TEXT, pause INTEGER);
            CREATE TABLE uploads(key TEXT PRIMARY KEY, upload_id TEXT NOT NULL);
            CREATE TABLE parts(key TEXT, number INTEGER, start INTEGER, length INTEGER, sha BLOB, etag TEXT, PRIMARY KEY(key,number));").map_err(sql)?;
        tx.execute(
            "INSERT INTO job VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,'writing',0)",
            params![
                path.as_os_str().as_bytes(),
                source_id,
                plan.archive.bucket(),
                plan.archive.key(),
                plan.index.key(),
                plan.stage.key(),
                plan.archive_id,
                digest,
                plan.max_archive_bytes,
                plan.max_index_bytes,
                plan.part_bytes,
                plan.storage_class.as_str(),
                options.aws.profile,
                options.aws.region.or_else(|| client
                    .s3
                    .config()
                    .region()
                    .map(|r| r.as_ref().to_owned()))
            ],
        )
        .map_err(sql)?;
        tx.commit().map_err(sql)?;
        drop(db);
        fs::rename(dir.path().join("creating.sqlite"), dir.path().join(JOURNAL))
            .map_err(io_error("publish job journal"))?;
        sync_dir(dir.path())?;
        sync_dir(&self.root)?;
        let _ = dir.keep();
        Ok(id)
    }

    fn open(&self, id: &str) -> Result<Job> {
        if !valid_id(id) {
            return Err(Error::new(ErrorKind::Unsupported, "invalid job ID"));
        }
        let dir = self.root.join(format!("{PREFIX}{id}"));
        if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) || !dir.join(JOURNAL).is_file() {
            return Err(Error::new(ErrorKind::NotFound, "unknown upload job"));
        }
        let db = Connection::open_with_flags(
            dir.join(JOURNAL),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(sql)?;
        if db
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
            .map_err(sql)?
            != 1
        {
            return Err(JobFailure::InvalidJournal.error());
        }
        db.execute_batch("PRAGMA synchronous=FULL;").map_err(sql)?;
        let mut stmt = db
            .prepare(
                "SELECT source,identity,bucket,archive,idx,stage,uuid,digest,
                    size,index_size,part_bytes,class,profile,region FROM job",
            )
            .map_err(sql)?;
        let mut rows = stmt.query([]).map_err(sql)?;
        let row = rows
            .next()
            .map_err(sql)?
            .ok_or_else(|| JobFailure::InvalidJournal.error())?;
        let text = |i: usize| row.get::<_, String>(i).map_err(sql);
        let uri = |i| S3Uri::parse_object(&format!("s3://{}/{}", text(2)?, text(i)?));
        let source = PathBuf::from(std::ffi::OsString::from_vec(row.get(0).map_err(sql)?));
        let identity = text(1)?;
        let (archive, index, stage) = (uri(3)?, uri(4)?, uri(5)?);
        let (uuid, digest) = (text(6)?, text(7)?);
        let size = row.get(8).map_err(sql)?;
        let index_size = row.get(9).map_err(sql)?;
        let part_bytes = super::multipart::part_size(size, Some(row.get(10).map_err(sql)?))?;
        let class = match text(11)?.as_str() {
            "STANDARD" => ArchiveClass::Standard,
            "DEEP_ARCHIVE" => ArchiveClass::DeepArchive,
            _ => return Err(JobFailure::InvalidJournal.error()),
        };
        let aws = AwsOptions {
            profile: row.get(12).map_err(sql)?,
            region: row.get(13).map_err(sql)?,
        };
        if !stage.key().starts_with(".gaga/jobs/")
            || !stage.key().ends_with("/index.stage")
            || !archive.key().ends_with(".gga")
            || index.key() != format!("{}.ggi", archive.key().strip_suffix(".gga").unwrap())
            || index_size > size
            || index_size < 136
            || rows.next().map_err(sql)?.is_some()
        {
            return Err(JobFailure::InvalidJournal.error());
        }
        drop(rows);
        drop(stmt);
        Ok(Job {
            db,
            dir,
            id: id.into(),
            source,
            identity,
            archive,
            index,
            stage,
            uuid,
            digest,
            size,
            index_size,
            part_bytes,
            class,
            aws,
        })
    }

    pub fn status(&self, id: &str) -> Result<JobStatus> {
        let job = self.open(id)?;
        let running = job.is_running()?;
        let (phase, pause_requested) = job.state()?;
        let confirmed_bytes = job
            .db
            .query_row(
                "SELECT coalesce(sum(length),0) FROM parts WHERE key=? AND etag IS NOT NULL",
                [job.archive.key()],
                |r| r.get(0),
            )
            .map_err(sql)?;
        Ok(JobStatus {
            id: id.into(),
            phase,
            running,
            pause_requested,
            confirmed_bytes,
            archive_bytes: job.size,
            aws: job.aws,
        })
    }
    pub fn list(&self) -> Result<Vec<JobStatus>> {
        let mut jobs = Vec::new();
        for entry in fs::read_dir(&self.root).map_err(io_error("list upload jobs"))? {
            let entry = entry.map_err(io_error("read job directory"))?;
            let name = entry.file_name();
            if let Some(id) = name
                .to_str()
                .and_then(|s| s.strip_prefix(PREFIX))
                .filter(|s| valid_id(s))
                && entry.file_type().map_err(io_error("inspect job"))?.is_dir()
                && entry.path().join(JOURNAL).is_file()
            {
                jobs.push(self.status(id)?);
            }
        }
        jobs.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(jobs)
    }
    pub fn pause(&self, id: &str) -> Result<()> {
        self.open(id)?
            .db
            .execute(
                "UPDATE job SET pause=1 WHERE phase NOT IN ('completed','cancelled')",
                [],
            )
            .map_err(sql)?;
        Ok(())
    }
    pub fn resume(
        &self,
        id: &str,
        client: &S3Client,
        ctx: &mut OperationContext<'_>,
    ) -> Result<ResumeReport> {
        let job = self.open(id)?;
        let _lock = job.lock()?;
        job.run(client, ctx)
    }
    pub fn cancel(&self, id: &str, client: &S3Client) -> Result<()> {
        let job = self.open(id)?;
        let _lock = job.lock()?;
        job.discard(client)
    }
}

impl Job {
    fn is_running(&self) -> Result<bool> {
        // Readers share a momentary probe and release it before SQLite I/O.
        let file =
            File::open(self.dir.join("worker.lock")).map_err(io_error("open upload lock"))?;
        match file.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(std::fs::TryLockError::WouldBlock) => Ok(true),
            Err(std::fs::TryLockError::Error(e)) => Err(io_error("probe upload lock")(e)),
        }
    }

    fn lock(&self) -> Result<File> {
        let file = File::options()
            .read(true)
            .write(true)
            .open(self.dir.join("worker.lock"))
            .map_err(io_error("open upload lock"))?;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(std::fs::TryLockError::WouldBlock) if self.is_running()? => {
                    return Err(JobFailure::Busy.error());
                }
                Err(std::fs::TryLockError::WouldBlock) => std::thread::yield_now(),
                Err(std::fs::TryLockError::Error(e)) => return Err(io_error("lock upload job")(e)),
            }
        }
    }
    fn state(&self) -> Result<(JobPhase, bool)> {
        let (phase, pause): (String, bool) = self
            .db
            .query_row("SELECT phase,pause FROM job", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .map_err(sql)?;
        Ok((JobPhase::parse(&phase)?, pause))
    }
    fn advance(&self, phase: JobPhase) -> Result<()> {
        self.db
            .execute("UPDATE job SET phase=?", [phase.as_str()])
            .map_err(sql)?;
        Ok(())
    }
}
