//! Local and HTTP operations of the Application API. See src/node/app.ts.

use crate::errors::raise;
use crate::reader::{Columns, Limits, read_options};
use crate::session::{Feed, Outlet, Session, work};
use crate::types::{ArchiveInfo, Progress, exact, optional, uuid};
use gaga_app::{ArchiveOptions, Compression, OperationContext, PackOptions, Result};
use gaga_js_common::Batch;
use napi::Env;
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::path::{Path, PathBuf};

pub fn limits(limits: &Limits) -> napi::Result<gaga_app::Limits> {
    Ok(gaga_app::Limits {
        read: read_options(limits)?,
        max_entries: limits.max_entries.as_ref().map_or(Ok(u64::MAX), exact)?,
    })
}

fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[napi]
pub struct Selection(gaga_app::Selection);

#[napi]
impl Selection {
    #[napi(constructor)]
    pub fn new(paths: Vec<String>, literal: bool) -> napi::Result<Self> {
        let selection = match literal {
            true => gaga_app::Selection::literal(paths),
            false => gaga_app::Selection::new(paths),
        };
        selection.map(Self).map_err(raise)
    }
}

/// An explicit archive location with its pinned remote objects.
#[napi]
pub struct Source(pub(crate) ArchiveOptions);

#[napi]
impl Source {
    #[napi(constructor)]
    pub fn new(path: String, embedded_only: bool) -> Self {
        let mut options = ArchiveOptions::new(path);
        options.embedded_only = embedded_only;
        Self(options)
    }
}

impl Source {
    fn options(&self, limits: &Limits) -> napi::Result<ArchiveOptions> {
        let mut options = self.0.clone();
        options.limits = self::limits(limits)?;
        Ok(options)
    }
}

#[cfg(feature = "http")]
#[napi(object)]
pub struct HttpOptions {
    pub suffix_bytes: Option<u32>,
    pub timeout_ms: Option<u32>,
    pub retries: Option<u8>,
}

#[cfg(feature = "http")]
#[napi]
pub fn open_http<'env>(
    env: &'env Env,
    session: &Session,
    url: String,
    index_url: Option<String>,
    options: HttpOptions,
) -> napi::Result<PromiseRaw<'env, Source>> {
    let default = gaga_app::HttpOptions::default();
    let timeout = options.timeout_ms.map(u64::from);
    let options = gaga_app::HttpOptions {
        suffix_bytes: options
            .suffix_bytes
            .map_or(default.suffix_bytes, |n| n as usize),
        timeout: timeout.map_or(default.timeout, std::time::Duration::from_millis),
        retries: options.retries.unwrap_or(default.retries),
    };
    let open = move |ctx: &mut OperationContext<'_>| {
        let open = |url: &str| {
            ctx.cancellation.check()?;
            gaga_app::HttpSource::open_with(url, options)
        };
        let index = index_url.as_deref().map(open).transpose()?;
        Ok(ArchiveOptions::http(open(&url)?, index))
    };
    work(env, session, open, Source)
}

#[napi(object)]
pub struct PackSettings {
    pub index: bool,
    #[napi(ts_type = "'auto' | 'store' | 'zstd'")]
    pub compression: String,
    pub max_inventory_bytes: Option<BigInt>,
    pub limits: Limits,
}

impl PackSettings {
    /// Combine the settings with a local or an S3 destination.
    pub fn options<D>(self, options: PackOptions<D>) -> napi::Result<PackOptions<D>> {
        Ok(PackOptions {
            compression: match &*self.compression {
                "store" => Compression::Store,
                "zstd" => Compression::Zstandard,
                _ => Compression::Auto,
            },
            create_external_index: self.index,
            max_inventory_bytes: optional(self.max_inventory_bytes)?,
            limits: limits(&self.limits)?,
            ..options
        })
    }
}

#[napi(object, object_from_js = false)]
pub struct PackReport {
    pub archive_id: String,
    pub archive_size: u64,
    pub index_size: u64,
    pub entries: u64,
}

