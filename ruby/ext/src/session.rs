//! Format operations on the calling thread. gaga-core reads asynchronously, so
//! an operation is a future that Ruby advances step by step. It suspends when
//! it needs data from an IO object, has a result to deliver or must let Ruby
//! handle an interrupt. No thread is involved and no state is lost.

use crate::entries::Entry;
use crate::errors::{Failure, OrRaise, RbResult, busy, raise};
use crate::gvl;
use crate::reader::{Opened, Reader};
use gaga_core::{Error, ErrorKind, Result};
use magnus::{IntoValue, RString, Ruby, Value, typed_data::Obj};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

/// Something an operation hands to Ruby.
pub enum Item {
    Entry(Box<gaga_core::Entry>),
    Entries(Vec<gaga_core::Entry>),
    Block(Vec<u8>),
    Reader(Opened),
    Verified,
}

impl Item {
    fn into_ruby(self, ruby: &Ruby) -> RbResult<Value> {
        Ok(match self {
            Self::Entry(entry) => Entry(*entry).into_value_with(ruby),
            Self::Entries(entries) => ruby
                .ary_from_iter(entries.into_iter().map(Entry))
                .into_value_with(ruby),
            Self::Block(block) => ruby.str_from_slice(&block).into_value_with(ruby),
            Self::Reader(opened) => Reader::new(opened).into_value_with(ruby),
            Self::Verified => ruby.qtrue().into_value_with(ruby),
        })
    }
}

/// A byte range that only Ruby can read.
#[derive(Clone, Copy)]
struct Request {
    source: usize,
    offset: u64,
    length: usize,
}

#[derive(Default)]
struct State {
    items: VecDeque<Item>,
    request: Option<Request>,
    reply: Option<Vec<u8>>,
}

#[derive(Default)]
pub struct Session {
    state: Mutex<State>,
    interrupted: AtomicBool,
}

thread_local! {
    // Sources are shared by all operations of a reader. While one of them is
    // being polled, this tells the source whom it works for.
    static CURRENT: RefCell<Option<Arc<Session>>> = const { RefCell::new(None) };
}

/// Restores the previous operation, also after a panic.
struct Turn(Option<Arc<Session>>);
impl Drop for Turn {
    fn drop(&mut self) {
        CURRENT.set(self.0.take());
    }
}

impl Session {
    pub fn current() -> Result<Arc<Self>> {
        CURRENT
            .with_borrow(Clone::clone)
            .ok_or_else(|| Error::new(ErrorKind::Unavailable, "find current operation"))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Give Ruby the chance to handle an interrupt or to take an item. This
    /// also bounds the memory for results.
    pub async fn pause(&self) {
        poll_fn(|_| {
            let waiting =
                self.interrupted.load(Ordering::Relaxed) || !self.state().items.is_empty();
            match waiting {
                true => Poll::Pending,
                false => Poll::Ready(()),
            }
        })
        .await
    }

    /// Queue an item from synchronous code. The next pause delivers it.
    pub fn push(&self, item: Item) {
        self.state().items.push_back(item);
    }

    pub async fn send(&self, item: Item) {
        self.push(item);
        self.pause().await;
    }

    /// Ask Ruby to read from one of its IO objects.
    pub async fn read(&self, source: usize, offset: u64, length: usize) -> Vec<u8> {
        self.state().request = Some(Request {
            source,
            offset,
            length,
        });
        poll_fn(|_| match self.state().reply.take() {
            Some(data) => Poll::Ready(data),
            None => Poll::Pending,
        })
        .await
    }
}

type Work = Pin<Box<dyn Future<Output = Result<()>> + Send>>;

enum Progress {
    Running(Work),
    Finished,
    /// The end of a failed operation never looks like a successful one.
    Failed(Failure),
}

struct Active {
    session: Arc<Session>,
    progress: Progress,
    /// The block handed over last and its position in the file.
    last: (u64, Vec<u8>),
}

enum Event {
    Item(Item),
    Read,
    End,
}

impl Active {
    fn new(start: impl FnOnce(Arc<Session>) -> Work) -> Self {
        let session = Arc::new(Session::default());
        Self {
            progress: Progress::Running(start(Arc::clone(&session))),
            session,
            last: Default::default(),
        }
    }

    fn poll(&mut self) {
        let Progress::Running(work) = &mut self.progress else {
            return;
        };
        let _turn = Turn(CURRENT.replace(Some(Arc::clone(&self.session))));
        match work.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Pending => (),
            Poll::Ready(Ok(())) => self.progress = Progress::Finished,
            Poll::Ready(Err(error)) => self.progress = Progress::Failed(error.into()),
        }
    }

