//! One operation started from JavaScript, with its callbacks and cancellation.

use crate::errors::{Raised, cancelled};
use gaga_core::{Error, ErrorKind, Result};
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::poll_fn;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
#[cfg(not(target_family = "wasm"))]
use std::{
    task::{Context, Poll, Wake, Waker},
    thread,
};
use tokio::sync::oneshot;

/// Ask JavaScript to read from or write to one of its objects.
pub struct Request {
    pub id: u32,
    /// Which of the operation's sources or sinks is meant.
    pub target: u32,
    pub offset: u64,
    pub length: u32,
    /// Bytes to write. Reads have none.
    pub data: Option<Vec<u8>>,
}

/// None marks the end of an input stream or confirms a write.
pub type Reply = Result<Option<Vec<u8>>>;

#[cfg(not(target_family = "wasm"))]
pub type Notify = Box<dyn Fn(Request) -> Result<()> + Send + Sync>;
#[cfg(target_family = "wasm")]
pub type Notify = Box<dyn Fn(Request) -> Result<()>>;

#[derive(Default)]
struct Pending {
    last: u32,
    replies: HashMap<u32, oneshot::Sender<Reply>>,
}

struct State {
    cancelled: AtomicBool,
    pending: Mutex<Pending>,
    notify: Option<Notify>,
}

#[derive(Clone)]
pub struct Session(Arc<State>);

thread_local! {
    // Sources are shared by all operations of a reader. While one of them is
    // being polled, this tells the source whom it works for.
    static CURRENT: RefCell<Option<Session>> = const { RefCell::new(None) };
}

#[cfg(not(target_family = "wasm"))]
struct Unpark(thread::Thread);
#[cfg(not(target_family = "wasm"))]
impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

struct Restore(Option<Session>);
impl Drop for Restore {
    fn drop(&mut self) {
        CURRENT.set(self.0.take());
    }
}

impl Session {
    // A wasm module has one thread. The same type serves Node.js, where the
    // callback is Send.
    #[cfg_attr(target_family = "wasm", allow(clippy::arc_with_non_send_sync))]
    pub fn new(notify: Option<Notify>) -> Self {
        Self(Arc::new(State {
            cancelled: AtomicBool::new(false),
            pending: Mutex::default(),
            notify,
        }))
    }

    fn pending(&self) -> MutexGuard<'_, Pending> {
        self.0
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn check(&self) -> Result<()> {
        match self.0.cancelled.load(Ordering::Relaxed) {
            true => Err(cancelled()),
            false => Ok(()),
        }
    }

    /// Stop between blocks and stop waiting for JavaScript at once.
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
        self.pending().replies.clear();
    }

    /// Answer a request. An answer to a cancelled request is ignored.
    pub fn reply(&self, id: u32, data: Option<Vec<u8>>) {
        self.settle(id, Ok(data));
    }

    /// JavaScript keeps the exception and recognizes it by the request number.
    pub fn fail(&self, id: u32) {
        let error = Error::new(ErrorKind::Unavailable, "call JavaScript");
        self.settle(id, Err(error.with_source(Raised(id))));
    }

    fn settle(&self, id: u32, reply: Reply) {
        let sender = self.pending().replies.remove(&id);
        if let Some(sender) = sender {
            let _ = sender.send(reply);
        }
    }

    fn call(
        &self,
        target: u32,
        offset: u64,
        length: u32,
        data: Option<Vec<u8>>,
    ) -> Result<oneshot::Receiver<Reply>> {
        let notify = self
            .0
            .notify
            .as_ref()
            .ok_or_else(|| Error::new(ErrorKind::Unavailable, "find JavaScript callback"))?;
        let (sender, receiver) = oneshot::channel();
        let id = {
            let mut pending = self.pending();
            // Checked under the lock, so that cancel() cannot miss the entry.
            self.check()?;
            pending.last = pending.last.wrapping_add(1);
            let id = pending.last;
            pending.replies.insert(id, sender);
            id
        };
        notify(Request {
            id,
            target,
            offset,
            length,
            data,
        })?;
        Ok(receiver)
    }

    /// Request a byte range without occupying a thread.
    pub async fn read(&self, target: u32, offset: u64, length: u32) -> Result<Vec<u8>> {
        let reply = self.call(target, offset, length, None)?;
        // The sender disappears only when the operation is cancelled.
        Ok(reply.await.map_err(|_| cancelled())??.unwrap_or_default())
    }

    /// Wait on a thread of our own, for use in synchronous streams.
    #[cfg(not(target_family = "wasm"))]
    pub fn block_on<T>(&self, future: impl Future<Output = T>) -> T {
        let waker = Waker::from(Arc::new(Unpark(thread::current())));
        let mut context = Context::from_waker(&waker);
        let mut future = pin!(self.run(future));
        loop {
            if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
                return value;
            }
            thread::park();
        }
    }

    /// Exchange data with an input or output stream in JavaScript.
    #[cfg(not(target_family = "wasm"))]
    pub fn wait(&self, target: u32, length: u32, data: Option<Vec<u8>>) -> Reply {
        let reply = self.call(target, 0, length, data)?;
        reply.blocking_recv().map_err(|_| cancelled())?
    }

    pub fn current() -> Result<Self> {
        CURRENT
            .with_borrow(Clone::clone)
            .ok_or_else(|| Error::new(ErrorKind::Unavailable, "find current operation"))
    }

    /// Make this the current session whenever the future runs.
    pub async fn run<T>(&self, future: impl Future<Output = T>) -> T {
        let mut future = pin!(future);
        poll_fn(|cx| {
            let _restore = Restore(CURRENT.replace(Some(self.clone())));
            future.as_mut().poll(cx)
        })
        .await
    }
}
