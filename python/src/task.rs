//! Worker threads. A task reports results and progress to the calling thread,
//! which alone handles signals and calls back into Python.

use crate::errors::{Failure, TICK};
use gaga_app::{CancellationToken, OperationContext, Progress};
use gaga_core::{Error, ErrorKind, Result};
use pyo3::exceptions::{PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, channel, sync_channel};
use std::sync::{Mutex, PoisonError};
use std::thread::{self, JoinHandle};

/// A progress callback. A wrong type is rejected before any work starts.
pub struct Callback(Py<PyAny>);

impl<'py> FromPyObject<'_, 'py> for Callback {
    type Error = PyErr;
    fn extract(value: Borrowed<'_, 'py, PyAny>) -> PyResult<Self> {
        if !value.is_callable() {
            return Err(PyTypeError::new_err("progress must be callable"));
        }
        Ok(Self(value.to_owned().unbind()))
    }
}

/// Run one Application API call. An interrupt or an exception in the progress
/// callback cancels the operation and waits for it to stop cleanly.
pub fn run<T: Send>(
    py: Python<'_>,
    cancel: Option<CancellationToken>,
    progress: Option<Callback>,
    operation: impl FnOnce(&mut OperationContext<'_>) -> Result<T> + Send,
) -> PyResult<T> {
    let cancellation = cancel.unwrap_or_default();
    let latest = Mutex::new(None);
    // Keep only the newest counters. They are cumulative.
    let notify = |py: Python<'_>| -> PyResult<()> {
        let pending: Option<Progress> =
            latest.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let (Some(Callback(callback)), Some(progress)) = (&progress, pending) {
            callback.call1(py, (crate::types::progress(py, progress)?,))?;
        }
        Ok(())
    };
    let (result, interrupted) = py.detach(|| {
        thread::scope(|scope| {
            let (done, finished) = channel::<()>();
            let token = cancellation.clone();
            let latest = &latest;
            let worker = scope.spawn(move || {
                // Dropping the sender wakes the caller, even after a panic.
                let _done = done;
                let mut report = |progress| {
                    *latest.lock().unwrap_or_else(PoisonError::into_inner) = Some(progress);
                };
                let mut ctx = OperationContext::new(&mut report);
                ctx.cancellation = token;
                operation(&mut ctx)
            });
            let mut interrupted = None;
            while finished.recv_timeout(TICK) == Err(RecvTimeoutError::Timeout) {
                if interrupted.is_some() {
                    continue;
                }
                let outcome = Python::attach(|py| {
                    py.check_signals()?;
                    notify(py)
                });
                if let Err(error) = outcome {
                    cancellation.cancel();
                    interrupted = Some(error);
                }
            }
            (worker.join(), interrupted)
        })
    });
    if let Some(error) = interrupted {
        return Err(error);
    }
    let result = result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    let value = result.map_err(|error| Failure::native(error).into_py(py))?;
    notify(py)?;
    Ok(value)
}

type Items<T> = Receiver<std::result::Result<T, Failure>>;

/// Results produced in the background with at most two waiting items.
pub struct Feed<T> {
    // Receiver is not Sync. Only exclusive access ever reaches it.
    items: Mutex<Option<Items<T>>>,
    worker: Option<JoinHandle<()>>,
    // The caller's token can also serve other operations. Closing the feed
    // must not cancel it, so the producer gets a token of its own.
    cancel: CancellationToken,
    stop: CancellationToken,
}

/// The producing side. Sending fails once the consumer has gone away.
pub struct Outlet<T> {
    items: SyncSender<std::result::Result<T, Failure>>,
    cancel: CancellationToken,
}

impl<T> Outlet<T> {
    /// Notice the caller's cancellation even while nobody waits for an item.
    pub fn check(&self) -> Result<()> {
        self.cancel.check()
    }

    pub fn send(&self, item: T) -> Result<()> {
        self.items
            .send(Ok(item))
            .map_err(|_| Error::new(ErrorKind::Cancelled, "stop reading"))
    }
}

impl<T: Send + 'static> Feed<T> {
    pub fn spawn(
        cancel: Option<CancellationToken>,
        produce: impl FnOnce(&Outlet<T>, CancellationToken) -> Result<()> + Send + 'static,
    ) -> PyResult<Self> {
        let (sender, items) = sync_channel(2);
        let cancel = cancel.unwrap_or_default();
        let stop = CancellationToken::default();
        if cancel.check().is_err() {
            stop.cancel();
        }
        let outlet = Outlet {
            items: sender,
            cancel: cancel.clone(),
        };
        let token = stop.clone();
        let worker = thread::Builder::new()
            .name("gagarchive".into())
            .spawn(move || {
                if let Err(error) = produce(&outlet, token) {
                    let _ = outlet.items.send(Err(error.into()));
                }
            })?;
        Ok(Self {
            items: Mutex::new(Some(items)),
            worker: Some(worker),
            cancel,
            stop,
        })
    }

    fn items(&mut self) -> &mut Option<Items<T>> {
        self.items.get_mut().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait for one item. None marks the end only if the producer succeeded.
    pub fn next(&mut self, py: Python<'_>) -> PyResult<Option<T>> {
        let Self {
            items,
            cancel,
            stop,
            ..
        } = self;
        let Some(items) = items.get_mut().unwrap_or_else(PoisonError::into_inner) else {
            return Ok(None);
        };
        let item = loop {
            if cancel.check().is_err() {
                stop.cancel();
            }
            let exclusive = &mut *items;
            match py.detach(move || exclusive.recv_timeout(TICK)) {
                Err(RecvTimeoutError::Timeout) => py.check_signals()?,
                Ok(item) => break Some(item),
                Err(RecvTimeoutError::Disconnected) => break None,
            }
        };
        match item {
            Some(Ok(item)) => Ok(Some(item)),
            Some(Err(failure)) => {
                self.close(py);
                Err(failure.into_py(py))
            }
            None => {
                let worker = self.worker.take();
                *self.items() = None;
                match py.detach(|| worker.map(JoinHandle::join)) {
                    Some(Err(_)) => Err(PyRuntimeError::new_err("background reader panicked")),
                    _ => Ok(None),
                }
            }
        }
    }

    /// Whether the producer has finished, failed or been closed. An
    /// interrupted call to next() leaves it running.
    pub fn ended(&self) -> bool {
        self.worker.is_none()
    }

    /// Stop the producer and wait until it no longer uses any file object.
    pub fn close(&mut self, py: Python<'_>) {
        self.stop.cancel();
        *self.items() = None;
        if let Some(worker) = self.worker.take() {
            py.detach(|| {
                let _ = worker.join();
            });
        }
    }
}

impl<T> Drop for Feed<T> {
    fn drop(&mut self) {
        // Ask an abandoned producer to stop without blocking the collector.
        self.stop.cancel();
    }
}
