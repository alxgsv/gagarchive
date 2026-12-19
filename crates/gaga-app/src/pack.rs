pub(crate) mod jobs;
use crate::local::{
    io_errno, io_error, limit, open_child, open_input, os_error, parent, publish, require_free,
    sidecar_path,
};
use crate::{
    Codec, Compression, Error, ErrorKind, OperationContext, PackOptions, PackReport, Progress,
    Result,
};
use gaga_core::{EntryMetadata, WriteOptions, Writer};
use rusqlite::{Connection, params};
use rustix::fs::{self, AtFlags, FileType};
use std::fs::File;
use std::io::{Cursor, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

fn database(error: rusqlite::Error) -> Error {
    let kind = if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull) {
        ErrorKind::ResourceLimit
    } else {
        ErrorKind::Unavailable
    };
    Error::new(kind, "store local inventory").with_source(error)
}

pub(crate) fn changed() -> Error {
    Error::new(ErrorKind::SourceChanged, "source changed during packing")
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    directory: bool,
    size: u64,
    mode: u16,
    modified: i64,
    identity: String,
}

fn modification_time(ns: i128) -> Result<i64> {
    i64::try_from(ns)
        .ok()
        .filter(|&value| value != i64::MIN)
        .ok_or_else(|| Error::new(ErrorKind::Unsupported, "represent modification time"))
}

fn snapshot(file: &File) -> Result<Snapshot> {
    let m = file.metadata().map_err(io_error("inspect source"))?;
    if !m.is_file() && !m.is_dir() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "archive regular files and directories only",
        ));
    }
    let ns = i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec());
    Ok(Snapshot {
        directory: m.is_dir(),
        size: if m.is_dir() { 0 } else { m.len() },
        mode: (m.mode() & 0o777) as u16,
        modified: modification_time(ns)?,
        identity: format!("{}:{}:{}:{}", m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
    })
}

fn relative(root: &File, path: &str, directory: bool) -> Result<File> {
    let mut file = root
        .try_clone()
        .map_err(io_error("duplicate source handle"))?;
    let mut parts = path.split('/').filter(|p| !p.is_empty()).peekable();
    while let Some(part) = parts.next() {
        file = open_child(&file, part, parts.peek().is_some() || directory)?;
    }
    Ok(file)
}

struct Inventory<'a> {
    db: &'a Connection,
    limits: &'a crate::Limits,
    count: u64,
    bytes: u64,
    directory_bytes: u64,
}

impl Inventory<'_> {
    fn insert(&mut self, path: &str, m: Snapshot) -> Result<()> {
        gaga_core::check_path(path).map_err(|_| {
            Error::new(
                ErrorKind::Unsupported,
                "source path cannot be represented in v1",
            )
        })?;
        if self.count >= self.limits.max_entries {
            return Err(limit("bound input entry count"));
        }
        self.count += 1;
        self.bytes = self
            .bytes
            .checked_add(m.size)
            .filter(|&n| n <= self.limits.read.max_output_bytes)
            .ok_or_else(|| limit("bound input size"))?;
        if m.directory {
            self.directory_bytes = self
                .directory_bytes
                .checked_add(path.len() as u64)
                .filter(|&n| n <= self.limits.read.max_directory_bytes)
                .ok_or_else(|| limit("bound directory paths"))?;
            self.db
                .execute("INSERT INTO pending VALUES (?1)", [path])
                .map_err(database)?;
        }
        self.db
            .prepare_cached("INSERT INTO files VALUES (?1,?2,?3,?4,?5,?6)")
            .map_err(database)?
            .execute(params![
                path,
                m.directory,
                m.size,
                m.mode,
                m.modified,
                m.identity
            ])
            .map_err(database)?;
        Ok(())
    }

    fn scan(&mut self, root: &File, job: &Path, ctx: &OperationContext<'_>) -> Result<()> {
        let job = job
            .metadata()
            .map_err(io_error("inspect working directory"))?;
        self.db
            .execute("INSERT INTO pending VALUES ('')", [])
            .map_err(database)?;
        // Keep both the directory queue and the final byte-ordered inventory on disk.
        loop {
            use rusqlite::OptionalExtension;
            let path: Option<String> = self
                .db
                .query_row("SELECT path FROM pending LIMIT 1", [], |r| r.get(0))
                .optional()
                .map_err(database)?;
            let Some(path) = path else { break };
            self.db
                .execute("DELETE FROM pending WHERE path=?1", [&path])
                .map_err(database)?;
            let dir = relative(root, &path, true)?;
            let before = snapshot(&dir)?;
            for item in fs::Dir::read_from(&dir).map_err(os_error("scan directory"))? {
                ctx.cancellation.check()?;
                let item = item.map_err(os_error("scan directory entry"))?;
                let name = item
                    .file_name()
                    .to_str()
                    .map_err(|_| Error::new(ErrorKind::Unsupported, "source name is not UTF-8"))?;
                if matches!(name, "." | "..") {
                    continue;
                }
                let stat = fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW)
                    .map_err(os_error("inspect source type"))?;
                let ty = FileType::from_raw_mode(stat.st_mode);
                if !matches!(ty, FileType::RegularFile | FileType::Directory) {
                    return Err(Error::new(
                        ErrorKind::Unsupported,
                        "source contains a link or special file",
                    ));
                }
                let child = open_child(&dir, name, ty == FileType::Directory)?;
                let metadata = child
                    .metadata()
                    .map_err(io_error("inspect source identity"))?;
                if (metadata.dev(), metadata.ino()) == (job.dev(), job.ino()) {
                    continue;
                }
                let key = if path.is_empty() {
                    name.to_owned()
                } else {
                    format!("{path}/{name}")
                };
                self.insert(&key, snapshot(&child)?)?;
            }
            if snapshot(&dir)? != before {
                return Err(changed());
            }
        }
        Ok(())
    }
}

