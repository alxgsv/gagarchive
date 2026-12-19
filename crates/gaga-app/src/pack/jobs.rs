//! Persistent local packing. The inventory never changes. Only the
//! checkpoint journal and private output are mutable while writing.
mod output;
pub(crate) mod stream;

use super::{PreparedPack, Snapshot, changed, choose, relative, snapshot};
use crate::job::{is_running, lock, sql, sync_dir, valid_id};
use crate::local::{io_error, limit, open_input, parent, require_free, sidecar_path};
use crate::{
    Codec, Compression, Entry, EntryKind, Error, ErrorKind, JobFailure, JobPhase, OperationContext,
    PackOptions, PackReport, Progress, Result,
};
use gaga_core::{EntryMetadata, WriteOptions, Writer};
use rusqlite::{Connection, OpenFlags, params};
use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::os::unix::{
    ffi::{OsStrExt, OsStringExt},
    fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
};
use std::path::{Path, PathBuf};

const PREFIX: &str = ".gaga-pack-";
const DB: &str = "job.sqlite";
const STREAM: &str = "archive.partial";
const INDEX: &str = "index.partial";
const DIR_PREFIX: &str = ".gaga-output-";

/// Durable jobs for local archives. Keep the private job store outside
/// the input tree and reopen it with the same path in each process.
#[derive(Clone)]
pub struct PackJobs {
    root: PathBuf,
}

#[derive(Clone, Debug)]
pub struct PackJobStatus {
    pub id: String,
    pub phase: JobPhase,
    pub running: bool,
    pub pause_requested: bool,
    pub completed_entries: u64,
    pub total_entries: u64,
    pub durable_bytes: u64,
    pub destination: PathBuf,
}

struct Job {
    db: Connection,
    dir: PathBuf,
    work: PathBuf,
    source: PathBuf,
    directory: bool,
    destination: PathBuf,
    sidecar: bool,
    compression: Compression,
    uuid: [u8; 16],
    total: u64,
    root_limit: u64,
    level: i32,
    version: u32,
}

fn invalid() -> Error {
    JobFailure::InvalidJournal.error()
}
fn damaged() -> Error {
    Error::new(
        ErrorKind::Integrity,
        "verify partial archive against checkpoint",
    )
}

pub(crate) fn job_source(root: &Path, path: &Path) -> Result<PathBuf> {
    let cwd = std::env::current_dir().map_err(io_error("resolve source"))?;
    // Joining "." can reintroduce a trailing "/." after validation.
    // Keep the directory itself as the final component for O_NOFOLLOW.
    let source: PathBuf = cwd
        .join(super::checked_source(path)?)
        .components()
        .collect();
    if root.starts_with(
        source
            .canonicalize()
            .map_err(io_error("resolve source path"))?,
    ) {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "choose a job store outside the source tree",
        ));
    }
    Ok(source)
}

