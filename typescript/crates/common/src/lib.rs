//! The format reader for JavaScript, shared by Node.js and WebAssembly.
//!
//! JavaScript objects never enter this crate. Every operation belongs to a
//! [Session], which sends numbered requests to its JavaScript side and waits
//! for the replies. Nothing is locked while waiting, so a source may use
//! other readers, and any number of operations can wait at the same time.

mod errors;
mod producer;
mod reader;
mod session;

pub use errors::{Failure, cancelled, original, unavailable};
pub use producer::{Producer, Queue};
pub use reader::{Batch, Opened, Source, pairing};
pub use session::{Notify, Reply, Request, Session};
