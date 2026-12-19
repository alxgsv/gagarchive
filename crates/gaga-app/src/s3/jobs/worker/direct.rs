//! Direct packing keeps one local part. An entry boundary can fall inside
//! that part, or a single entry can span many already acknowledged parts.
use super::*;
use crate::{
    Compression, Entry,
    pack::jobs::stream::{self, PackStream},
};
use gaga_core::{ArchiveInfo, WriteOptions, Writer};
use std::{cell::RefCell, io, os::unix::fs::OpenOptionsExt};

pub(in crate::s3::jobs) fn init_pack(
    db: &Connection,
    dir: &Path,
    options: &PackOptions<S3Uri>,
    uuid: [u8; 16],
    directory: bool,
) -> Result<()> {
    let inventory = Connection::open_with_flags(
        dir.join("inventory.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(sql)?;
    let total: u64 = inventory
        .query_row("SELECT count(*) FROM files", [], |r| r.get(0))
        .map_err(sql)?;
    let compression = match options.compression {
        Compression::Store => "store",
        Compression::Zstandard => "zstd",
        Compression::Auto => "auto",
    };
    let settings = WriteOptions {
        archive_id: Some(uuid),
        ..Default::default()
    };
    // Keep the format library responsible for encoding the header. On
    // restart the original bytes may already be in an inaccessible MPU.
    let mut header = Vec::new();
    drop(Writer::new(&mut header, settings)?);
    stream::create_entries(db)?;
    db.execute_batch(
        "PRAGMA user_version=2;
        CREATE TABLE packing(
            header BLOB, directory INTEGER, compression TEXT, level INTEGER, version INTEGER,
            total INTEGER, root_limit TEXT, entries INTEGER DEFAULT 0, input INTEGER DEFAULT 0,
            boundary INTEGER DEFAULT 32, durable INTEGER DEFAULT 0, tail BLOB, replay BLOB
        );",
    )
    .map_err(sql)?;
    db.execute(
        "INSERT INTO packing(header,directory,compression,level,version,total,root_limit)
         VALUES(?,?,?,?,?,?,?)",
        params![
            header,
            directory,
            compression,
            settings.zstd_level,
            zstd_safe::version_number(),
            total,
            options.limits.read.max_root_bytes.to_string()
        ],
    )
    .map_err(sql)?;
    Ok(())
}

struct Checkpoint {
    header: [u8; 32],
    progress: Progress,
    boundary: u64,
    tail: Option<[u8; 32]>,
    replay: Option<[u8; 32]>,
}

impl Job {
    fn pack_state(&self) -> Result<(PackStream<'_>, Checkpoint)> {
        let mut stmt = self
            .db
            .prepare(
                "SELECT header,directory,compression,level,version,total,root_limit,
                    entries,input,boundary,durable,tail,replay FROM packing",
            )
            .map_err(sql)?;
        let mut rows = stmt.query([]).map_err(sql)?;
        let row = rows.next().map_err(sql)?.ok_or_else(integrity)?;
        let header: [u8; 32] = row.get(0).map_err(sql)?;
        let uuid = header[16..].try_into().map_err(|_| integrity())?;
        let stream = PackStream {
            db: &self.db,
            dir: &self.dir,
            source: &self.source,
            uuid,
            directory: row.get(1).map_err(sql)?,
            compression: match row.get::<_, String>(2).map_err(sql)?.as_str() {
                "store" => Compression::Store,
                "zstd" => Compression::Zstandard,
                "auto" => Compression::Auto,
                _ => return Err(integrity()),
            },
            level: row.get(3).map_err(sql)?,
            version: row.get(4).map_err(sql)?,
            total: row.get(5).map_err(sql)?,
            root_limit: row
                .get::<_, String>(6)
                .map_err(sql)?
                .parse()
                .map_err(|_| integrity())?,
        };
        let saved = Checkpoint {
            header,
            progress: Progress {
                completed_entries: row.get(7).map_err(sql)?,
                input_bytes: row.get(8).map_err(sql)?,
                output_bytes: row.get(10).map_err(sql)?,
            },
            boundary: row.get(9).map_err(sql)?,
            tail: row.get(11).map_err(sql)?,
            replay: row.get(12).map_err(sql)?,
        };
        let end = saved.progress.output_bytes;
        if rows.next().map_err(sql)?.is_some()
            || crate::s3::transfer::uuid(uuid) != self.uuid
            || saved.progress.completed_entries > stream.total
            || end > self.size
            || (end == 0 && (saved.boundary != 32 || saved.progress.completed_entries != 0))
            || (end != 0 && !(32..=end).contains(&saved.boundary))
            || saved.tail.is_none() != end.is_multiple_of(self.part_bytes)
            || saved.replay.is_some() != (end > saved.boundary)
            || (saved.tail.is_some() && saved.replay.is_some())
        {
            return Err(integrity());
        }
        Ok((stream, saved))
    }

    pub(super) fn stream_archive(
        &self,
        client: &Client,
        token: &CancellationToken,
        ctx: &mut OperationContext<'_>,
        stats: &mut ResumeReport,
    ) -> Result<(ArchiveInfo, String)> {
        let (stream, saved) = self.pack_state()?;
        let upload = self.prepare_parts(client, &self.archive, token, ctx, stats, None)?;
        let end = saved.progress.output_bytes;
        let (file, part_hash) = self.restore_tail(end, saved.tail, token)?;
        ctx.report(saved.progress)?;
        let output = Output(RefCell::new(Part {
            job: self,
            upload,
            token,
            ctx,
            stats,
            file,
            part_hash,
            entry_hash: Sha256::new(),
            position: if end == 0 { 0 } else { saved.boundary },
            progress: saved.progress,
            replay: saved.replay,
            failure: None,
        }));
        let writer = output.checked(stream.encode(
            &output,
            (end != 0).then_some(saved.header),
            saved.boundary,
            saved.progress.completed_entries,
            token,
            |entry| output.0.borrow_mut().commit_entry(entry),
        ))?;
        // The embedded index can also span multiple parts. Recreate its
        // mirror from the journal even when replay starts inside the index.
        let path = self.dir.join("index.stage");
        remove_file(&path)?;
        let mut index = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(io_error("create direct upload index"))?;
        let info = output.checked(writer.finish_with_index(&mut index))?;
        index
            .sync_all()
            .map_err(io_error("sync direct upload index"))?;
        sync_dir(&self.dir)?;
        let digest = index_digest(&mut index, token, None)?;
        output.0.into_inner().seal(&info, &digest)?;
        Ok((info, digest))
    }

    fn restore_tail(
        &self,
        end: u64,
        expected: Option<[u8; 32]>,
        token: &CancellationToken,
    ) -> Result<(Option<File>, Sha256)> {
        let len = end % self.part_bytes;
        let path = self.dir.join("part");
        let mut hash = Sha256::new();
        if len == 0 {
            // An acknowledged part may still be present after a crash.
            remove_file(&path)?;
            return Ok((None, hash));
        }
        let mut file = File::options()
            .read(true)
            .write(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(path)
            .map_err(io_error("reopen direct upload part"))?;
        let meta = file
            .metadata()
            .map_err(io_error("inspect direct upload part"))?;
        if !meta.is_file() || meta.nlink() != 1 || meta.len() < len {
            return Err(integrity());
        }
        let mut buf = vec![0; 256 << 10];
        let mut left = len;
        while left > 0 {
            self.check(token)?;
            let n = left.min(buf.len() as u64) as usize;
            file.read_exact(&mut buf[..n])
                .map_err(io_error("verify direct upload part"))?;
            hash.update(&buf[..n]);
            left -= n as u64;
        }
        if Some(<[u8; 32]>::from(hash.clone().finalize())) != expected {
            return Err(integrity());
        }
        file.set_len(len)
            .map_err(io_error("discard incomplete part tail"))?;
        Ok((Some(file), hash))
    }
}

// The writer borrows the sink across entries. Commit callbacks run between
// writes on the same thread and use the same part and hash state.
struct Output<'a, 'b>(RefCell<Part<'a, 'b>>);

impl Output<'_, '_> {
    fn checked<T>(&self, result: Result<T>) -> Result<T> {
        self.0.borrow_mut().failure.take().map_or(result, Err)
    }
}
impl Write for &Output<'_, '_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut part = self.0.borrow_mut();
        part.append(bytes).map_err(|err| {
            part.failure = Some(err);
            io::Error::other("write direct upload checkpoint")
        })?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Part<'a, 'b> {
    job: &'a Job,
    upload: Multipart<'a>,
    token: &'a CancellationToken,
    ctx: &'a mut OperationContext<'b>,
    stats: &'a mut ResumeReport,
    file: Option<File>,
    part_hash: Sha256,
    entry_hash: Sha256,
    position: u64,
    progress: Progress,
    replay: Option<[u8; 32]>,
    failure: Option<Error>,
}

impl Part<'_, '_> {
    fn append(&mut self, mut bytes: &[u8]) -> Result<()> {
        if self.position < self.progress.output_bytes {
            let n = (self.progress.output_bytes - self.position).min(bytes.len() as u64) as usize;
            // A long replay does not send parts. Still honor pause requests.
            if self.position / self.job.part_bytes
                != (self.position + n as u64) / self.job.part_bytes
            {
                self.job.check(self.token)?;
            }
            self.entry_hash.update(&bytes[..n]);
            self.position += n as u64;
            bytes = &bytes[n..];
            if self.position == self.progress.output_bytes
                && self.replay.take() != Some(self.entry_hash.clone().finalize().into())
            {
                return Err(crate::pack::changed());
            }
        }
        while !bytes.is_empty() {
            let capacity = self.job.part_bytes - self.position % self.job.part_bytes;
            let n = capacity.min(bytes.len() as u64) as usize;
            if self.position + n as u64 > self.job.size {
                return Err(integrity());
            }
            if self.file.is_none() {
                self.file = Some(
                    File::options()
                        .create_new(true)
                        .write(true)
                        .mode(0o600)
                        .open(self.job.dir.join("part"))
                        .map_err(io_error("create direct upload part"))?,
                );
                sync_dir(&self.job.dir)?;
            }
            self.file
                .as_mut()
                .ok_or_else(integrity)?
                .write_all(&bytes[..n])
                .map_err(io_error("write direct upload part"))?;
            // Replay starts at the first payload boundary, past the header.
            let skip = 32u64.saturating_sub(self.position).min(n as u64) as usize;
            self.entry_hash.update(&bytes[skip..n]);
            self.part_hash.update(&bytes[..n]);
            self.position += n as u64;
            bytes = &bytes[n..];
            if self.position.is_multiple_of(self.job.part_bytes) {
                self.send_full()?;
            }
        }
        Ok(())
    }

    fn sync(&self) -> Result<Option<[u8; 32]>> {
        let Some(file) = &self.file else {
            return Ok(None);
        };
        file.sync_all()
            .map_err(io_error("sync direct upload part"))?;
        Ok(Some(self.part_hash.clone().finalize().into()))
    }

    fn commit_entry(&mut self, entry: &Entry) -> Result<()> {
        if self.replay.is_some() || self.position != entry.data_offset + entry.stored_size {
            return Err(integrity());
        }
        let tail = self.sync()?;
        self.progress.completed_entries += 1;
        self.progress.input_bytes += entry.original_size;
        self.progress.output_bytes = self.position;
        self.stats.source_bytes_read += entry.original_size;
        let tx = self.job.db.unchecked_transaction().map_err(sql)?;
        stream::save_entry(&tx, entry)?;
        tx.execute(
            "UPDATE packing SET entries=?, input=?, durable=?3, boundary=?3, tail=?4, replay=NULL",
            params![
                self.progress.completed_entries,
                self.progress.input_bytes,
                self.position,
                tail
            ],
        )
        .map_err(sql)?;
        tx.commit().map_err(sql)?;
        self.entry_hash = Sha256::new();
        self.ctx.report(self.progress)?;
        self.job.check(self.token)
    }

    fn journal_part(&self, tx: &Connection, len: u64, sha: [u8; 32]) -> Result<i32> {
        let start = self.position - len;
        let number = (start / self.job.part_bytes + 1) as i32;
        tx.execute(
            "INSERT INTO parts VALUES(?,?,?,?,?,NULL)",
            params![self.job.archive.key(), number, start, len, sha],
        )
        .map_err(sql)?;
        Ok(number)
    }

    fn send_full(&mut self) -> Result<()> {
        let sha = self.sync()?.ok_or_else(integrity)?;
        self.file.take();
        let tx = self.job.db.unchecked_transaction().map_err(sql)?;
        let number = self.journal_part(&tx, self.job.part_bytes, sha)?;
        let replay: [u8; 32] = self.entry_hash.clone().finalize().into();
        tx.execute(
            "UPDATE packing SET durable=?,tail=NULL,replay=?",
            params![self.position, replay],
        )
        .map_err(sql)?;
        tx.commit().map_err(sql)?;
        self.job.check(self.token)?;
        self.job.acknowledge(
            &self.upload,
            &self.job.archive,
            number,
            self.job.part_bytes,
            sha,
        )?;
        self.stats.sent_bytes += self.job.part_bytes;
        self.part_hash = Sha256::new();
        self.progress.output_bytes = self.position;
        self.ctx.report(self.progress)?;
        self.job.check(self.token)
    }

    fn seal(mut self, info: &ArchiveInfo, digest: &str) -> Result<()> {
        if self.replay.is_some()
            || self.position != info.archive_size
            || info.index_size > self.job.index_size
        {
            return Err(integrity());
        }
        let tail = self.sync()?;
        self.file.take();
        let tx = self.job.db.unchecked_transaction().map_err(sql)?;
        if let Some(sha) = tail {
            self.journal_part(&tx, self.position % self.job.part_bytes, sha)?;
        }
        tx.execute(
            "UPDATE job SET phase='staging',size=?,index_size=?,digest=?",
            params![info.archive_size, info.index_size, digest],
        )
        .map_err(sql)?;
        tx.commit().map_err(sql)?;
        self.progress.output_bytes = self.position;
        self.ctx.report(self.progress)?;
        self.job.check(self.token)
    }
}