impl From<gaga_app::PackReport> for PackReport {
    fn from(report: gaga_app::PackReport) -> Self {
        Self {
            archive_id: uuid(&report.archive_id),
            archive_size: report.archive_size,
            index_size: report.index_size,
            entries: report.entries,
        }
    }
}

#[napi]
pub fn pack<'env>(
    env: &'env Env,
    session: &Session,
    source: String,
    destination: String,
    settings: PackSettings,
) -> napi::Result<PromiseRaw<'env, PackReport>> {
    let options = settings.options(PackOptions::new(source, destination))?;
    let pack = move |ctx: &mut OperationContext<'_>| gaga_app::pack(&options, ctx);
    work(env, session, pack, PackReport::from)
}

#[napi(object, object_from_js = false)]
pub struct IndexReport {
    pub destination: String,
    pub info: ArchiveInfo,
}

#[napi]
pub fn build_index<'env>(
    env: &'env Env,
    session: &Session,
    archive: &Source,
    destination: Option<String>,
    limits: Limits,
) -> napi::Result<PromiseRaw<'env, IndexReport>> {
    let options = archive.options(&limits)?;
    let destination = destination.map(PathBuf::from);
    let index = move |ctx: &mut OperationContext<'_>| {
        gaga_app::index(&options, destination.as_deref(), ctx)
    };
    work(env, session, index, |report| IndexReport {
        destination: display(&report.destination),
        info: report.info.into(),
    })
}

/// Entries from a local or remote archive.
#[napi]
pub struct Listing(Feed<Columns>);

#[napi]
impl Listing {
    #[napi]
    pub fn next<'env>(&self, env: &'env Env) -> napi::Result<PromiseRaw<'env, Option<Columns>>> {
        self.0.next(env)
    }
    #[napi]
    pub fn close(&self) {
        self.0.close();
    }
}

/// Collect items and send them in batches, including those before a failure.
pub fn batches<T, B: Default, R>(
    outlet: &Outlet<R>,
    size: u32,
    convert: impl Fn(B) -> R,
    mut add: impl FnMut(&mut B, T),
    run: impl FnOnce(&mut dyn FnMut(T) -> Result<()>) -> Result<()>,
) -> Result<()> {
    let mut batch = B::default();
    let mut waiting = 0;
    let result = run(&mut |item| {
        add(&mut batch, item);
        waiting += 1;
        if waiting == size {
            waiting = 0;
            outlet.send(convert(std::mem::take(&mut batch)))?;
        }
        Ok(())
    });
    if waiting > 0 {
        outlet.send(convert(batch))?;
    }
    result
}

#[napi]
pub fn list_entries(
    session: &Session,
    archive: &Source,
    selection: Option<&Selection>,
    size: u32,
    limits: Limits,
) -> napi::Result<Listing> {
    let options = archive.options(&limits)?;
    let selection = selection.map(|s| s.0.clone()).unwrap_or_default();
    let token = session.token.clone();
    let produce = move |outlet: &Outlet<Columns>| {
        let mut ignore = |_| {};
        let mut ctx = OperationContext::new(&mut ignore);
        ctx.cancellation = token;
        batches(outlet, size, Columns::from, Batch::add, |add| {
            let each = |entry: &gaga_core::Entry| add(entry.clone());
            selection.list(&options, &mut ctx, each).map(|_| ())
        })
    };
    Feed::spawn(produce).map(Listing)
}

#[napi(object, object_from_js = false)]
pub struct ReadReport {
    pub info: ArchiveInfo,
    pub progress: Progress,
}

impl From<gaga_app::ReadReport> for ReadReport {
    fn from(report: gaga_app::ReadReport) -> Self {
        Self {
            info: report.info.into(),
            progress: report.progress.into(),
        }
    }
}

