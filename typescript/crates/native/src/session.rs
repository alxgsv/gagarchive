//! One operation as JavaScript sees it, and how work leaves the event loop.

use crate::errors::{joined, raise, stopped, unavailable};
use gaga_app::{CancellationToken, OperationContext, Progress};
use gaga_core::{Error, ErrorKind, Result};
use gaga_js_common::{Request, cancelled};
use napi::bindgen_prelude::*;
use napi::threadsafe_function::ThreadsafeFunctionCallMode::NonBlocking;
use napi::{Env, Status};
use napi_derive::napi;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use tokio::sync::mpsc;

type Arguments = FnArgs<(u32, u32, u64, u32, Option<Uint8Array>)>;

/// An operation with its callbacks, cancellation and latest progress.
/// Collecting an abandoned session stops its work.
#[napi]
pub struct Session {
    pub(crate) calls: gaga_js_common::Session,
    pub(crate) token: CancellationToken,
    progress: Arc<Mutex<Option<Progress>>>,
}

#[napi]
impl Session {
    #[napi(constructor)]
    pub fn new(
        #[napi(
            ts_arg_type = "(id: number, target: number, offset: bigint, length: number, data?: Uint8Array | null) => void"
        )]
        notify: Function<'_, Arguments, ()>,
    ) -> napi::Result<Self> {
        // Weak, because only a pending promise should keep the process alive.
        let notify = notify
            .build_threadsafe_function::<Request>()
            .weak::<true>()
            .build_callback(|context| {
                let Request {
                    id,
                    target,
                    offset,
                    length,
                    data,
                } = context.value;
                let data = data.map(Uint8Array::new);
                Ok(Arguments::from((id, target, offset, length, data)))
            })?;
        let notify = move |request| match notify.call(request, NonBlocking) {
            Status::Ok => Ok(()),
            _ => Err(Error::new(ErrorKind::Unavailable, "call JavaScript")),
        };
        Ok(Self {
            calls: gaga_js_common::Session::new(Some(Box::new(notify))),
            token: CancellationToken::default(),
            progress: Arc::default(),
        })
    }

    #[napi]
    pub fn cancel(&self) {
        self.token.cancel();
        self.calls.cancel();
    }
    #[napi]
    pub fn reply(&self, id: u32, data: Option<Uint8Array>) {
        self.calls.reply(id, data.map(|data| data.to_vec()));
    }
    #[napi]
    pub fn fail(&self, id: u32) {
        self.calls.fail(id);
    }

    /// Entries, input bytes and output bytes, if they changed since last time.
    #[napi]
    pub fn progress(&self) -> Option<BigUint64Array> {
        let latest = self
            .progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()?;
        Some(
            vec![
                latest.completed_entries,
                latest.input_bytes,
                latest.output_bytes,
            ]
            .into(),
        )
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Run one Application API call on a thread made for blocking work.
pub fn work<'env, T, R>(
    env: &'env Env,
    session: &Session,
    operation: impl FnOnce(&mut OperationContext<'_>) -> Result<T> + Send + 'static,
    convert: impl FnOnce(T) -> R + Send + 'static,
) -> napi::Result<PromiseRaw<'env, R>>
where
    T: Send + 'static,
    R: ToNapiValue + Send + 'static,
{
    let (token, progress) = (session.token.clone(), Arc::clone(&session.progress));
    let work = move || {
        let mut report = |latest| {
            *progress.lock().unwrap_or_else(PoisonError::into_inner) = Some(latest);
        };
        let mut ctx = OperationContext::new(&mut report);
        ctx.cancellation = token;
        // Some calls send a request before their own first check.
        ctx.cancellation.check()?;
        operation(&mut ctx).map(convert)
    };
    env.spawn_future(async { joined(spawn_blocking(work).await) })
}

type Items<T> = mpsc::Receiver<Result<Option<T>>>;

/// Results of a thread that waits while two of them are unread.
pub struct Feed<T>(Arc<tokio::sync::Mutex<Option<Items<T>>>>);

pub struct Outlet<T>(mpsc::Sender<Result<Option<T>>>);

impl<T> Outlet<T> {
    /// Fails once nobody reads any more.
    pub fn send(&self, item: T) -> Result<()> {
        self.0
            .blocking_send(Ok(Some(item)))
            .map_err(|_| cancelled())
    }
}

impl<T: ToNapiValue + Send + 'static> Feed<T> {
    pub fn spawn(
        produce: impl FnOnce(&Outlet<T>) -> Result<()> + Send + 'static,
    ) -> napi::Result<Self> {
        let (sender, items) = mpsc::channel(2);
        thread::Builder::new()
            .name("gagarchive".into())
            .spawn(move || {
                let outlet = Outlet(sender);
                let result = produce(&outlet).map(|()| None);
                let _ = outlet.0.blocking_send(result);
            })
            .map_err(|cause| raise(unavailable("start a thread")(cause)))?;
        Ok(Self(Arc::new(tokio::sync::Mutex::new(Some(items)))))
    }

    /// None is the end. A producer that disappears without it has failed.
    pub fn next<'env>(&self, env: &'env Env) -> napi::Result<PromiseRaw<'env, Option<T>>> {
        let items = Arc::clone(&self.0);
        env.spawn_future(async move {
            let mut items = items.lock().await;
            let item = match items.as_mut() {
                Some(items) => items.recv().await,
                None => Some(Err(cancelled())),
            };
            item.unwrap_or_else(|| Err(stopped())).map_err(raise)
        })
    }

    /// Let a waiting producer go. Cancel its session first if it is working.
    pub fn close(&self) {
        if let Ok(mut items) = self.0.try_lock() {
            *items = None;
        }
    }
}