    fn advance(&mut self, ruby: &Ruby) -> RbResult<Event> {
        loop {
            let mut state = self.session.state();
            if let Some(item) = state.items.pop_front() {
                return Ok(Event::Item(item));
            }
            if state.request.is_some() {
                return Ok(Event::Read);
            }
            drop(state);
            match &self.progress {
                Progress::Running(_) => (),
                Progress::Finished => return Ok(Event::End),
                Progress::Failed(failure) => return Err(failure.raise(ruby)),
            }
            let session = Arc::clone(&self.session);
            session.interrupted.store(false, Ordering::Relaxed);
            let wake = || session.interrupted.store(true, Ordering::Relaxed);
            let started = gvl::release(ruby, &wake, || self.poll()).is_some();
            if !started || session.interrupted.load(Ordering::Relaxed) {
                // Everything done so far is kept. The caller can go on after
                // an exception, for example to read a stream again.
                gvl::check(ruby)?;
            }
        }
    }
}

/// An operation in progress. Methods return it to ask for `length` bytes at
/// `offset` of the IO object number `source`, which `supply` hands over.
#[magnus::wrap(class = "Gagarchive::Native::Operation", free_immediately)]
pub struct Operation(Mutex<Active>);

/// Run an operation with one result. It only becomes a Ruby object if it has
/// to wait for an IO object.
pub fn run(ruby: &Ruby, start: impl FnOnce(Arc<Session>) -> Work) -> RbResult<Value> {
    let mut active = Active::new(start);
    match active.advance(ruby)? {
        Event::Item(item) => item.into_ruby(ruby),
        Event::Read => Ok(Operation(Mutex::new(active)).into_value_with(ruby)),
        Event::End => Ok(ruby.qnil().into_value_with(ruby)),
    }
}

impl Operation {
    /// An operation with any number of results. Nothing runs before `next`.
    pub fn new(start: impl FnOnce(Arc<Session>) -> Work) -> Self {
        Self(Mutex::new(Active::new(start)))
    }

    fn active(&self, ruby: &Ruby) -> RbResult<MutexGuard<'_, Active>> {
        self.0.try_lock().map_err(|_| busy(ruby, "operation"))
    }

    /// Return the next item, nil at the end or the operation itself if it
    /// needs data.
    pub fn next(ruby: &Ruby, this: Obj<Self>) -> RbResult<Value> {
        let event = this.active(ruby)?.advance(ruby)?;
        match event {
            Event::Item(item) => item.into_ruby(ruby),
            Event::Read => Ok(this.into_value_with(ruby)),
            Event::End => Ok(ruby.qnil().into_value_with(ruby)),
        }
    }

    /// Like `next` for the block at `position`. An interrupt can be raised
    /// after a block has left this method but before Ruby has stored it. A
    /// caller that goes on then asks for the same block again.
    pub fn block(ruby: &Ruby, this: Obj<Self>, position: u64) -> RbResult<Value> {
        let mut active = this.active(ruby)?;
        if active.last.1.is_empty() || position != active.last.0 {
            match active.advance(ruby)? {
                Event::Item(Item::Block(block)) => {
                    let start = active.last.0 + active.last.1.len() as u64;
                    active.last = (start, block);
                }
                Event::Item(item) => return item.into_ruby(ruby),
                Event::Read => return Ok(this.into_value_with(ruby)),
                Event::End => return Ok(ruby.qnil().into_value_with(ruby)),
            }
        }
        Ok(ruby.str_from_slice(&active.last.1).into_value_with(ruby))
    }

    /// Answer a request. It stays open if the data is incomplete.
    pub fn supply(ruby: &Ruby, this: &Self, data: RString) -> RbResult<()> {
        let data = crate::convert::bytes(data);
        let complete = {
            let active = this.active(ruby)?;
            let mut state = active.session.state();
            let complete = state.request.is_some_and(|r| r.length == data.len());
            if complete {
                state.request = None;
                state.reply = Some(data);
            }
            complete
        };
        if !complete {
            let operation = "read complete range from IO object";
            return Err(raise(ruby, Error::new(ErrorKind::Unavailable, operation)));
        }
        Ok(())
    }

    /// Release the sources without waiting for the collector.
    pub fn close(ruby: &Ruby, this: &Self) -> RbResult<()> {
        let mut active = this.active(ruby)?;
        active.progress = Progress::Finished;
        active.last = Default::default();
        *active.session.state() = State::default();
        Ok(())
    }

    fn request(ruby: &Ruby, this: &Self) -> RbResult<Request> {
        let request = this.active(ruby)?.session.state().request;
        request
            .ok_or_else(|| Error::new(ErrorKind::Unavailable, "find pending read"))
            .or_raise(ruby)
    }
    pub fn source(ruby: &Ruby, this: &Self) -> RbResult<usize> {
        Ok(Self::request(ruby, this)?.source)
    }
    pub fn offset(ruby: &Ruby, this: &Self) -> RbResult<u64> {
        Ok(Self::request(ruby, this)?.offset)
    }
    pub fn length(ruby: &Ruby, this: &Self) -> RbResult<usize> {
        Ok(Self::request(ruby, this)?.length)
    }
}
