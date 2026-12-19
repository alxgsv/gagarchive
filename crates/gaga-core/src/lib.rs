//! Gagarchive v1 format API.
//!
//! [Writer] accepts a sequential sink and strictly ordered paths. Use
//! [Writer::with_spools] for disk-backed index storage. [Writer::finish_with_index]
//! produces an identical standalone index without reading the archive back.
//!
//! For reading, pass immutable byte slices, [FileSource] handles,
//! or custom implementations of [ByteSource] or [AsyncByteSource].
//!
//! - [Reader::open] reads an archive with an embedded index.
//! - [Reader::open_index] allows offline browsing. [Pairing::Unchecked]
//!   indicates that the archive has not been checked.
//! - [Reader::open_pair] checks the external index against the archive
//!   header, length and footer. Call [Reader::verify] for full validation.
//!
//! The default [ReadOptions] allow a 64 MiB encoded root, 64 MiB of directory
//! names during validation and 16 TiB of decoded output per operation.
//! These are configurable local limits. [Reader::read_to] accepts a streaming
//! sink. Its output remains provisional until the final digest succeeds.
//!
//! Async sources use the corresponding methods ending in `_async`, including
//! [Entries::next_async]. Built-in file I/O, decoding and output writes are
//! synchronous. Run blocking work off the event loop when appropriate.

mod error;
mod footer;
mod index;
mod payload;
mod reader;
mod source;
mod writer;

pub use error::{Error, ErrorKind, Result};
pub use footer::{Footer, ObjectKind, ReadOptions};
pub use index::{ArchiveInfo, Codec, Entry, EntryKind, check_path};
pub use reader::{Entries, Pairing, ReadEntry, Reader};
pub use source::{AsyncByteSource, ByteSource, FileSource, PayloadStream};
pub use writer::{EntryMetadata, WriteOptions, WritePosition, Writer, new_archive_id};