impl PackJobs {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            root: crate::job::job_root(root.as_ref())?,
        })
    }

    pub fn is_pack_id(id: &str) -> bool {
        id.strip_prefix("p-").is_some_and(valid_id)
    }

    /// Freeze the input tree and reserve private staging space on the
    /// destination filesystem. The final output paths are never overwritten.
    pub fn create_pack(&self, opts: &PackOptions, ctx: &OperationContext<'_>) -> Result<String> {
        ctx.cancellation.check()?;
        let mut options = opts.clone();
        options.source = job_source(&self.root, &opts.source)?;
        options.destination = parent(&opts.destination)
            .canonicalize()
            .map_err(io_error("resolve archive directory"))?
            .join(
                opts.destination
                    .file_name()
                    .ok_or_else(|| Error::new(ErrorKind::Unsupported, "expected archive name"))?,
            );
        super::check_destination(&options)?;
        let dir = tempfile::Builder::new()
            .prefix(".gaga-pack-p-")
            .rand_bytes(20)
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&self.root)
            .map_err(io_error("create packing job"))?;
        let id = dir
            .path()
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix(PREFIX))
            .filter(|s| Self::is_pack_id(s))
            .ok_or_else(invalid)?
            .to_owned();
        let prepared = PreparedPack::new(&options, dir.path(), ctx)?;
        let total: u64 = prepared
            .db
            .query_row("SELECT count(*) FROM files", [], |row| row.get(0))
            .map_err(sql)?;
        let work = tempfile::Builder::new()
            .prefix(DIR_PREFIX)
            .rand_bytes(20)
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(parent(&options.destination))
            .map_err(io_error("stage local archive"))?;
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(work.path().join(STREAM))
            .and_then(|f| f.sync_all())
            .map_err(io_error("create partial archive"))?;
        File::create_new(dir.path().join("worker.lock")).map_err(io_error("create job lock"))?;
        let policy = match options.compression {
            Compression::Auto => "auto",
            Compression::Store => "store",
            Compression::Zstandard => "zstd",
        };
        let mut db = Connection::open(dir.path().join("creating.sqlite")).map_err(sql)?;
        db.execute_batch("PRAGMA auto_vacuum=FULL; PRAGMA synchronous=FULL;")
            .map_err(sql)?;
        let tx = db.transaction().map_err(sql)?;
        tx.execute_batch(
            "PRAGMA user_version=1;
             CREATE TABLE job(
                source BLOB, directory INTEGER, destination BLOB, work BLOB, sidecar INTEGER,
                compression TEXT, uuid BLOB, total INTEGER, root_limit TEXT, level INTEGER,
                version INTEGER, phase TEXT DEFAULT 'writing', pause INTEGER DEFAULT 0,
                durable INTEGER DEFAULT 0, digest BLOB, boundary INTEGER DEFAULT 32,
                input INTEGER DEFAULT 0, entries INTEGER DEFAULT 0,
                archive_size INTEGER DEFAULT 0, index_size INTEGER DEFAULT 0
             );",
        )
        .map_err(sql)?;
        stream::create_entries(&tx)?;
        tx.execute(
            "INSERT INTO job(source,directory,destination,work,sidecar,compression,
                             uuid,total,root_limit,level,version)
             VALUES(?,?,?,?,?,?,?,?,?,?,?)",
            params![
                prepared.source.as_os_str().as_bytes(),
                prepared.root_state.directory,
                options.destination.as_os_str().as_bytes(),
                work.path().as_os_str().as_bytes(),
                options.create_external_index,
                policy,
                gaga_core::new_archive_id()?,
                total,
                options.limits.read.max_root_bytes.to_string(),
                WriteOptions::default().zstd_level,
                zstd_safe::version_number()
            ],
        )
        .map_err(sql)?;
        tx.commit().map_err(sql)?;
        drop(db);
        drop(prepared);
        sync_dir(work.path())?;
        sync_dir(parent(&options.destination))?;
        fs::rename(dir.path().join("creating.sqlite"), dir.path().join(DB))
            .map_err(io_error("publish packing job"))?;
        sync_dir(dir.path())?;
        sync_dir(&self.root)?;
        let _ = work.keep();
        let _ = dir.keep();
        Ok(id)
    }

    fn open(&self, id: &str) -> Result<Job> {
        if !Self::is_pack_id(id) {
            return Err(Error::new(ErrorKind::Unsupported, "invalid pack job ID"));
        }
        let dir = self.root.join(format!("{PREFIX}{id}"));
        if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) || !dir.join(DB).is_file() {
            return Err(Error::new(ErrorKind::NotFound, "unknown pack job"));
        }
        let db = Connection::open_with_flags(
            dir.join(DB),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(sql)?;
        if db
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
            .map_err(sql)?
            != 1
        {
            return Err(invalid());
        }
        db.execute_batch("PRAGMA synchronous=FULL;").map_err(sql)?;
        let mut stmt = db
            .prepare(
                "SELECT source,directory,destination,work,sidecar,compression,
                    uuid,total,root_limit,level,version FROM job",
            )
            .map_err(sql)?;
        let mut rows = stmt.query([]).map_err(sql)?;
        let row = rows.next().map_err(sql)?.ok_or_else(invalid)?;
        let path = |n: usize| {
            row.get(n)
                .map(|v| PathBuf::from(std::ffi::OsString::from_vec(v)))
                .map_err(sql)
        };
        let source = path(0)?;
        let directory = row.get(1).map_err(sql)?;
        let destination = path(2)?;
        let work = path(3)?;
        let sidecar = row.get(4).map_err(sql)?;
        let compression = match row.get::<_, String>(5).map_err(sql)?.as_str() {
            "auto" => Compression::Auto,
            "store" => Compression::Store,
            "zstd" => Compression::Zstandard,
            _ => return Err(invalid()),
        };
        let uuid = row.get(6).map_err(sql)?;
        let total = row.get(7).map_err(sql)?;
        let root_limit = row
            .get::<_, String>(8)
            .map_err(sql)?
            .parse()
            .map_err(|_| invalid())?;
        let level = row.get(9).map_err(sql)?;
        let version = row.get(10).map_err(sql)?;
        if rows.next().map_err(sql)?.is_some()
            || !destination.is_absolute()
            || !source.is_absolute()
            || parent(&work) != parent(&destination)
            || !work
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(|s| s.strip_prefix(DIR_PREFIX))
                .is_some_and(valid_id)
        {
            return Err(invalid());
        }
        drop(rows);
        drop(stmt);
        Ok(Job {
            db,
            dir,
            work,
            source,
            directory,
            destination,
            sidecar,
            compression,
            uuid,
            total,
            root_limit,
            level,
            version,
        })
    }
    pub fn status(&self, id: &str) -> Result<PackJobStatus> {
        let job = self.open(id)?;
        let running = is_running(&job.dir)?;
        let (phase, pause_requested, durable_bytes, completed_entries) = job
            .db
            .query_row("SELECT phase,pause,durable,entries FROM job", [], |r| {
                Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .map_err(sql)?;
        Ok(PackJobStatus {
            id: id.into(),
            phase: JobPhase::parse(&phase)?,
            running,
            pause_requested,
            completed_entries,
            total_entries: job.total,
            durable_bytes,
            destination: job.destination,
        })
    }
    pub fn list(&self) -> Result<Vec<PackJobStatus>> {
        let mut jobs = Vec::new();
        for item in fs::read_dir(&self.root).map_err(io_error("list pack jobs"))? {
            let item = item.map_err(io_error("inspect pack job"))?;
            if let Some(id) = item
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix(PREFIX))
                .filter(|id| Self::is_pack_id(id))
                && item
                    .file_type()
                    .map_err(io_error("inspect pack job"))?
                    .is_dir()
                && item.path().join(DB).is_file()
            {
                jobs.push(self.status(id)?);
            }
        }
        jobs.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(jobs)
    }
    /// Ask a writing worker to stop at a checkpoint. A subsequent resume
    /// clears this request and continues the same job.
    pub fn pause(&self, id: &str) -> Result<()> {
        self.open(id)?
            .db
            .execute("UPDATE job SET pause=1 WHERE phase='writing'", [])
            .map_err(sql)?;
        Ok(())
    }
    /// Run exclusively until completion, cancellation or failure. The
    /// callback receives cumulative durable progress across attempts.
    pub fn resume(&self, id: &str, ctx: &mut OperationContext<'_>) -> Result<PackReport> {
        let job = self.open(id)?;
        let _guard = lock(&job.dir)?;
        let initial = job.phase()?;
        if !initial.needs_resume()? {
            return job.report();
        }
        match initial {
            JobPhase::Writing => {
                ctx.cancellation.check()?;
                require_free(&job.destination)?;
                if job.sidecar {
                    require_free(&sidecar_path(&job.destination))?;
                }
                job.check_work()?;
                job.db.execute("UPDATE job SET pause=0", []).map_err(sql)?;
                job.write(ctx)?;
            }
            JobPhase::Publishing | JobPhase::Cleanup => {}
            _ => return Err(invalid()),
        }
        if job.phase()? == JobPhase::Publishing {
            ctx.cancellation.check()?;
            job.check_work()?;
            job.publish(ctx, initial == JobPhase::Publishing)?;
        }
        job.cleanup()?;
        job.db
            .execute("UPDATE job SET phase='completed'", [])
            .map_err(sql)?;
        job.report()
    }
    /// Discard unpublished temporary data while idle. Protect an already
    /// linked archive and any index still awaiting publication.
    pub fn cancel(&self, id: &str) -> Result<()> {
        let job = self.open(id)?;
        let _guard = lock(&job.dir)?;
        let phase = job.phase()?;
        if matches!(phase, JobPhase::Staging | JobPhase::Completing) {
            return Err(invalid());
        }
        // Older local journals marked cancellation complete before cleanup.
        if phase == JobPhase::Cancelled
            && job
                .dir
                .join("inventory.sqlite")
                .try_exists()
                .map_err(io_error("locate packing inventory"))?
        {
            return job.cleanup();
        }
        phase.cancel(
            &job.db,
            || {
                job.check_work()?;
                let staged = job
                    .work
                    .join(STREAM)
                    .symlink_metadata()
                    .map_err(io_error("check archive publication"))?;
                if !staged.is_file() || staged.nlink() != 1 {
                    return Err(JobFailure::Published.error());
                }
                Ok(())
            },
            || job.cleanup(),
        )
    }
}

