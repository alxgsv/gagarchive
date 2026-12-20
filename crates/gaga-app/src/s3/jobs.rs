//! Persistent uploads of existing archives and direct packing jobs.
mod worker;

use super::{ArchiveClass, AwsOptions, S3Client, S3Uri, TransferOptions};
use crate::{Error, ErrorKind, Limits, OperationContext, PackOptions, Result, local::io_error};
use rusqlite::{Connection, OpenFlags, params};
use std::fs::{self, File, Metadata};
use std::os::unix::{
    ffi::{OsStrExt, OsStringExt},
    fs::MetadataExt,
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

pub use crate::job::{JobFailure, JobPhase};
use crate::job::{is_running, lock, sql, sync_dir, valid_id};
#[derive(Debug, Clone)]
pub struct JobStatus {
    pub id: String,
    pub phase: JobPhase,
    pub running: bool,
    pub pause_requested: bool,
    pub confirmed_bytes: u64,
    /// Upper bound during direct packing, exact size once the index is complete.
    pub archive_bytes: u64,
    pub direct_pack: bool,
    pub archive_bytes_estimated: bool,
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
    direct_pack: bool,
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

enum Input<'a> {
    Archive {
        identity: String,
        digest: String,
    },
    Pack {
        options: &'a PackOptions<S3Uri>,
        uuid: [u8; 16],
        directory: bool,
    },
}

impl UploadJobs {
    /// Use a trusted, persistent directory on a filesystem with file locks.
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            root: crate::job::job_root(root.as_ref())?,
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
        self.create_upload_checked(client, path, destination, options, None, ctx)
    }

    /// Compare the reviewed source against the same open file that will be
    /// verified and recorded in the job, before publishing any journal.
    pub fn create_upload_checked(
        &self,
        client: &S3Client,
        path: impl AsRef<Path>,
        destination: S3Uri,
        options: UploadJobOptions,
        expected: Option<&super::UploadSource>,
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
        if let Some(expected) = expected {
            transfer.check_upload_source(expected)?;
        }
        let (dir, plan, source_id, digest) = transfer.prepare_job(&ctx.cancellation)?;
        self.create(
            client,
            dir,
            plan,
            &path,
            Input::Archive {
                identity: source_id,
                digest,
            },
            options.aws,
        )
    }

    /// Freeze local input for a bounded-space multipart job. The job store
    /// supplies the work directory. Only resume sends S3 requests.
    pub fn create_pack(
        &self,
        client: &S3Client,
        options: &PackOptions<S3Uri>,
        mut transfer: TransferOptions,
        aws: AwsOptions,
        ctx: &OperationContext<'_>,
    ) -> Result<String> {
        ctx.cancellation.check()?;
        if transfer.work_dir.is_some() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "resumable jobs use the jobs directory",
            ));
        }
        transfer.work_dir = Some(self.root.clone());
        let mut options = options.clone();
        options.source = crate::pack::jobs::job_source(&self.root, &options.source)?;
        let (dir, plan, uuid, directory) =
            client.pack(&options, transfer, ctx)?.prepare_pack_job()?;
        self.create(
            client,
            dir,
            plan,
            &options.source,
            Input::Pack {
                options: &options,
                uuid,
                directory,
            },
            aws,
        )
    }

    fn create(
        &self,
        client: &S3Client,
        dir: tempfile::TempDir,
        plan: super::TransferPlan,
        path: &Path,
        input: Input<'_>,
        aws: AwsOptions,
    ) -> Result<String> {
        let config = client.s3.get()?.config();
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
        db.execute_batch("PRAGMA auto_vacuum=FULL; PRAGMA synchronous=FULL;")
            .map_err(sql)?;
        let tx = db.transaction().map_err(sql)?;
        tx.execute_batch("PRAGMA user_version=1;
            CREATE TABLE job(source BLOB, identity TEXT, bucket TEXT, archive TEXT, idx TEXT, stage TEXT,
            uuid TEXT, digest TEXT, size INTEGER, index_size INTEGER, part_bytes INTEGER, class TEXT, profile TEXT, region TEXT,
            phase TEXT, pause INTEGER);
            CREATE TABLE uploads(key TEXT PRIMARY KEY, upload_id TEXT NOT NULL);
            CREATE TABLE parts(key TEXT, number INTEGER, start INTEGER, length INTEGER, sha BLOB, etag TEXT, PRIMARY KEY(key,number));").map_err(sql)?;
        let (source_id, digest) = match input {
            Input::Archive { identity, digest } => (identity, digest),
            Input::Pack {
                options,
                uuid,
                directory,
            } => {
                worker::init_pack(&tx, dir.path(), options, uuid, directory)?;
                (String::new(), String::new())
            }
        };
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
                aws.profile,
                aws.region
                    .or_else(|| config.region().map(|r| r.as_ref().to_owned()))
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
        let direct_pack = match db
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
            .map_err(sql)?
        {
            1 => false,
            2 => true,
            _ => return Err(JobFailure::InvalidJournal.error()),
        };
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
        // Older direct jobs may have persisted an absolute path ending in "/.".
        let source = if direct_pack {
            source.components().collect()
        } else {
            source
        };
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
            direct_pack,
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
        let running = is_running(&job.dir)?;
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
            direct_pack: job.direct_pack,
            archive_bytes_estimated: job.direct_pack && job.digest.is_empty(),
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
                "UPDATE job SET pause=1 WHERE phase IN ('writing','staging','completing','publishing')",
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
        let mut job = self.open(id)?;
        let _lock = lock(&job.dir)?;
        job.run(client, ctx)
    }
    pub fn cancel(&self, id: &str, client: &S3Client) -> Result<()> {
        let job = self.open(id)?;
        let _lock = lock(&job.dir)?;
        job.discard(client)
    }
}

impl Job {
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
            .execute(
                "UPDATE job SET phase=?1,
                     pause=CASE WHEN ?1 IN ('cleanup','completed') THEN 0 ELSE pause END",
                [phase.as_str()],
            )
            .map_err(sql)?;
        Ok(())
    }
}