fn choose(file: &mut File, policy: Compression, level: i32) -> Result<(Codec, Vec<u8>)> {
    const SAMPLE: u64 = 64 * 1024;
    match policy {
        Compression::Store => return Ok((Codec::Store, Vec::new())),
        Compression::Zstandard => return Ok((Codec::Zstandard, Vec::new())),
        Compression::Auto => {}
    }
    let mut prefix = Vec::new();
    file.take(SAMPLE)
        .read_to_end(&mut prefix)
        .map_err(io_error("sample input"))?;
    let mut compressed = Vec::with_capacity(zstd_safe::compress_bound(prefix.len()));
    let size = zstd_safe::compress(&mut compressed, &prefix, level)
        .map_err(|_| Error::new(ErrorKind::Unavailable, "sample Zstandard compression"))?;
    let codec = if size * 100 <= prefix.len() * 95 {
        Codec::Zstandard
    } else {
        Codec::Store
    };
    Ok((codec, prefix))
}

fn inventory<D>(
    root: &File,
    directory: bool,
    job: &Path,
    options: &PackOptions<D>,
    ctx: &OperationContext<'_>,
) -> Result<Connection> {
    let mut db = Connection::open(job.join("inventory.sqlite")).map_err(database)?;
    if let Some(bytes) = options.max_inventory_bytes {
        let page_size: u64 = db
            .query_row("PRAGMA page_size", [], |r| r.get(0))
            .map_err(database)?;
        let pages = (bytes / page_size).min(u64::from(u32::MAX) - 1);
        if pages == 0 {
            return Err(limit("bound inventory file"));
        }
        db.pragma_update_and_check(None, "max_page_count", pages, |_| Ok(()))
            .map_err(database)?;
    }
    db.execute_batch(
        "CREATE TABLE files(
            path TEXT PRIMARY KEY COLLATE BINARY, dir INTEGER, size INTEGER,
            mode INTEGER, modified INTEGER, identity TEXT
         ) WITHOUT ROWID;
         CREATE TABLE pending(path TEXT PRIMARY KEY) WITHOUT ROWID;
         CREATE TABLE settings(
            path TEXT PRIMARY KEY, codec TEXT, level INTEGER
         ) WITHOUT ROWID;",
    )
    .map_err(database)?;
    let tx = db.transaction().map_err(database)?;
    let mut inventory = Inventory {
        db: &tx,
        limits: &options.limits,
        count: 0,
        bytes: 0,
        directory_bytes: 0,
    };
    if directory {
        inventory.scan(root, job, ctx)?;
    } else {
        let name = options
            .source
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Error::new(ErrorKind::Unsupported, "source name is not UTF-8"))?;
        inventory.insert(name, snapshot(root)?)?;
    }
    tx.commit().map_err(database)?;
    Ok(db)
}

