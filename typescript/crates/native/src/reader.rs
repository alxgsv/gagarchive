//! The Format API for reading. See src/shared/reader.ts.

use crate::errors::{joined, raise, unavailable};
use crate::session::{Feed, Session};
use crate::types::exact;
use gaga_core::{ErrorKind, FileSource, ReadOptions, Result};
use gaga_js_common::{Batch, Opened, Producer, Source, pairing};
use napi::Env;
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::fs::File;
use std::sync::Arc;

#[napi(object)]
#[derive(Default)]
pub struct Limits {
    pub max_entries: Option<BigInt>,
    pub max_root_bytes: Option<BigInt>,
    pub max_output_bytes: Option<BigInt>,
    pub max_directory_bytes: Option<BigInt>,
}

pub fn read_options(limits: &Limits) -> napi::Result<ReadOptions> {
    let default = ReadOptions::default();
    let limit = |value: &Option<BigInt>, default| value.as_ref().map_or(Ok(default), exact);
    Ok(ReadOptions {
        max_root_bytes: limit(&limits.max_root_bytes, default.max_root_bytes)?,
        max_output_bytes: limit(&limits.max_output_bytes, default.max_output_bytes)?,
        max_directory_bytes: limit(&limits.max_directory_bytes, default.max_directory_bytes)?,
    })
}

/// Entries in columns. See src/shared/values.ts.
#[napi(object, object_from_js = false)]
pub struct Columns {
    pub paths: Vec<String>,
    pub numbers: BigUint64Array,
    pub flags: Uint32Array,
    pub digests: Uint8Array,
}

impl From<Batch> for Columns {
    fn from(batch: Batch) -> Self {
        Self {
            paths: batch.paths,
            numbers: batch.numbers.into(),
            flags: batch.flags.into(),
            digests: batch.digests.into(),
        }
    }
}

#[napi]
pub struct Reader(Arc<Opened>);

/// Open files by path and JavaScript sources by size. The archive is target 0
/// and the index is target 1 of all requests.
#[napi]
pub fn open_reader<'env>(
    env: &'env Env,
    session: &Session,
    archive: Option<Either<String, BigInt>>,
    index: Option<Either<String, BigInt>>,
    limits: Limits,
) -> napi::Result<PromiseRaw<'env, Reader>> {
    let options = read_options(&limits)?;
    // A remote file system can take long to open a file.
    enum Pending {
        Path(String),
        Size(u64),
    }
    let pending = |location: Option<Either<String, BigInt>>| {
        location
            .map(|location| match location {
                Either::A(path) => Ok(Pending::Path(path)),
                Either::B(size) => exact(&size).map(Pending::Size),
            })
            .transpose()
    };
    let (archive, index) = (pending(archive)?, pending(index)?);
    let source = |target, pending: Option<Pending>| -> Result<Option<Source>> {
        Ok(match pending {
            None => None,
            Some(Pending::Size(size)) => Some(Source::JavaScript { target, size }),
            Some(Pending::Path(path)) => {
                // Check before opening, which would block on a named pipe.
                let metadata = std::fs::metadata(&path).map_err(unavailable("inspect archive"))?;
                if !metadata.is_file() {
                    let message = "expected a regular archive or index file";
                    return Err(gaga_core::Error::new(ErrorKind::Unsupported, message));
                }
                let file = File::open(path).map_err(unavailable("open archive"))?;
                Some(Source::File(FileSource::new(file)?))
            }
        })
    };
    let session = session.calls.clone();
    env.spawn_future(async move {
        let sources = move || Ok((source(0, archive)?, source(1, index)?));
        let (archive, index) = joined(spawn_blocking(sources).await)?;
        let opened = session.run(Opened::open(archive, index, options)).await;
        Ok(Reader(Arc::new(opened.map_err(raise)?)))
    })
}

#[napi]
impl Reader {
    #[napi]
    pub fn id(&self) -> Uint8Array {
        self.0.reader().info().archive_id.to_vec().into()
    }
    /// Sizes of the archive and its index, then counts of entries and pages.
    #[napi]
    pub fn info(&self) -> BigUint64Array {
        let info = self.0.reader().info();
        vec![
            info.archive_size,
            info.index_size,
            info.entry_count,
            info.page_count,
        ]
        .into()
    }
    #[napi]
    pub fn pairing(&self) -> &'static str {
        pairing(self.0.reader().pairing())
    }

    #[napi]
    pub fn lookup<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        path: String,
    ) -> napi::Result<PromiseRaw<'env, Columns>> {
        let (opened, session) = (Arc::clone(&self.0), session.calls.clone());
        env.spawn_future(async move {
            let entry = session.run(opened.lookup(&path)).await;
            entry.map(Columns::from).map_err(raise)
        })
    }

    #[napi]
    pub fn entries(&self, session: &Session, directory: String, size: u32) -> Entries {
        let (opened, session) = (Arc::clone(&self.0), session.calls.clone());
        Entries(Arc::new(tokio::sync::Mutex::new(Producer::new(|queue| {
            Box::pin(async move {
                let entries = opened.entries(&directory, size as usize, queue);
                session.run(entries).await
            })
        }))))
    }

    /// Decode on a thread of its own. One compressed block can expand to
    /// gigabytes, so the decoder itself has to wait for the consumer.
    #[napi]
    pub fn stream(&self, session: &Session, path: String) -> napi::Result<Blocks> {
        let (opened, session) = (Arc::clone(&self.0), session.calls.clone());
        Feed::spawn(move |outlet| {
            session.block_on(opened.read(&path, |block| outlet.send(block.into())))
        })
        .map(Blocks)
    }

    #[napi]
    pub fn verify<'env>(
        &self,
        env: &'env Env,
        session: &Session,
    ) -> napi::Result<PromiseRaw<'env, ()>> {
        let (opened, session) = (Arc::clone(&self.0), session.calls.clone());
        env.spawn_future(async move { session.run(opened.verify()).await.map_err(raise) })
    }

    #[napi]
    pub fn verify_index<'env>(
        &self,
        env: &'env Env,
        session: &Session,
    ) -> napi::Result<PromiseRaw<'env, ()>> {
        let (opened, session) = (Arc::clone(&self.0), session.calls.clone());
        let work = move || opened.verify_index(&session);
        env.spawn_future(async { joined(spawn_blocking(work).await) })
    }
}

/// Batches of entries. Nothing happens between two calls of next.
#[napi]
pub struct Entries(Arc<tokio::sync::Mutex<Producer<Batch>>>);

#[napi]
impl Entries {
    #[napi]
    pub fn next<'env>(&self, env: &'env Env) -> napi::Result<PromiseRaw<'env, Option<Columns>>> {
        let producer = Arc::clone(&self.0);
        env.spawn_future(async move {
            let batch = producer.lock().await.next().await;
            Ok(batch.map_err(raise)?.map(Columns::from))
        })
    }
}

/// Decoded blocks of one file. The end follows a successful digest check.
#[napi]
pub struct Blocks(Feed<Uint8Array>);

#[napi]
impl Blocks {
    #[napi]
    pub fn next<'env>(&self, env: &'env Env) -> napi::Result<PromiseRaw<'env, Option<Uint8Array>>> {
        self.0.next(env)
    }
    #[napi]
    pub fn close(&self) {
        self.0.close();
    }
}

#[napi]
pub fn check_path(path: String) -> napi::Result<()> {
    gaga_core::check_path(&path).map_err(raise)
}
