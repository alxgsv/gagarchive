//! Application contracts shared by the CLI, desktop client, and bindings.
//! Operations accept an explicit context for progress and cancellation.

mod archive;
mod extract;
mod selection;
pub use selection::Selection;
#[cfg(feature = "http")]
pub mod http;
mod job;
mod local;
pub use job::{JobFailure, JobPhase};
pub use pack::jobs::{PackJobStatus, PackJobs};
mod pack;
#[cfg(any(feature = "http", feature = "s3"))]
mod remote;
#[cfg(feature = "s3")]
pub mod s3;
#[cfg(feature = "http")]
pub use http::{HttpOptions, HttpSource};

pub use archive::{index, list, verify};
pub use extract::extract;
pub use gaga_core::{ArchiveInfo, Codec, Entry, EntryKind, Pairing, ReadOptions};
pub use pack::pack;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub use gaga_core::{Error, ErrorKind, Result};

/// Automatic codec selection belongs to the application.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Compression {
    Auto,
    Store,
    Zstandard,
}

/// Pack a local source into a filesystem path or an explicit S3 destination.
#[derive(Clone, Debug)]
pub struct PackOptions<D = PathBuf> {
    pub source: PathBuf,
    pub destination: D,
    pub compression: Compression,
    pub create_external_index: bool,
    pub limits: Limits,
    /// Optional byte ceiling on the SQLite inventory file (excludes journals and spools).
    pub max_inventory_bytes: Option<u64>,
}

/// Returned only after the requested outputs have been published.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackReport {
    pub archive_id: [u8; 16],
    pub archive_size: u64,
    pub index_size: u64,
    pub entries: u64,
}

/// Cumulative counters for one operation, independent of how a client displays them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Progress {
    pub completed_entries: u64,
    pub input_bytes: u64,
    pub output_bytes: u64,
}

/// Clone to request cooperative cancellation from another thread.
#[derive(Clone, Debug, Default)]
pub struct CancellationToken(Arc<AtomicBool>);

impl CancellationToken {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn check(&self) -> Result<()> {
        if self.0.load(Ordering::Relaxed) {
            return Err(Error::new(ErrorKind::Cancelled, "continue operation"));
        }
        Ok(())
    }
}

/// Callbacks run on the operation's thread. Hosts can forward events to a queue.
pub struct OperationContext<'a> {
    pub cancellation: CancellationToken,
    pub on_progress: &'a mut dyn FnMut(Progress),
}

impl<'a> OperationContext<'a> {
    pub fn new(on_progress: &'a mut dyn FnMut(Progress)) -> Self {
        Self {
            cancellation: CancellationToken::default(),
            on_progress,
        }
    }

    /// Stop if cancellation was requested before or during the callback.
    pub fn report(&mut self, progress: Progress) -> Result<()> {
        self.cancellation.check()?;
        (self.on_progress)(progress);
        self.cancellation.check()
    }
}

/// Local resource policy. The decoded byte limit also applies to the entire
/// selected extraction and to the uncompressed input of a pack operation.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub read: ReadOptions,
    pub max_entries: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            read: ReadOptions::default(),
            max_entries: u64::MAX,
        }
    }
}

impl PackOptions {
    pub fn new(source: impl Into<PathBuf>, destination: impl Into<PathBuf>) -> Self {
        Self {
            source: source.into(),
            destination: destination.into(),
            compression: Compression::Auto,
            create_external_index: false,
            max_inventory_bytes: None,
            limits: Limits::default(),
        }
    }
}

/// An explicit local or remote object. Network access is never inferred from a local path.
#[derive(Clone, Debug)]
pub enum ArchiveSource {
    Local(PathBuf),
    #[cfg(feature = "s3")]
    S3 {
        object: s3::S3Source,
        index: Option<s3::S3Source>,
    },
    #[cfg(feature = "http")]
    Http {
        object: HttpSource,
        index: Option<HttpSource>,
    },
}

/// Local archives check a sibling .ggi when present unless embedded_only is set.
#[derive(Clone, Debug)]
pub struct ArchiveOptions {
    pub source: ArchiveSource,
    pub embedded_only: bool,
    pub limits: Limits,
}
impl ArchiveOptions {
    pub fn new(source: impl Into<PathBuf>) -> Self {
        Self {
            source: ArchiveSource::Local(source.into()),
            embedded_only: false,
            limits: Limits::default(),
        }
    }
}

#[cfg(feature = "http")]
impl ArchiveOptions {
    /// Reuse one pinned HTTP source across operations. Supply an explicit
    /// second source to match a detached index against its archive.
    pub fn http(object: HttpSource, index: Option<HttpSource>) -> Self {
        Self {
            source: ArchiveSource::Http { object, index },
            embedded_only: false,
            limits: Limits::default(),
        }
    }
}

#[cfg(feature = "s3")]
impl ArchiveOptions {
    /// Use a pinned S3 object alone or pair it with an explicitly opened index.
    pub fn s3(object: s3::S3Source, index: Option<s3::S3Source>) -> Self {
        Self {
            source: ArchiveSource::S3 { object, index },
            embedded_only: false,
            limits: Limits::default(),
        }
    }
}

/// None selects the entire archive. A directory selects itself and its descendants.
#[derive(Clone, Debug)]
pub struct ExtractOptions {
    pub archive: ArchiveOptions,
    pub path: Option<String>,
    pub destination: PathBuf,
}
impl ExtractOptions {
    pub fn new(source: impl Into<PathBuf>) -> Self {
        Self::from_archive(ArchiveOptions::new(source))
    }

    pub fn from_archive(archive: ArchiveOptions) -> Self {
        Self {
            archive,
            path: None,
            destination: ".".into(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct IndexReport {
    pub destination: PathBuf,
    pub info: ArchiveInfo,
}

#[derive(Clone, Debug)]
pub struct ReadReport {
    /// The pairing observed by the same reader that produced the result.
    pub pairing: Pairing,
    /// Pin the index across a subsequent extraction, even if a UUID is reused.
    pub root_digest: [u8; 32],
    pub info: ArchiveInfo,
    pub progress: Progress,
}
