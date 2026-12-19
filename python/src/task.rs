//! Worker threads. A task reports results and progress to the calling thread,
//! which alone handles signals and calls back into Python.

use crate::errors::{Failure, TICK};
use gaga_app::{CancellationToken, OperationContext, Progress};
use gaga_core::{Error, ErrorKind, Result};
use pyo3::exceptions::{PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// How long a cancelled worker that only reads may take to stop by itself.
/// Only one that waits for a server needs longer.
const GRACE: Duration = Duration::from_millis(100);

/// State shared with a worker. Channels and thread::park wait on a semaphore
/// that belongs to the thread on macOS and breaks when the process forks. A
/// condition variable belongs to one call or iterator instead.
#[derive(Default)]
struct Shared<T> {
    state: Mutex<T>,
    changed: Condvar,
}

impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, T> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update<R>(&self, change: impl FnOnce(&mut T) -> R) -> R {
        let result = change(&mut self.lock());
        self.changed.notify_all();
        result
    }

    fn wait(&self, pending: impl FnMut(&mut T) -> bool) -> MutexGuard<'_, T> {
        self.changed
            .wait_while(self.lock(), pending)
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn wait_for(&self, limit: Duration, pending: impl FnMut(&mut T) -> bool) -> MutexGuard<'_, T> {
        self.changed
            .wait_timeout_while(self.lock(), limit, pending)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }
}

/// Measures the grace period from the first time a token is seen cancelled.
#[derive(Default)]
struct Patience(Option<Instant>);

impl Patience {
    fn exhausted(&mut self, token: &CancellationToken) -> bool {
        token.check().is_err() && self.0.get_or_insert_with(Instant::now).elapsed() >= GRACE
    }
}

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

#[derive(Default)]
struct Status {
    // Keep only the newest counters. They are cumulative.
    progress: Option<Progress>,
    done: bool,
}

struct Done<'a>(&'a Shared<Status>);

impl Drop for Done<'_> {
    fn drop(&mut self) {
        self.0.update(|status| status.done = true);
    }
}

/// The worker's side of one call.
fn work<T>(
    status: &Shared<Status>,
    token: CancellationToken,
    operation: impl FnOnce(&mut OperationContext<'_>) -> Result<T>,
) -> Result<T> {
    // Wakes the caller even after a panic.
    let _done = Done(status);
    let mut report = |progress| status.lock().progress = Some(progress);
    let mut ctx = OperationContext::new(&mut report);
    ctx.cancellation = token;
    operation(&mut ctx)
}

/// The calling thread's side of one call.
struct Caller<'a> {
    status: &'a Shared<Status>,
    token: &'a CancellationToken,
    progress: Option<Callback>,
}

impl Caller<'_> {
    fn notify(&self, py: Python<'_>) -> PyResult<()> {
        let pending = self.status.lock().progress.take();
        if let (Some(Callback(callback)), Some(progress)) = (&self.progress, pending) {
            callback.call1(py, (crate::types::progress(py, progress)?,))?;
        }
        Ok(())
    }

    /// Handle signals and progress until the worker is done. The first
    /// exception cancels the operation. False means that a cancelled worker
    /// still runs, which only happens if the caller may leave it behind.
    fn wait(&self, may_leave: bool) -> (bool, Option<PyErr>) {
        let mut interrupted = None;
        let mut patience = Patience::default();
        loop {
            if self.status.wait_for(TICK, |status| !status.done).done {
                return (true, interrupted);
            }
            if interrupted.is_none() {
                let outcome = Python::attach(|py| {
                    py.check_signals()?;
                    self.notify(py)
                });
                if let Err(error) = outcome {
                    self.token.cancel();
                    interrupted = Some(error);
                }
            }
            if may_leave && patience.exhausted(self.token) {
                return (false, interrupted);
            }
        }
    }

    fn finish<T>(
        self,
        py: Python<'_>,
        result: thread::Result<Result<T>>,
        interrupted: Option<PyErr>,
    ) -> PyResult<T> {
        if let Some(error) = interrupted {
            return Err(error);
        }
        let result = result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        let value = result.map_err(|error| Failure::native(error).into_py(py))?;
        self.notify(py)?;
        Ok(value)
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
    let token = cancel.unwrap_or_default();
    let status = Shared::default();
    let caller = Caller {
        status: &status,
        token: &token,
        progress,
    };
    let (result, interrupted) = py.detach(|| {
        thread::scope(|scope| {
            let worker = scope.spawn(|| work(&status, token.clone(), operation));
            let (_, interrupted) = caller.wait(false);
            (worker.join(), interrupted)
        })
    });
    caller.finish(py, result, interrupted)
}

/// Run a call that changes nothing outside this process. A cancelled one that
/// waits for a server is left to end by itself. It never calls into Python.
pub fn run_read_only<T: Send + 'static>(
    py: Python<'_>,
    cancel: Option<CancellationToken>,
    progress: Option<Callback>,
    operation: impl FnOnce(&mut OperationContext<'_>) -> Result<T> + Send + 'static,
) -> PyResult<T> {
    let token = cancel.unwrap_or_default();
    let status = Arc::new(Shared::default());
    let worker = spawn({
        let (status, token) = (status.clone(), token.clone());
        move || work(&status, token, operation)
    })?;
    let caller = Caller {
        status: &status,
        token: &token,
        progress,
    };
    let (result, interrupted) = py.detach(|| {
        let (done, interrupted) = caller.wait(true);
        let result = if done {
            worker.join()
        } else {
            Ok(Err(cancelled("continue operation")))
        };
        (result, interrupted)
    });
    caller.finish(py, result, interrupted)
}

