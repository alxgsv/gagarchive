//! Node-API bindings of gaga-core and gaga-app. src/node gives them a public
//! interface and checks all arguments first.
//!
//! No operation runs on the event loop or in the thread pool that Node.js uses
//! for files. Requests to JavaScript sources wait without a thread.

mod app;
mod errors;
mod reader;
#[cfg(feature = "s3")]
mod s3;
mod session;
mod types;
mod writer;
