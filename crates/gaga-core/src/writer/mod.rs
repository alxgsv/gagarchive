//! Sequential archive writer. Only the two scratch streams require seeking.

mod encode;
mod spool;

use crate::index::{check_id, check_path, malformed};
use crate::{ArchiveInfo, Codec, Entry, EntryKind, Error, ErrorKind, Result};
use spool::Spool;
use std::collections::BTreeSet;
use std::io::{self, Cursor, Read, Seek, Write};

/// Generate a fresh UUIDv4 before opening a remote destination if needed.
pub fn new_archive_id() -> Result<[u8; 16]> {
    let mut id = [0; 16];
    getrandom::fill(&mut id)
        .map_err(|e| Error::new(ErrorKind::Unavailable, "generate archive UUID").with_source(e))?;
    id[6] = (id[6] & 0x0f) | 0x40;
    id[8] = (id[8] & 0x3f) | 0x80;
    Ok(id)
}

#[derive(Clone, Copy, Debug)]
pub struct WriteOptions {
    /// Defaults to a fresh UUIDv4. Supply one only for a preallocated
    /// archive identity, deterministic test vector or replay of the same job.
    pub archive_id: Option<[u8; 16]>,
    /// Target page size in bytes, up to 1 MiB. A single record can exceed the target.
    pub page_size: usize,
    pub zstd_level: i32,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            archive_id: None,
            page_size: 65536,
            zstd_level: 3,
        }
    }
}

/// Host-independent attributes. Use None for unknown values.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EntryMetadata {
    pub mode: Option<u16>,
    pub mtime_ns: Option<i64>,
}

/// Logical positions at the last successful entry boundary. Page bytes exclude
/// the eight-byte index magic. No position implies durable storage.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WritePosition {
    pub archive_offset: u64,
    pub entry_count: u64,
    pub page_count: u64,
    pub page_bytes: u64,
    pub descriptor_bytes: u64,
    pub buffered_page_bytes: usize,
}

type Cancel = dyn Fn() -> bool + Send + Sync;

fn check_cancel(cancel: &Cancel) -> Result<()> {
    if cancel() {
        return Err(Error::new(ErrorKind::Cancelled, "write archive"));
    }
    Ok(())
}

fn io_error(operation: &'static str) -> impl FnOnce(io::Error) -> Error {
    move |cause| Error::new(ErrorKind::Unavailable, operation).with_source(cause)
}

fn add_size(a: u64, b: u64) -> Result<u64> {
    a.checked_add(b)
        .ok_or_else(|| Error::new(ErrorKind::ResourceLimit, "represent v1 size"))
}

/// Add paths in strictly increasing UTF-8 byte order with explicit parent
/// directories. Any failed addition invalidates the writer. Drop never finishes
/// the archive. Publish outputs only after successful explicit finalization.
#[must_use = "call finish or finish_with_index to complete the archive"]
pub struct Writer<W, S = Cursor<Vec<u8>>> {
    sink: W,
    id: [u8; 16],
    options: WriteOptions,
    spool: Spool<S>,
    // Scratch storage may partially advance on failure. Only publish the
    // position after the entire operation succeeds.
    position: WritePosition,
    encoder: Option<zstd_safe::CCtx<'static>>,
    previous: String,
    directory_ends: BTreeSet<String>,
    cancel: Box<Cancel>,
    failed: bool,
}

impl<W: Write> Writer<W> {
    /// Buffer the index in memory. For a large index use Writer::with_spools.
    pub fn new(sink: W, options: WriteOptions) -> Result<Self> {
        Self::with_spools(
            sink,
            options,
            Cursor::new(Vec::new()),
            Cursor::new(Vec::new()),
        )
    }
}

impl<W: Write, S: Read + Write + Seek> Writer<W, S> {
    /// Supply two distinct, empty, private scratch streams for pages and
    /// descriptors. Start the archive sink at byte zero. It only needs Write. Pass mutable
    /// references to keep ownership of the streams after finalization.
    pub fn with_spools(sink: W, options: WriteOptions, pages: S, descriptors: S) -> Result<Self> {
        let mut writer = Self::empty(sink, options, pages, descriptors)?;
        let mut header = [0; 32];
        header[..8].copy_from_slice(b"GAGARCH\0");
        header[8] = 1;
        header[16..].copy_from_slice(&writer.id);
        writer
            .sink
            .write_all(&header)
            .map_err(io_error("write archive header"))?;
        Ok(writer)
    }

    /// Rebuild the index for an existing header and complete payloads.
    /// The caller must verify the stored bytes, supply their original entries
    /// in order and position the sink at `end` before appending. No prefix
    /// bytes are written. Both index scratch streams must be empty.
    pub fn with_payload_prefix(
        sink: W,
        mut options: WriteOptions,
        pages: S,
        descriptors: S,
        header: &[u8; 32],
        end: u64,
        entries: impl IntoIterator<Item = Result<Entry>>,
    ) -> Result<Self> {
        let id = crate::index::archive_id(header)?;
        if options.archive_id.is_some_and(|expected| expected != id) {
            return Err(malformed("check prefix archive UUID"));
        }
        options.archive_id = Some(id);
        let mut writer = Self::empty(sink, options, pages, descriptors)?;
        for row in entries {
            let entry = row?;
            if entry.data_offset != writer.position.archive_offset {
                return Err(malformed("check prefix continuity"));
            }
            entry.check_payload(end)?;
            writer.validate(
                &entry.path,
                EntryMetadata {
                    mode: entry.mode,
                    mtime_ns: entry.mtime_ns,
                },
            )?;
            writer.record(&entry)?;
        }
        if writer.position.archive_offset != end {
            return Err(malformed("check prefix end"));
        }
        Ok(writer)
    }

