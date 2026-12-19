//! Work on a native thread, which never touches Ruby. The calling Ruby thread
//! waits without the VM lock, answers requests for its IO objects, reports
//! progress and handles interrupts.

use crate::errors::{Failure, OrRaise, RbResult};
use crate::fork::Process;
use crate::gvl;
use gaga_app::{CancellationToken, OperationContext, Progress};
use gaga_core::{Error, ErrorKind, Result};
use magnus::{IntoValue, RString, Ruby, Value};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// How often progress is reported and a caller's token is checked.
const TICK: Duration = Duration::from_millis(50);

/// Batches that wait for a slow consumer.
const QUEUED: usize = 2;

/// Creates a Ruby object from a result, later and on a Ruby thread.
type Convert = Box<dyn FnOnce(&Ruby) -> Value + Send>;

/// Something only Ruby can do with one of the caller's IO objects.
pub enum Request {
    Read {
        source: usize,
        offset: u64,
        length: usize,
    },
    Write {
        sink: usize,
        data: Vec<u8>,
    },
    Flush {
        sink: usize,
    },
}

#[derive(Default)]
struct State {
    interrupted: bool,
    cancelled: bool,
    finished: bool,
    request: Option<Request>,
    reply: Option<Vec<u8>>,
    items: VecDeque<Convert>,
    progress: Option<Progress>,
}

/// The connection between a native thread and its caller.
#[derive(Default)]
pub struct Exchange {
    state: Mutex<State>,
    changed: Condvar,
}

enum Event {
    Interrupted,
    Request(Request),
    Item(Convert),
    Progress(Progress),
    Finished,
}

pub fn cancelled() -> Error {
    Error::new(ErrorKind::Cancelled, "continue operation")
}

impl Exchange {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state());
        self.changed.notify_all();
    }

    fn wait(&self, state: MutexGuard<'_, State>, limit: Option<Duration>) {
        match limit {
            Some(limit) => drop(self.changed.wait_timeout(state, limit)),
            None => drop(self.changed.wait(state)),
        }
    }

    pub fn cancel(&self) {
        self.update(|state| state.cancelled = true);
    }
    pub fn is_cancelled(&self) -> bool {
        self.state().cancelled
    }
    pub fn check(&self) -> Result<()> {
        match self.is_cancelled() {
            true => Err(cancelled()),
            false => Ok(()),
        }
    }

    /// Wait on the native thread until Ruby has done its part.
    pub fn call(&self, request: Request) -> Result<Vec<u8>> {
        let mut request = Some(request);
        loop {
            let mut state = self.state();
            if state.cancelled {
                return Err(cancelled());
            }
            if request.is_some() {
                state.request = request.take();
                state.reply = None;
                self.changed.notify_all();
            }
            if let Some(reply) = state.reply.take() {
                return Ok(reply);
            }
            self.wait(state, None);
        }
    }

    /// Queue a batch. Wait for a slow consumer, but not after it has gone or
    /// after its token has been cancelled.
    fn offer(&self, item: Convert, watch: &CancellationToken) -> Result<()> {
        loop {
            watch.check()?;
            let mut state = self.state();
            if state.cancelled {
                return Err(cancelled());
            }
            if state.items.len() < QUEUED {
                state.items.push_back(item);
                self.changed.notify_all();
                return Ok(());
            }
            self.wait(state, Some(TICK));
        }
    }
}

/// What an operation that was interrupted leaves behind.
#[derive(Clone, Copy, PartialEq)]
enum Cleanup {
    /// It must stop and remove its files before Ruby goes on.
    Wait,
    /// It only reads. Its thread ends at the next check, which can take until
    /// the timeout of a slow server, and nobody has to wait for that.
    Nothing,
}

/// An operation in progress. See Gagarchive::Operations for its use.
#[magnus::wrap(class = "Gagarchive::Native::Task", free_immediately)]
pub struct Task {
    process: Process,
    exchange: Arc<Exchange>,
    /// Stops the operation itself.
    stop: CancellationToken,
    /// The caller's token if `wait` must check it. The operation itself may
    /// notice it late or not at all.
    watch: Option<CancellationToken>,
    cleanup: Cleanup,
    reported: Mutex<Instant>,
    result: Arc<Mutex<Option<std::result::Result<Convert, Failure>>>>,
}

fn convert(value: impl IntoValue + Send + 'static) -> Convert {
    Box::new(|ruby| value.into_value_with(ruby))
}

