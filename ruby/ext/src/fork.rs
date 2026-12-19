//! Handles and fork(2). A child process has none of the native threads of its
//! parent, but it inherits their memory, open files and sockets.

use gaga_core::{Error, ErrorKind, Result};
use std::process;
use std::sync::OnceLock;

fn foreign() -> Error {
    Error::new(
        ErrorKind::Unsupported,
        "handle belongs to the process before fork. Create a new one in this process",
    )
}

/// The process in which something was created.
#[derive(Clone, Copy)]
pub struct Process(u32);

static LOADED: OnceLock<Process> = OnceLock::new();

impl Process {
    /// The process that loaded the module. Its first call is in `init`.
    pub fn loaded() -> Self {
        *LOADED.get_or_init(Self::current)
    }
    pub fn current() -> Self {
        Self(process::id())
    }
    pub fn is_current(self) -> bool {
        self.0 == process::id()
    }
    /// Refuse to share a thread, a connection or an output with the parent.
    pub fn require(self) -> Result<()> {
        match self.is_current() {
            true => Ok(()),
            false => Err(foreign()),
        }
    }
}

/// A value that only its own process may use or clean up. Dropping it in a
/// child would remove or flush files that the parent is still writing.
pub struct Home<T> {
    process: Process,
    value: Option<T>,
}

impl<T> Home<T> {
    pub fn new(value: T) -> Self {
        Self {
            process: Process::current(),
            value: Some(value),
        }
    }
    pub fn require(&self) -> Result<()> {
        self.process.require()
    }
    pub fn get(&mut self) -> Result<&mut T> {
        self.require()?;
        self.value.as_mut().ok_or_else(foreign)
    }
    pub fn take(mut self) -> Result<T> {
        self.require()?;
        self.value.take().ok_or_else(foreign)
    }
}

impl<T> Drop for Home<T> {
    fn drop(&mut self) {
        if !self.process.is_current() {
            std::mem::forget(self.value.take());
        }
    }
}
