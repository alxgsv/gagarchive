//! Rebuild the index from complete entries and replay only the interrupted
//! entry. Each destination decides how to checkpoint the emitted bytes.
use super::*;
use crate::{CancellationToken, pack::reopen_error};
use std::io::Write;

pub(crate) fn create_entries(tx: &Connection) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE done(
                path TEXT PRIMARY KEY COLLATE BINARY, directory INTEGER, mode INTEGER,
                modified INTEGER, zstd INTEGER, offset INTEGER, stored INTEGER,
                original INTEGER, digest BLOB
             ) WITHOUT ROWID;",
    )
    .map_err(sql)
}

pub(crate) fn save_entry(tx: &Connection, entry: &Entry) -> Result<()> {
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
    Ok(())
}

pub(super) fn check_pause(db: &Connection) -> Result<()> {
    if db
        .query_row("SELECT pause FROM job", [], |r| r.get::<_, bool>(0))
        .map_err(sql)?
    {
        return Err(Error::new(ErrorKind::Cancelled, "packing paused"));
    }
    Ok(())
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

pub(crate) struct PackStream<'a> {
    pub db: &'a Connection,
    pub dir: &'a Path,
    pub source: &'a Path,
    pub directory: bool,
    pub compression: Compression,
    pub uuid: [u8; 16],
    pub level: i32,
    pub version: u32,
    pub total: u64,
    pub root_limit: u64,
}

impl PackStream<'_> {
    pub fn encode<W: Write>(
        &self,
        sink: W,
        header: Option<[u8; 32]>,
        boundary: u64,
        entries: u64,
        token: &CancellationToken,
        mut completed: impl FnMut(&Entry) -> Result<()>,
    ) -> Result<Writer<W, File>> {
        let settings = WriteOptions {
            archive_id: Some(self.uuid),
            zstd_level: self.level,
            ..Default::default()
        };
        let spool =
            || tempfile::tempfile_in(self.dir).map_err(io_error("create index scratch file"));
        let mut writer = if let Some(header) = header {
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
                sink,
                settings,
                spool()?,
                spool()?,
                &header,
                boundary,
                rows,
            )?
        } else {
            Writer::with_spools(sink, settings, spool()?, spool()?)?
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
            check_pause(self.db)?;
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
                    root = Some(open_input(self.source).map_err(reopen_error)?);
                }
                let reopen = || {
                    match &root {
                        Some(root) => relative(root, &path, false),
                        None => open_input(self.source),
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
                let entry = writer.add_file(
                    &path,
                    metadata,
                    codec,
                    Cursor::new(prefix)
                        .chain(&mut input)
                        .take(expected.size + 1),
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
            completed(&entry)?;
        }
        if writer.position().entry_count != self.total {
            return Err(invalid());
        }
        let pos = writer.checkpoint()?;
        if pos.descriptor_bytes.saturating_add(64) > self.root_limit {
            return Err(limit("bound index root"));
        }
        Ok(writer)
    }
}