fn check_destination(options: &PackOptions) -> Result<()> {
    require_free(&options.destination)?;
    let sidecar = sidecar_path(&options.destination);
    if options.create_external_index {
        if options
            .destination
            .extension()
            .is_some_and(|ext| ext == "ggi")
        {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "archive destination uses the index extension",
            ));
        }
        require_free(&sidecar)?;
    }
    Ok(())
}

/// Pack the contents of a directory, or one file under its base name.
/// Publish only complete outputs. A late sidecar conflict leaves a valid archive.
pub fn pack(options: &PackOptions, ctx: &mut OperationContext<'_>) -> Result<PackReport> {
    ctx.cancellation.check()?;
    check_destination(options)?;
    let sidecar = sidecar_path(&options.destination);
    let job = tempfile::Builder::new()
        .prefix(".gaga-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(parent(&options.destination))
        .map_err(io_error("create packing workspace"))?;
    let prepared = PreparedPack::new(options, job.path(), ctx)?;
    let output = || NamedTempFile::new_in(job.path()).map_err(io_error("stage output"));
    let mut archive = output()?;
    let mut index = options.create_external_index.then(output).transpose()?;
    let report = prepared.write(
        job.path(),
        archive.as_file_mut(),
        index.as_mut().map(NamedTempFile::as_file_mut),
        WriteOptions::default(),
        ctx,
    )?;
    publish(archive, &options.destination)?;
    if let Some(index) = index {
        publish(index, &sidecar)?;
    }
    Ok(report)
}

fn checked_source(path: &Path) -> Result<PathBuf> {
    // A trailing slash or '/.' would make the kernel follow a directory
    // symlink before O_NOFOLLOW can check the final component.
    let source: std::path::PathBuf = path.components().collect();
    let source_type = source
        .symlink_metadata()
        .map_err(io_error("inspect source"))?
        .file_type();
    if !source_type.is_file() && !source_type.is_dir() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "source is a link or special file",
        ));
    }
    Ok(source)
}

fn reopen_error(error: Error) -> Error {
    use rustix::io::Errno;
    match io_errno(&error) {
        Some(Errno::NOENT | Errno::LOOP | Errno::NOTDIR) => changed(),
        _ => error,
    }
}

pub(crate) struct PreparedPack {
    db: Connection,
    source: PathBuf,
    root: File,
    root_state: Snapshot,
    limits: crate::Limits,
    compression: Compression,
}

impl PreparedPack {
    #[cfg(feature = "s3")]
    pub(crate) fn is_directory(&self) -> bool {
        self.root_state.directory
    }

    pub(crate) fn new<D>(
        options: &PackOptions<D>,
        job: &Path,
        ctx: &OperationContext<'_>,
    ) -> Result<Self> {
        let source = checked_source(&options.source)?;
        let root = open_input(&source)?;
        let root_state = snapshot(&root)?;
        let directory = root_state.directory;
        let db = inventory(&root, directory, job, options, ctx)?;
        Ok(Self {
            db,
            source,
            root,
            root_state,
            limits: options.limits,
            compression: options.compression,
        })
    }