impl Job {
    fn phase(&self) -> Result<JobPhase> {
        JobPhase::parse(
            &self
                .db
                .query_row("SELECT phase FROM job", [], |r| r.get::<_, String>(0))
                .map_err(sql)?,
        )
    }
    fn report(&self) -> Result<PackReport> {
        self.db
            .query_row("SELECT entries,archive_size,index_size FROM job", [], |r| {
                Ok(PackReport {
                    archive_id: self.uuid,
                    entries: r.get(0)?,
                    archive_size: r.get(1)?,
                    index_size: r.get(2)?,
                })
            })
            .map_err(sql)
    }
    fn check_work(&self) -> Result<()> {
        if !self
            .work
            .symlink_metadata()
            .map_err(io_error("inspect output staging directory"))?
            .is_dir()
        {
            return Err(invalid());
        }
        Ok(())
    }
    fn cleanup(&self) -> Result<()> {
        if self
            .work
            .try_exists()
            .map_err(io_error("locate staging directory"))?
        {
            self.check_work()?;
            for name in [STREAM, INDEX] {
                match fs::remove_file(self.work.join(name)) {
                    Ok(()) => (),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                    Err(e) => return Err(io_error("remove packing spool")(e)),
                }
            }
            fs::remove_dir(&self.work).map_err(io_error("remove packing directory"))?;
        }
        self.db
            .execute_batch("DROP TABLE IF EXISTS done;")
            .map_err(sql)?;
        match fs::remove_file(self.dir.join("inventory.sqlite")) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io_error("remove packing inventory")(e)),
        }
    }
}