impl Task {
    fn spawn(
        stop: CancellationToken,
        watch: Option<CancellationToken>,
        cleanup: Cleanup,
        work: impl FnOnce(&Arc<Exchange>) -> Result<Convert> + Send + 'static,
    ) -> Result<Self> {
        let exchange = Arc::<Exchange>::default();
        let result = Arc::new(Mutex::new(None));
        let task = Self {
            process: Process::current(),
            exchange: Arc::clone(&exchange),
            stop,
            watch,
            cleanup,
            reported: Mutex::new(Instant::now()),
            result: Arc::clone(&result),
        };
        // The thread is detached. If necessary, `stop` waits for its work.
        thread::Builder::new()
            .name("gagarchive".into())
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| work(&exchange)));
                let outcome = outcome.unwrap_or_else(|_| {
                    Err(Error::new(
                        ErrorKind::Unavailable,
                        "background thread panicked",
                    ))
                });
                *result.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(outcome.map_err(Failure::from));
                exchange.update(|state| state.finished = true);
            })
            .map_err(crate::errors::unavailable("start background thread"))?;
        Ok(task)
    }

    /// Run one Application API call. Interrupting it cancels the token.
    pub fn run<T: IntoValue + Send + 'static>(
        cancel: Option<CancellationToken>,
        operation: impl FnOnce(&mut OperationContext<'_>) -> Result<T> + Send + 'static,
    ) -> Result<Self> {
        Self::call(cancel, Cleanup::Wait, operation)
    }

    /// Like `run` for a call that changes nothing, neither here nor on a
    /// server. An interrupt does not wait for it.
    pub fn read<T: IntoValue + Send + 'static>(
        cancel: Option<CancellationToken>,
        operation: impl FnOnce(&mut OperationContext<'_>) -> Result<T> + Send + 'static,
    ) -> Result<Self> {
        Self::call(cancel, Cleanup::Nothing, operation)
    }

    fn call<T: IntoValue + Send + 'static>(
        cancel: Option<CancellationToken>,
        cleanup: Cleanup,
        operation: impl FnOnce(&mut OperationContext<'_>) -> Result<T> + Send + 'static,
    ) -> Result<Self> {
        let watch = cancel.clone().filter(|_| cleanup == Cleanup::Nothing);
        let stop = cancel.unwrap_or_default();
        let token = stop.clone();
        Self::spawn(stop, watch, cleanup, move |exchange| {
            // Keep only the newest counters. They are cumulative.
            let mut report = |progress| exchange.state().progress = Some(progress);
            let mut ctx = OperationContext::new(&mut report);
            ctx.cancellation = token;
            operation(&mut ctx).map(convert)
        })
    }

    /// Produce batches in the background. Closing the listing must not cancel
    /// the caller's token, which can also serve other operations.
    pub fn list<T: IntoValue + Send + 'static>(
        cancel: Option<CancellationToken>,
        size: usize,
        produce: impl FnOnce(CancellationToken, &mut dyn FnMut(T) -> Result<()>) -> Result<()>
        + Send
        + 'static,
    ) -> Result<Self> {
        let stop = CancellationToken::default();
        let token = stop.clone();
        let watch = cancel.unwrap_or_default();
        Self::spawn(
            stop,
            Some(watch.clone()),
            Cleanup::Nothing,
            move |exchange| {
                let send = |batch: &mut Vec<T>| {
                    let batch = std::mem::take(batch);
                    let items: Convert =
                        Box::new(|ruby| ruby.ary_from_iter(batch).into_value_with(ruby));
                    exchange.offer(items, &watch)
                };
                watch.check()?;
                let mut batch = Vec::new();
                let result = produce(token, &mut |item| {
                    watch.check()?;
                    batch.push(item);
                    match batch.len() == size {
                        true => send(&mut batch),
                        false => Ok(()),
                    }
                });
                // Deliver what precedes a failure.
                if !batch.is_empty() {
                    send(&mut batch)?;
                }
                result.map(|()| convert(()))
            },
        )
    }

    /// Run work that uses IO objects of the caller.
    pub fn exchange<T: IntoValue + Send + 'static>(
        work: impl FnOnce(&Arc<Exchange>) -> Result<T> + Send + 'static,
    ) -> Result<Self> {
        Self::spawn(
            CancellationToken::default(),
            None,
            Cleanup::Wait,
            |exchange| work(exchange).map(convert),
        )
    }

    fn next_event(&self, progress: bool) -> Event {
        loop {
            let mut state = self.exchange.state();
            if std::mem::take(&mut state.interrupted) {
                return Event::Interrupted;
            }
            if let Some(request) = state.request.take() {
                return Event::Request(request);
            }
            if let Some(item) = state.items.pop_front() {
                self.exchange.changed.notify_all();
                return Event::Item(item);
            }
            if state.finished {
                return Event::Finished;
            }
            if progress {
                let mut reported = self.reported.lock().unwrap_or_else(PoisonError::into_inner);
                if reported.elapsed() >= TICK
                    && let Some(progress) = state.progress.take()
                {
                    *reported = Instant::now();
                    return Event::Progress(progress);
                }
            }
            if let Some(watch) = &self.watch
                && watch.check().is_err()
            {
                return Event::Interrupted;
            }
            let poll = progress || self.watch.is_some();
            self.exchange.wait(state, poll.then_some(TICK));
        }
    }

    /// Wait for something to do. Return nil when the operation has finished.
    pub fn wait(ruby: &Ruby, this: &Self, progress: bool) -> RbResult<Value> {
        this.process.require().or_raise(ruby)?;
        let wake = || this.exchange.update(|state| state.interrupted = true);
        loop {
            if let Some(Err(error)) = this.watch.as_ref().map(CancellationToken::check) {
                // Nothing that was queued earlier is delivered after this.
                this.cancel();
                return Err(error).or_raise(ruby);
            }
            let symbol = |name| ruby.sym_new(name);
            let event = gvl::release(ruby, &wake, || this.next_event(progress));
            return Ok(match event {
                None | Some(Event::Interrupted) => {
                    gvl::check(ruby)?;
                    continue;
                }
                Some(Event::Finished) => ruby.qnil().into_value_with(ruby),
                Some(Event::Item(item)) => (symbol("item"), item(ruby)).into_value_with(ruby),
                Some(Event::Progress(p)) => (symbol("progress"), counters(p)).into_value_with(ruby),
                Some(Event::Request(Request::Read {
                    source,
                    offset,
                    length,
                })) => (symbol("read"), source, offset, length).into_value_with(ruby),
                Some(Event::Request(Request::Write { sink, data })) => {
                    (symbol("write"), sink, ruby.str_from_slice(&data)).into_value_with(ruby)
                }
                Some(Event::Request(Request::Flush { sink })) => {
                    (symbol("flush"), sink).into_value_with(ruby)
                }
            });
        }
    }

    /// Answer a request. Only reads have data.
    pub fn reply(&self, data: Option<RString>) {
        let data = data.map(crate::convert::bytes).unwrap_or_default();
        self.exchange.update(|state| state.reply = Some(data));
    }

    /// Counters that have not been reported yet.
    pub fn progress(&self) -> Option<Counters> {
        self.exchange.state().progress.take().map(counters)
    }

    /// The result of a finished operation. It can be taken once.
    pub fn result(ruby: &Ruby, this: &Self) -> RbResult<Value> {
        this.process.require().or_raise(ruby)?;
        let result = this
            .result
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        match result {
            Some(Ok(value)) => Ok(value(ruby)),
            Some(Err(failure)) => Err(failure.raise(ruby)),
            None => Ok(ruby.qnil().into_value_with(ruby)),
        }
    }

    /// Ask the operation to stop without waiting for it.
    fn cancel(&self) {
        // In a child process, a thread of the parent may have held the lock.
        if !self.process.is_current() || self.exchange.state().finished {
            return;
        }
        self.stop.cancel();
        self.exchange.cancel();
    }

    /// Stop the operation. If it can leave anything behind, wait until it has
    /// cleaned up.
    pub fn stop(ruby: &Ruby, this: &Self) -> RbResult<()> {
        if !this.process.is_current() {
            return Ok(());
        }
        this.cancel();
        if this.cleanup == Cleanup::Nothing {
            return Ok(());
        }
        let wake = || this.exchange.update(|state| state.interrupted = true);
        loop {
            let finished = gvl::release(ruby, &wake, || {
                loop {
                    let mut state = this.exchange.state();
                    if state.finished || std::mem::take(&mut state.interrupted) {
                        return state.finished;
                    }
                    this.exchange.wait(state, None);
                }
            });
            if finished == Some(true) {
                return Ok(());
            }
            gvl::check(ruby)?;
        }
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        // The collector found an abandoned operation. Do not make it wait.
        self.cancel();
    }
}

pub type Counters = (u64, u64, u64);
pub fn counters(p: Progress) -> Counters {
    (p.completed_entries, p.input_bytes, p.output_bytes)
}