    #[cfg(feature = "s3")]
    pub(crate) fn bounds(&self) -> Result<(u64, u64)> {
        let (entries, bytes, paths): (u64, u64, u64) = self
            .db
            .query_row(
                "SELECT count(*), coalesce(sum(size), 0),
                        coalesce(sum(length(cast(path AS blob))), 0)
                 FROM files",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(database)?;
        // One record and at most one page descriptor per entry, plus both
        // copies of its UTF-8 key, the index magic, root header and footer.
        let index = 136u64
            .saturating_add(entries.saturating_mul(72 + 56))
            .saturating_add(paths.saturating_mul(2));
        // ZSTD_COMPRESSBOUND adds at most 1/256 plus 64 bytes per frame.
        let expansion = if self.compression == Compression::Store {
            0
        } else {
            (bytes >> 8).saturating_add(entries.saturating_mul(64))
        };
        Ok((
            32u64
                .saturating_add(bytes)
                .saturating_add(expansion)
                .saturating_add(index),
            index,
        ))
    }

    pub(crate) fn write(
        self,
        job: &Path,
        archive: impl std::io::Write,
        index: Option<&mut File>,
        settings: WriteOptions,
        ctx: &mut OperationContext<'_>,
    ) -> Result<PackReport> {
        let Self {
            mut db,
            source,
            root,
            root_state,
            limits,
            compression,
        } = self;
        let directory = root_state.directory;
        let mut progress = Progress::default();
        ctx.report(progress)?;
        let scratch = || tempfile::tempfile_in(job).map_err(io_error("create index spool"));
        let mut writer = Writer::with_spools(archive, settings, scratch()?, scratch()?)?;
        let token = ctx.cancellation.clone();
        writer.set_cancel_check(move || token.check().is_err());
        let tx = db.transaction().map_err(database)?;
        {
            let mut statement = tx
                .prepare(
                    "SELECT path, dir, size, mode, modified, identity
                 FROM files ORDER BY path COLLATE BINARY",
                )
                .map_err(database)?;
            let mut record = tx
                .prepare("INSERT INTO settings VALUES (?1,?2,?3)")
                .map_err(database)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        Snapshot {
                            directory: row.get(1)?,
                            size: row.get(2)?,
                            mode: row.get(3)?,
                            modified: row.get(4)?,
                            identity: row.get(5)?,
                        },
                    ))
                })
                .map_err(database)?;
            for row in rows {
                ctx.cancellation.check()?;
                let (path, expected) = row.map_err(database)?;
                let reopen = || {
                    if directory {
                        relative(&root, &path, expected.directory)
                    } else {
                        open_input(&source)
                    }
                    .map_err(reopen_error)
                };
                let mut file = reopen()?;
                if snapshot(&file)? != expected {
                    return Err(changed());
                }
                let metadata = EntryMetadata {
                    mode: Some(expected.mode),
                    mtime_ns: Some(expected.modified),
                };
                let entry = if expected.directory {
                    writer.add_directory(&path, metadata)?
                } else {
                    let (codec, prefix) = choose(&mut file, compression, settings.zstd_level)?;
                    writer.add_file(
                        &path,
                        metadata,
                        codec,
                        Cursor::new(prefix)
                            .chain(&mut file)
                            .take(expected.size.saturating_add(1)),
                    )?
                };
                if entry.original_size != expected.size
                    || snapshot(&file)? != expected
                    || snapshot(&reopen()?)? != expected
                {
                    return Err(changed());
                }
                let codec = match entry.codec {
                    Codec::Store => "store",
                    Codec::Zstandard => "zstd",
                };
                record
                    .execute(params![path, codec, settings.zstd_level])
                    .map_err(database)?;
                let position = writer.position();
                if position.descriptor_bytes.saturating_add(64) > limits.read.max_root_bytes {
                    return Err(limit("bound index root"));
                }
                progress.completed_entries += 1;
                progress.input_bytes += entry.original_size;
                progress.output_bytes = position.archive_offset;
                ctx.report(progress)?;
            }
        }
        tx.commit().map_err(database)?;
        if snapshot(&root)? != root_state {
            return Err(changed());
        }
        let pos = writer.checkpoint()?;
        if pos.descriptor_bytes.saturating_add(64) > limits.read.max_root_bytes {
            return Err(limit("bound index root"));
        }
        let info = match index {
            Some(index) => writer.finish_with_index(index)?,
            None => writer.finish()?,
        };
        progress.output_bytes = info.archive_size;
        ctx.report(progress)?;
        Ok(PackReport {
            archive_id: info.archive_id,
            archive_size: info.archive_size,
            index_size: info.index_size,
            entries: info.entry_count,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_timestamp_sentinel_cannot_represent_a_source_mtime() {
        let sentinel = i128::from(i64::MIN);
        for ns in [sentinel - 1, sentinel, i128::from(i64::MAX) + 1] {
            assert_eq!(
                modification_time(ns).unwrap_err().kind(),
                ErrorKind::Unsupported
            );
        }
        assert_eq!(modification_time(sentinel + 1).unwrap(), i64::MIN + 1);
    }
}