    fn empty(sink: W, options: WriteOptions, pages: S, descriptors: S) -> Result<Self> {
        if !(1..=1 << 20).contains(&options.page_size) {
            return Err(malformed("check page size target"));
        }
        if !(zstd_safe::min_c_level()..=zstd_safe::max_c_level()).contains(&options.zstd_level) {
            return Err(malformed("check Zstandard compression level"));
        }
        let id = match options.archive_id {
            Some(id) => {
                check_id(&id)?;
                id
            }
            None => new_archive_id()?,
        };
        let spool = Spool::new(pages, descriptors, options.page_size)?;
        Ok(Self {
            sink,
            id,
            options,
            position: spool.position(32),
            spool,
            encoder: None,
            previous: String::new(),
            directory_ends: BTreeSet::new(),
            cancel: Box::new(|| false),
            failed: false,
        })
    }

    pub fn archive_id(&self) -> [u8; 16] {
        self.id
    }

    /// Called between chunks during input, encoding and finalization.
    /// Blocking I/O must return control before cancellation can take effect.
    pub fn set_cancel_check(&mut self, cancel: impl Fn() -> bool + Send + Sync + 'static) {
        self.cancel = Box::new(cancel);
    }

    pub fn position(&self) -> WritePosition {
        self.position
    }

    fn ready(&self) -> Result<()> {
        if self.failed {
            return Err(Error::new(
                ErrorKind::Unavailable,
                "writer failed previously",
            ));
        }
        check_cancel(&*self.cancel)
    }

    /// Close the current page and flush the three streams at a checkpoint.
    /// The caller is responsible for syncing and recording durable positions.
    pub fn checkpoint(&mut self) -> Result<WritePosition> {
        let result = self.ready().and_then(|()| {
            self.spool.flush()?;
            self.sink.flush().map_err(io_error("flush archive"))?;
            self.position = self.spool.position(self.position.archive_offset);
            Ok(self.position)
        });
        self.failed = result.is_err();
        result
    }

    pub fn add_directory(&mut self, path: &str, metadata: EntryMetadata) -> Result<Entry> {
        self.add(path, metadata, Codec::Store, None)
    }

    /// Read one file to EOF and return its archive interval and computed digest.
    /// Pass a byte slice or any Read implementation. Empty files always use Store.
    pub fn add_file(
        &mut self,
        path: &str,
        metadata: EntryMetadata,
        codec: Codec,
        mut input: impl Read,
    ) -> Result<Entry> {
        self.add(path, metadata, codec, Some(&mut input))
    }

    fn add(
        &mut self,
        path: &str,
        metadata: EntryMetadata,
        codec: Codec,
        input: Option<&mut dyn Read>,
    ) -> Result<Entry> {
        // An error can leave partial payload bytes in a non-seekable sink.
        // Refuse all subsequent operations, including finish.
        let ready = self.ready();
        self.failed = true;
        ready?;
        self.validate(path, metadata)?;
        let mut entry = Entry {
            path: path.to_owned(),
            kind: EntryKind::Directory,
            codec,
            mode: metadata.mode,
            mtime_ns: metadata.mtime_ns,
            data_offset: self.position.archive_offset,
            stored_size: 0,
            original_size: 0,
            content_digest: [0; 32],
        };
        if let Some(input) = input {
            entry.kind = EntryKind::File;
            encode::file(
                input,
                &mut self.sink,
                &mut entry,
                self.options.zstd_level,
                &mut self.encoder,
                &*self.cancel,
            )?;
        }
        self.record(&entry)?;
        self.failed = false;
        Ok(entry)
    }

    fn validate(&mut self, path: &str, metadata: EntryMetadata) -> Result<()> {
        check_path(path)?;
        if path <= self.previous.as_str() {
            return Err(malformed("check strict archive path order"));
        }
        if metadata.mode.is_some_and(|m| m > 0o777) || metadata.mtime_ns == Some(i64::MIN) {
            return Err(malformed("check entry metadata"));
        }

        // Descendants of p are exactly in [p/, p0). Keep the upper bounds
        // still ahead of us. A sibling such as p- can occur before p/x.
        while self
            .directory_ends
            .first()
            .is_some_and(|end| end.as_str() <= path)
        {
            self.directory_ends.pop_first();
        }
        if let Some((parent, _)) = path.rsplit_once('/')
            && !self.directory_ends.contains(&format!("{parent}0"))
        {
            return Err(malformed("check parent directory"));
        }
        Ok(())
    }

    fn record(&mut self, entry: &Entry) -> Result<()> {
        if entry.kind == EntryKind::Directory {
            self.directory_ends.insert(format!("{}0", entry.path));
        }
        self.spool.push(entry)?;
        self.position = self
            .spool
            .position(add_size(self.position.archive_offset, entry.stored_size)?);
        self.previous.clone_from(&entry.path);
        Ok(())
    }

    /// Complete and flush the archive. No output is published by the library.
    pub fn finish(self) -> Result<ArchiveInfo> {
        self.finish_with_index(io::sink())
    }

    /// Append the embedded index while mirroring exactly those bytes to the
    /// sidecar. Keep both outputs private until both flushes have succeeded.
    pub fn finish_with_index(mut self, mut index: impl Write) -> Result<ArchiveInfo> {
        self.ready()?;
        self.spool.finish(
            self.id,
            self.position.archive_offset,
            &mut self.sink,
            &mut index,
            &*self.cancel,
        )
    }
}
