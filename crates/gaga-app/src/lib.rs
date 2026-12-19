//! Application contracts shared by the CLI, desktop client, and bindings.
//! Local packing itself is planned for step 04.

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

/// Inputs for a local pack operation. Paths belong to the host filesystem.
#[derive(Clone, Debug)]
pub struct PackOptions {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub compression: Compression,
    pub create_external_index: bool,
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

impl OperationContext<'_> {
    /// Stop if cancellation was requested before or during the callback.
    pub fn report(&mut self, progress: Progress) -> Result<()> {
        self.cancellation.check()?;
        (self.on_progress)(progress);
        self.cancellation.check()
    }
}
