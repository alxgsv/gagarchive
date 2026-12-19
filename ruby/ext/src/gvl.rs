//! Run native work without Ruby's VM lock (GVL). This is the only unsafe code
//! of the crate.
//!
//! Ruby raises exceptions, kills threads and handles signals with longjmp,
//! which would skip Rust destructors. `rb_thread_call_without_gvl2` never
//! does that. It only refuses to start while an interrupt is pending, and it
//! calls a wake function when one arrives. Interrupts are then handled in
//! [`check`], where magnus turns any jump into an error. That error leaves
//! through the normal return path and becomes a jump again behind the last
//! Rust frame. `rb_thread_call_with_gvl` gives no such guarantee, so no native
//! code ever calls back into Ruby while the lock is released.
#![allow(unsafe_code)]

use magnus::{Error, Ruby};
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::ptr;
use std::thread;
use std::time::Duration;

struct Call<F, T> {
    work: Option<F>,
    result: Option<thread::Result<T>>,
}

unsafe extern "C" fn call<F: FnOnce() -> T, T>(data: *mut c_void) -> *mut c_void {
    // SAFETY: `release` passes a pointer to its own Call and waits for us.
    let call = unsafe { &mut *data.cast::<Call<F, T>>() };
    if let Some(work) = call.work.take() {
        // A panic must not unwind into Ruby.
        call.result = Some(catch_unwind(AssertUnwindSafe(work)));
    }
    ptr::null_mut()
}

unsafe extern "C" fn unblock<W: Fn() + Sync>(wake: *mut c_void) {
    // SAFETY: Ruby clears this function under a lock before the call in
    // `release` returns, so the borrowed closure is still alive.
    unsafe { (*wake.cast::<W>())() }
}

/// Let other Ruby threads run during `work`. Return None if an interrupt was
/// already pending and the work has not started. Another thread calls `wake`
/// when an interrupt arrives later. It must be brief and must not panic.
pub fn release<T, W: Fn() + Sync>(_: &Ruby, wake: &W, work: impl FnOnce() -> T) -> Option<T> {
    fn types<F: FnOnce() -> T, T>(
        _: &Call<F, T>,
    ) -> unsafe extern "C" fn(*mut c_void) -> *mut c_void {
        call::<F, T>
    }
    let mut call = Call {
        work: Some(work),
        result: None,
    };
    // SAFETY: The Ruby handle proves that this thread holds the lock. Both
    // pointers outlive the call, and neither function lets a panic escape.
    unsafe {
        rb_sys::rb_thread_call_without_gvl2(
            Some(types(&call)),
            ptr::from_mut(&mut call).cast(),
            Some(unblock::<W>),
            ptr::from_ref(wake).cast_mut().cast(),
        );
    }
    call.result
        .map(|result| result.unwrap_or_else(|panic| resume_unwind(panic)))
}

/// Handle pending signals, Thread#raise, Thread#kill and timeouts. An error
/// means that the calling thread has to unwind. Otherwise carry on.
pub fn check(ruby: &Ruby) -> Result<(), Error> {
    // Sleeping counts as blocking for Thread.handle_interrupt.
    ruby.thread_sleep(Duration::ZERO)
}

/// Finish brief work that cannot be interrupted.
pub fn brief<T>(ruby: &Ruby, work: impl FnOnce() -> T) -> Result<T, Error> {
    let mut work = Some(work);
    loop {
        let run = || work.take().map(|work| work());
        if let Some(Some(value)) = release(ruby, &|| (), run) {
            return Ok(value);
        }
        check(ruby)?;
    }
}
