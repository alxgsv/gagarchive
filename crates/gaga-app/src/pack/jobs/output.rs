use super::*;
use crate::pack::reopen_error;
use crate::{CancellationToken, archive::Source};
use sha2::{Digest, Sha256};
use std::cell::{Cell, RefCell};
use std::io::{self, Write};
use std::os::unix::fs::FileExt;

const INTERVAL: u64 = 4 << 20;

// A worker owns the only writing handle. During replay consume the
// regenerated file prefix by comparison, then append at the durable end.
struct Output<'a, 'b> {
    db: &'a Connection,
    file: File,
    position: Cell<u64>,
    durable: Cell<u64>,
    digest: RefCell<Sha256>,
    progress: Cell<Progress>,
    ctx: RefCell<&'a mut OperationContext<'b>>,
    failure: RefCell<Option<Error>>,
    finishing: Cell<bool>,
}

fn check_pause(db: &Connection) -> Result<()> {
    if db
        .query_row("SELECT pause FROM job", [], |r| r.get::<_, bool>(0))
        .map_err(sql)?
    {
        return Err(Error::new(ErrorKind::Cancelled, "packing paused"));
    }
    Ok(())
}

fn hash_prefix(
    file: &File,
    len: u64,
    token: &CancellationToken,
    pause: Option<&Connection>,
) -> Result<Sha256> {
    let mut buf = vec![0; 256 << 10];
    let mut hash = Sha256::new();
    let mut offset = 0;
    while offset < len {
        token.check()?;
        if offset.is_multiple_of(INTERVAL)
            && let Some(db) = pause
        {
            check_pause(db)?;
        }
        let n = (len - offset).min(buf.len() as u64) as usize;
        file.read_exact_at(&mut buf[..n], offset).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                damaged()
            } else {
                io_error("verify packing checkpoint")(e)
            }
        })?;
        hash.update(&buf[..n]);
        offset += n as u64;
    }
    Ok(hash)
}

impl Output<'_, '_> {
    fn sync(&self) -> Result<[u8; 32]> {
        self.file
            .sync_data()
            .map_err(io_error("sync partial archive"))?;
        Ok(self.digest.borrow().clone().finalize().into())
    }

    fn append(&self, bytes: &[u8]) -> Result<()> {
        let start = self.position.get();
        let durable = self.durable.get();
        let compare = durable.saturating_sub(start).min(bytes.len() as u64) as usize;
        if compare > 0 {
            if start / INTERVAL != (start + compare as u64) / INTERVAL {
                check_pause(self.db)?;
            }
            let mut previous = vec![0; compare];
            self.file
                .read_exact_at(&mut previous, start)
                .map_err(io_error("read partial file prefix"))?;
            if previous != bytes[..compare] {
                return Err(changed());
            }
        }
        let new = &bytes[compare..];
        if !new.is_empty() {
            self.file
                .write_all_at(new, start + compare as u64)
                .map_err(io_error("append partial archive"))?;
            self.digest.borrow_mut().update(new);
        }
        let end = start + bytes.len() as u64;
        self.position.set(end);
        if !self.finishing.get() && end.saturating_sub(durable) >= INTERVAL {
            let hash = self.sync()?;
            self.db
                .execute("UPDATE job SET durable=?,digest=?", params![end, hash])
                .map_err(sql)?;
            self.durable.set(end);
            let mut p = self.progress.get();
            p.output_bytes = end;
            self.ctx.borrow_mut().report(p)?;
            check_pause(self.db)?;
        }
        Ok(())
    }

    fn checked<T>(&self, result: Result<T>) -> Result<T> {
        self.failure.take().map_or(result, Err)
    }

    fn complete_entry(&self, entry: &Entry) -> Result<()> {
        let end = self.position.get();
        if end < self.durable.get() || end != entry.data_offset + entry.stored_size {
            return Err(damaged());
        }
        let digest = self.sync()?;
        let mut progress = self.progress.get();
        progress.completed_entries += 1;
        progress.input_bytes += entry.original_size;
        progress.output_bytes = end;
        let tx = self.db.unchecked_transaction().map_err(sql)?;
        tx.execute(
            "INSERT INTO done VALUES(?,?,?,?,?,?,?,?,?)",
            params![
                entry.path,
                entry.kind == EntryKind::Directory,
                entry.mode,
                entry.mtime_ns,
                entry.codec == Codec::Zstandard,
                entry.data_offset,
                entry.stored_size,
                entry.original_size,
                entry.content_digest
            ],
        )
        .map_err(sql)?;
        tx.execute(
            "UPDATE job SET durable=?1,boundary=?1,digest=?2,input=?3,entries=?4",
            params![
                end,
                digest,
                progress.input_bytes,
                progress.completed_entries
            ],
        )
        .map_err(sql)?;
        tx.commit().map_err(sql)?;
        self.durable.set(end);
        self.progress.set(progress);
        self.ctx.borrow_mut().report(progress)?;
        check_pause(self.db)
    }
}

