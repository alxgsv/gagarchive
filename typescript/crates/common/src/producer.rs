//! Results that are prepared only while JavaScript waits for them.

use gaga_core::Result;
use std::collections::VecDeque;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::Poll;

#[cfg(not(target_family = "wasm"))]
type Work = Pin<Box<dyn Future<Output = Result<()>> + Send>>;
#[cfg(target_family = "wasm")]
type Work = Pin<Box<dyn Future<Output = Result<()>>>>;

/// The way from the work to its consumer.
pub struct Queue<T>(Arc<Mutex<VecDeque<T>>>);

impl<T> Queue<T> {
    fn items(&self) -> MutexGuard<'_, VecDeque<T>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Add an item from synchronous code, which cannot wait.
    pub fn push(&self, item: T) {
        self.items().push_back(item);
    }

    /// Add an item and wait until the consumer returns for another one.
    /// It polls this very future then, so nobody has to be woken.
    pub async fn send(&self, item: T) {
        self.push(item);
        poll_fn(|_| match self.items().is_empty() {
            true => Poll::Ready(()),
            false => Poll::Pending,
        })
        .await
    }
}

pub struct Producer<T> {
    queue: Queue<T>,
    work: Option<Work>,
    failure: Result<()>,
}

impl<T> Producer<T> {
    pub fn new(start: impl FnOnce(Queue<T>) -> Work) -> Self {
        let queue = Arc::default();
        Self {
            queue: Queue(Arc::clone(&queue)),
            work: Some(start(Queue(queue))),
            failure: Ok(()),
        }
    }

    /// None is the end. Items that precede a failure are delivered first.
    pub async fn next(&mut self) -> Result<Option<T>> {
        poll_fn(|cx| {
            loop {
                if let Some(item) = self.queue.items().pop_front() {
                    return Poll::Ready(Ok(Some(item)));
                }
                let Some(work) = &mut self.work else {
                    let failure = std::mem::replace(&mut self.failure, Ok(()));
                    return Poll::Ready(failure.map(|()| None));
                };
                match work.as_mut().poll(cx) {
                    Poll::Ready(result) => {
                        self.work = None;
                        self.failure = result;
                    }
                    Poll::Pending if self.queue.items().is_empty() => return Poll::Pending,
                    Poll::Pending => (),
                }
            }
        })
        .await
    }
}