fn spawn<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> PyResult<JoinHandle<T>> {
    Ok(thread::Builder::new()
        .name("gagarchive".into())
        .spawn(work)?)
}

fn cancelled(operation: &'static str) -> Error {
    Error::new(ErrorKind::Cancelled, operation)
}

/// Items that wait for the consumer before the producer pauses.
const QUEUE: usize = 2;

struct Queue<T> {
    items: VecDeque<std::result::Result<T, Failure>>,
    // Set by the consumer and by the producer.
    closed: bool,
    done: bool,
}

/// Results produced in the background with at most two waiting items.
pub struct Feed<T> {
    queue: Arc<Shared<Queue<T>>>,
    worker: Option<JoinHandle<()>>,
    // The caller's token can also serve other operations. Closing the feed
    // must not cancel it, so the producer gets a token of its own.
    cancel: CancellationToken,
    stop: CancellationToken,
    read_only: bool,
    // The process that has the producer's thread. A fork copies only this handle.
    home: u32,
}

/// The producing side. Sending fails once the consumer has gone away.
pub struct Outlet<T> {
    queue: Arc<Shared<Queue<T>>>,
    cancel: CancellationToken,
}

impl<T> Outlet<T> {
    /// Notice the caller's cancellation even while nobody waits for an item.
    pub fn check(&self) -> Result<()> {
        self.cancel.check()
    }

    pub fn send(&self, item: T) -> Result<()> {
        self.push(Ok(item))
    }

    fn push(&self, item: std::result::Result<T, Failure>) -> Result<()> {
        let mut queue = self
            .queue
            .wait(|queue| queue.items.len() >= QUEUE && !queue.closed);
        if queue.closed {
            return Err(cancelled("stop reading"));
        }
        queue.items.push_back(item);
        drop(queue);
        self.queue.changed.notify_all();
        Ok(())
    }
}

impl<T> Drop for Outlet<T> {
    fn drop(&mut self) {
        self.queue.update(|queue| queue.done = true);
    }
}

impl<T: Send + 'static> Feed<T> {
    pub fn spawn(
        cancel: Option<CancellationToken>,
        produce: impl FnOnce(&Outlet<T>, CancellationToken) -> Result<()> + Send + 'static,
    ) -> PyResult<Self> {
        let queue = Arc::new(Shared {
            state: Mutex::new(Queue {
                items: VecDeque::new(),
                closed: false,
                done: false,
            }),
            changed: Condvar::new(),
        });
        let cancel = cancel.unwrap_or_default();
        let stop = CancellationToken::default();
        if cancel.check().is_err() {
            stop.cancel();
        }
        let outlet = Outlet {
            queue: queue.clone(),
            cancel: cancel.clone(),
        };
        let token = stop.clone();
        let worker = spawn(move || {
            if let Err(error) = produce(&outlet, token) {
                let _ = outlet.push(Err(error.into()));
            }
        })?;
        Ok(Self {
            queue,
            worker: Some(worker),
            cancel,
            stop,
            read_only: false,
            home: std::process::id(),
        })
    }

    /// The producer changes nothing outside this process and never calls into
    /// Python. Nobody has to wait for it while a server does not answer.
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// Wait for one item. None marks the end only if the producer succeeded.
    pub fn next(&mut self, py: Python<'_>) -> PyResult<Option<T>> {
        if self.worker.is_none() {
            return Ok(None);
        }
        if self.foreign() {
            return Err(PyRuntimeError::new_err(
                "opened by the parent process before fork, open it again in this process",
            ));
        }
        let mut patience = Patience::default();
        let item = loop {
            if self.cancel.check().is_err() {
                self.stop.cancel();
            }
            let shared = &self.queue;
            let (item, done) = py.detach(|| {
                let mut queue =
                    shared.wait_for(TICK, |queue| queue.items.is_empty() && !queue.done);
                (queue.items.pop_front(), queue.done)
            });
            if item.is_some() || done {
                break item;
            }
            py.check_signals()?;
            if self.read_only && patience.exhausted(&self.cancel) {
                self.release();
                return Err(Failure::native(cancelled("continue operation")).into_py(py));
            }
        };
        match item {
            Some(Ok(item)) => {
                self.queue.changed.notify_all();
                Ok(Some(item))
            }
            Some(Err(failure)) => {
                self.close(py);
                Err(failure.into_py(py))
            }
            None => {
                let worker = self.worker.take();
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
        let Some(worker) = self.release() else {
            return;
        };
        let (shared, read_only) = (&self.queue, self.read_only);
        py.detach(|| {
            if !read_only || shared.wait_for(GRACE, |queue| !queue.done).done {
                let _ = worker.join();
            }
        });
    }
}

impl<T> Feed<T> {
    fn foreign(&self) -> bool {
        self.home != std::process::id()
    }

    /// Ask the producer to stop. Returns its thread if this process has one.
    fn release(&mut self) -> Option<JoinHandle<()>> {
        let worker = self.worker.take()?;
        self.stop.cancel();
        if self.foreign() {
            // The producer could have held the lock during the fork, and the
            // system may have given its thread ID to another thread since.
            std::mem::forget(worker);
            return None;
        }
        let unread = self.queue.update(|queue| {
            queue.closed = true;
            std::mem::take(&mut queue.items)
        });
        // Dropping an exception can run Python code. The lock is free again.
        drop(unread);
        Some(worker)
    }
}

impl<T> Drop for Feed<T> {
    fn drop(&mut self) {
        // Ask an abandoned producer to stop without blocking the collector.
        self.release();
    }
}