impl Write for &Output<'_, '_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.append(bytes).map_err(|e| {
            self.failure.replace(Some(e));
            io::Error::other("write packing checkpoint")
        })?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn read_done(row: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    Ok(Entry {
        path: row.get(0)?,
        kind: if row.get(1)? {
            EntryKind::Directory
        } else {
            EntryKind::File
        },
        mode: row.get(2)?,
        mtime_ns: row.get(3)?,
        codec: if row.get(4)? {
            Codec::Zstandard
        } else {
            Codec::Store
        },
        data_offset: row.get(5)?,
        stored_size: row.get(6)?,
        original_size: row.get(7)?,
        content_digest: row.get(8)?,
    })
}

fn input_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(String, Snapshot)> {
    Ok((
        row.get(0)?,
        Snapshot {
            directory: row.get(1)?,
            size: row.get(2)?,
            mode: row.get(3)?,
            modified: row.get(4)?,
            identity: row.get(5)?,
        },
    ))
}

impl Job {
    pub(super) fn write(&self, ctx: &mut OperationContext<'_>) -> Result<()> {
        let token = ctx.cancellation.clone();
        token.check()?;
        let file = File::options()
            .read(true)
            .write(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(self.work.join(STREAM))
            .map_err(io_error("open partial archive"))?;
        let (boundary, durable, digest, entries, input): (u64, u64, Option<[u8; 32]>, u64, u64) =
            self.db
                .query_row(
                    "SELECT boundary,durable,digest,entries,input FROM job",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .map_err(sql)?;
        let meta = file.metadata().map_err(io_error("check partial archive"))?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.len() < durable
            || entries > self.total
            || (durable != 0 && !(32..=durable).contains(&boundary))
            || (durable == 0 && (entries != 0 || boundary != 32))
        {
            return Err(damaged());
        }
        let hash = hash_prefix(&file, durable, &token, Some(&self.db))?;
        if durable != 0 && Some(<[u8; 32]>::from(hash.clone().finalize())) != digest {
            return Err(damaged());
        }
        file.set_len(durable)
            .map_err(io_error("discard incomplete output"))?;
        let progress = Progress {
            completed_entries: entries,
            input_bytes: input,
            output_bytes: durable,
        };
        ctx.report(progress)?;
        let sink = Output {
            file,
            db: &self.db,
            position: Cell::new(if durable == 0 { 0 } else { boundary }),
            durable: Cell::new(durable),
            digest: RefCell::new(hash),
            progress: Cell::new(progress),
            ctx: RefCell::new(ctx),
            failure: RefCell::new(None),
            finishing: Cell::new(false),
        };
        let settings = WriteOptions {
            archive_id: Some(self.uuid),
            zstd_level: self.level,
            ..Default::default()
        };
        let spool =
            || tempfile::tempfile_in(&self.dir).map_err(io_error("create index scratch file"));
        let mut writer = if durable == 0 {
            sink.checked(Writer::with_spools(&sink, settings, spool()?, spool()?))?
        } else {
            let mut header = [0; 32];
            sink.file
                .read_exact_at(&mut header, 0)
                .map_err(io_error("read archive header"))?;
            let mut stmt = self
                .db
                .prepare(
                    "SELECT path,directory,mode,modified,zstd,offset,stored,original,digest
                 FROM done ORDER BY path",
                )
                .map_err(sql)?;
            let rows = stmt.query_map([], read_done).map_err(sql)?.map(|r| {
                token.check()?;
                r.map_err(sql)
            });
            Writer::with_payload_prefix(
                &sink,
                settings,
                spool()?,
                spool()?,
                &header,
                boundary,
                rows,
            )?
        };
        if writer.position().entry_count != entries {
            return Err(invalid());
        }
        let cancel = token.clone();
        writer.set_cancel_check(move || cancel.check().is_err());
        let last: String = self
            .db
            .query_row("SELECT coalesce(max(path),'') FROM done", [], |r| r.get(0))
            .map_err(sql)?;
        let inventory = Connection::open_with_flags(
            self.dir.join("inventory.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(sql)?;
        let mut stmt = inventory
            .prepare(
                "SELECT path,dir,size,mode,modified,identity FROM files WHERE path>? ORDER BY path",
            )
            .map_err(sql)?;
        let rows = stmt.query_map([last], input_row).map_err(sql)?;
        let mut root = None;
        for row in rows {
            token.check()?;
            check_pause(&self.db)?;
            let (path, expected) = row.map_err(sql)?;
            let metadata = EntryMetadata {
                mode: Some(expected.mode),
                mtime_ns: Some(expected.modified),
            };
            let entry = if expected.directory {
                // Directory metadata is already durable. New children do not
                // change the frozen set of paths.
                writer.add_directory(&path, metadata)?
            } else {
                if self.directory && root.is_none() {
                    root = Some(open_input(&self.source).map_err(reopen_error)?);
                }
                let reopen = || {
                    match &root {
                        Some(root) => relative(root, &path, false),
                        None => open_input(&self.source),
                    }
                    .map_err(reopen_error)
                };
                let mut input = reopen()?;
                if snapshot(&input)? != expected {
                    return Err(changed());
                }
                if self.compression != Compression::Store
                    && self.version != zstd_safe::version_number()
                {
                    return Err(Error::new(
                        ErrorKind::Unsupported,
                        "resume with the recorded Zstandard version",
                    ));
                }
                let (codec, prefix) = choose(&mut input, self.compression, self.level)?;
                let entry = sink.checked(
                    writer.add_file(
                        &path,
                        metadata,
                        codec,
                        Cursor::new(prefix)
                            .chain(&mut input)
                            .take(expected.size + 1),
                    ),
                )?;
                if entry.original_size != expected.size
                    || snapshot(&input)? != expected
                    || snapshot(&reopen()?)? != expected
                {
                    return Err(changed());
                }
                entry
            };
            if writer.position().descriptor_bytes.saturating_add(64) > self.root_limit {
                return Err(limit("bound index root"));
            }
            sink.complete_entry(&entry)?;
        }
        if writer.position().entry_count != self.total || sink.position.get() < durable {
            return Err(invalid());
        }
        let pos = writer.checkpoint()?;
        if pos.descriptor_bytes.saturating_add(64) > self.root_limit {
            return Err(limit("bound index root"));
        }
        sink.finishing.set(true);
        let info = if self.sidecar {
            let path = self.work.join(INDEX);
            if path
                .try_exists()
                .map_err(io_error("check incomplete index"))?
            {
                fs::remove_file(&path).map_err(io_error("discard incomplete index"))?;
            }
            let mut index = File::options()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(path)
                .map_err(io_error("create staged index"))?;
            let info = sink.checked(writer.finish_with_index(&mut index))?;
            index.sync_all().map_err(io_error("sync staged index"))?;
            info
        } else {
            sink.checked(writer.finish())?
        };
        let digest = sink.sync()?;
        sync_dir(&self.work)?;
        check_pause(&self.db)?;
        self.db
            .execute(
                "UPDATE job SET phase='publishing', durable=?1, digest=?2,
                            archive_size=?1, index_size=?3",
                params![info.archive_size, digest, info.index_size],
            )
            .map_err(sql)?;
        sink.ctx.borrow_mut().report(Progress {
            output_bytes: info.archive_size,
            ..sink.progress.get()
        })?;
        Ok(())
    }

    pub(super) fn publish(&self, ctx: &OperationContext<'_>, retry: bool) -> Result<()> {
        let archive = self.work.join(STREAM);
        let index = self.work.join(INDEX);
        let source = |p: &Path| Source::from_file(open_input(p)?, &ctx.cancellation);
        let report = self.report()?;
        let file = open_input(&archive)?;
        let meta = file.metadata().map_err(io_error("check staged archive"))?;
        if !meta.is_file() || meta.len() != report.archive_size {
            return Err(damaged());
        }
        if retry {
            let expected: [u8; 32] = self
                .db
                .query_row("SELECT digest FROM job", [], |r| r.get(0))
                .map_err(sql)?;
            let hash = hash_prefix(&file, report.archive_size, &ctx.cancellation, None)?;
            if <[u8; 32]>::from(hash.finalize()) != expected {
                return Err(damaged());
            }
        }
        let a = Source::from_file(file, &ctx.cancellation)?;
        let i = self.sidecar.then(|| source(&index)).transpose()?;
        let (max_output_bytes, max_directory_bytes) = self
            .db
            .query_row(
                "SELECT input, (SELECT coalesce(sum(length(cast(path AS blob))),0)
                            FROM done WHERE directory=1) FROM job",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(sql)?;
        let options = gaga_core::ReadOptions {
            max_root_bytes: self.root_limit,
            max_directory_bytes,
            max_output_bytes,
        };
        let r = match &i {
            Some(i) => gaga_core::Reader::open_pair(&a, i, options)?,
            None => gaga_core::Reader::open(&a, options)?,
        };
        if r.info().archive_id != self.uuid
            || r.info().entry_count != self.total
            || r.info().archive_size != report.archive_size
            || r.info().index_size != report.index_size
        {
            return Err(damaged());
        }
        r.verify()?;
        ctx.cancellation.check()?;
        publish_once(&archive, &self.destination)?;
        if self.sidecar {
            publish_once(&index, &sidecar_path(&self.destination))?;
        }
        sync_dir(parent(&self.destination))?;
        self.db
            .execute("UPDATE job SET phase='cleanup'", [])
            .map_err(sql)?;
        Ok(())
    }
}

// Linking is atomic and never replaces a destination. A crash between
// the two links can be retried only for our original staging inode.
fn publish_once(staged: &Path, output: &Path) -> Result<()> {
    match fs::hard_link(staged, output) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let a = staged
                .symlink_metadata()
                .map_err(io_error("inspect staged output"))?;
            let b = output
                .symlink_metadata()
                .map_err(io_error("inspect destination"))?;
            if (a.dev(), a.ino()) == (b.dev(), b.ino()) {
                Ok(())
            } else {
                Err(io_error("destination already exists")(e))
            }
        }
        Err(e) => Err(io_error("publish packed file")(e)),
    }
}