#[napi]
pub fn verify<'env>(
    env: &'env Env,
    session: &Session,
    archive: &Source,
    limits: Limits,
) -> napi::Result<PromiseRaw<'env, ReadReport>> {
    let options = archive.options(&limits)?;
    let verify = move |ctx: &mut OperationContext<'_>| gaga_app::verify(&options, ctx);
    work(env, session, verify, ReadReport::from)
}

#[napi]
pub fn extract<'env>(
    env: &'env Env,
    session: &Session,
    archive: &Source,
    destination: String,
    selection: Option<&Selection>,
    limits: Limits,
) -> napi::Result<PromiseRaw<'env, ReadReport>> {
    let options = archive.options(&limits)?;
    let selection = selection.map(|s| s.0.clone()).unwrap_or_default();
    let extract = move |ctx: &mut OperationContext<'_>| {
        selection.extract(&options, Path::new(&destination), ctx)
    };
    work(env, session, extract, ReadReport::from)
}

#[napi(object, object_from_js = false)]
pub struct PackJobStatus {
    pub id: String,
    pub phase: &'static str,
    pub running: bool,
    pub pause_requested: bool,
    pub completed_entries: u64,
    pub total_entries: u64,
    pub durable_bytes: u64,
    pub destination: String,
}

impl From<gaga_app::PackJobStatus> for PackJobStatus {
    fn from(job: gaga_app::PackJobStatus) -> Self {
        Self {
            phase: job.phase.as_str(),
            running: job.running,
            pause_requested: job.pause_requested,
            completed_entries: job.completed_entries,
            total_entries: job.total_entries,
            durable_bytes: job.durable_bytes,
            destination: display(&job.destination),
            id: job.id,
        }
    }
}

/// A store of durable local packing jobs.
#[napi]
pub struct PackJobs(gaga_app::PackJobs);

#[napi]
pub fn open_pack_jobs<'env>(
    env: &'env Env,
    session: &Session,
    root: String,
) -> napi::Result<PromiseRaw<'env, PackJobs>> {
    work(env, session, |_| gaga_app::PackJobs::new(root), PackJobs)
}

#[napi]
impl PackJobs {
    #[napi]
    pub fn create<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        source: String,
        destination: String,
        settings: PackSettings,
    ) -> napi::Result<PromiseRaw<'env, String>> {
        let store = self.0.clone();
        let options = settings.options(PackOptions::new(source, destination))?;
        let create = move |ctx: &mut OperationContext<'_>| store.create_pack(&options, ctx);
        work(env, session, create, |id| id)
    }

    #[napi]
    pub fn list<'env>(
        &self,
        env: &'env Env,
        session: &Session,
    ) -> napi::Result<PromiseRaw<'env, Vec<PackJobStatus>>> {
        let store = self.0.clone();
        let jobs = |jobs: Vec<_>| jobs.into_iter().map(PackJobStatus::from).collect();
        work(env, session, move |_| store.list(), jobs)
    }

    #[napi]
    pub fn status<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        id: String,
    ) -> napi::Result<PromiseRaw<'env, PackJobStatus>> {
        let store = self.0.clone();
        work(
            env,
            session,
            move |_| store.status(&id),
            PackJobStatus::from,
        )
    }

    #[napi]
    pub fn pause<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        id: String,
    ) -> napi::Result<PromiseRaw<'env, ()>> {
        let store = self.0.clone();
        work(env, session, move |_| store.pause(&id), |()| ())
    }

    #[napi]
    pub fn resume<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        id: String,
    ) -> napi::Result<PromiseRaw<'env, PackReport>> {
        let store = self.0.clone();
        work(
            env,
            session,
            move |ctx| store.resume(&id, ctx),
            PackReport::from,
        )
    }

    #[napi]
    pub fn cancel<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        id: String,
    ) -> napi::Result<PromiseRaw<'env, ()>> {
        let store = self.0.clone();
        work(env, session, move |_| store.cancel(&id), |()| ())
    }
}
