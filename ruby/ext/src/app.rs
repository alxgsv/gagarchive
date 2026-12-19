//! Local operations of the Application API. Long ones return a Task.

use crate::convert::{self, ArchivePath, FilePath, Info, LocalPath, argument, options, uuid};
use crate::entries::Entry;
use crate::errors::{OrRaise, RbResult};
use crate::fork::Process;
use crate::gvl;
use crate::task::{Counters, Task, counters};
use gaga_app::{ArchiveOptions, Compression, OperationContext, PackOptions, PackReport};
use magnus::{RArray, Ruby, Symbol, TryConvert, typed_data::Obj};

#[magnus::wrap(class = "Gagarchive::App::CancellationToken", free_immediately)]
#[derive(Default)]
pub struct Token(gaga_app::CancellationToken);

impl Token {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.cancel();
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.check().is_err()
    }
}

pub type Cancel = Option<Obj<Token>>;
pub fn token(cancel: Cancel) -> Option<gaga_app::CancellationToken> {
    cancel.map(|token| token.0.clone())
}

#[magnus::wrap(class = "Gagarchive::App::Limits", free_immediately)]
pub struct Limits(gaga_app::Limits);

impl Limits {
    pub fn new(
        max_entries: Option<u64>,
        max_output_bytes: Option<u64>,
        max_root_bytes: Option<u64>,
        max_directory_bytes: Option<u64>,
    ) -> Self {
        Self(gaga_app::Limits {
            read: options(max_root_bytes, max_output_bytes, max_directory_bytes),
            max_entries: max_entries.unwrap_or(u64::MAX),
        })
    }
}

pub type LimitsArg = Option<Obj<Limits>>;
pub fn limits(limits: LimitsArg) -> gaga_app::Limits {
    limits.map(|limits| limits.0).unwrap_or_default()
}

#[magnus::wrap(class = "Gagarchive::App::Selection", free_immediately)]
pub struct Selection(gaga_app::Selection);

impl Selection {
    /// Glob patterns, or exact names.
    pub fn new(ruby: &Ruby, paths: RArray, literal: bool) -> RbResult<Self> {
        let paths: Vec<String> = paths
            .into_iter()
            .map(|path| ArchivePath::try_convert(path).map(|path| path.0))
            .collect::<RbResult<_>>()?;
        gvl::brief(ruby, || match literal {
            true => gaga_app::Selection::literal(paths),
            false => gaga_app::Selection::new(paths),
        })?
        .map(Self)
        .or_raise(ruby)
    }
}

type SelectionArg = Option<Obj<Selection>>;
fn selection(value: SelectionArg) -> gaga_app::Selection {
    value
        .map(|selection| selection.0.clone())
        .unwrap_or_default()
}

/// An explicit archive location with its pinned remote objects.
#[magnus::wrap(class = "Gagarchive::App::Source", free_immediately)]
pub struct Source {
    options: ArchiveOptions,
    /// Remote sources keep connections, which a child process cannot share.
    remote: Option<Process>,
}

impl Source {
    pub fn local(path: FilePath, embedded_only: bool) -> Self {
        let mut options = ArchiveOptions::new(path);
        options.embedded_only = embedded_only;
        Self {
            options,
            remote: None,
        }
    }

    #[cfg(any(feature = "http", feature = "s3"))]
    pub fn remote(options: ArchiveOptions) -> Self {
        Self {
            options,
            remote: Some(Process::current()),
        }
    }

    #[cfg(feature = "http")]
    pub fn http(
        ruby: &Ruby,
        url: String,
        index_url: Option<String>,
        suffix_bytes: Option<usize>,
        timeout: Option<f64>,
        retries: Option<u8>,
    ) -> RbResult<Task> {
        use gaga_app::{HttpOptions, HttpSource};
        use std::time::Duration;
        let default = HttpOptions::default();
        let timeout = timeout.map(Duration::try_from_secs_f64).transpose();
        let options = HttpOptions {
            suffix_bytes: suffix_bytes.unwrap_or(default.suffix_bytes),
            timeout: timeout
                .map_err(|_| argument(ruby, "timeout must be a positive number of seconds"))?
                .unwrap_or(default.timeout),
            retries: retries.unwrap_or(default.retries),
        };
        Task::read(None, move |_| {
            let open = |url: &str| HttpSource::open_with(url, options);
            let index = index_url.as_deref().map(open).transpose()?;
            Ok(Self::remote(ArchiveOptions::http(open(&url)?, index)))
        })
        .or_raise(ruby)
    }

    fn with(ruby: &Ruby, this: &Self, limits: LimitsArg) -> RbResult<ArchiveOptions> {
        if let Some(process) = this.remote {
            process.require().or_raise(ruby)?;
        }
        let mut options = this.options.clone();
        options.limits = self::limits(limits);
        Ok(options)
    }
}

pub fn compression(ruby: &Ruby, name: Symbol) -> RbResult<Compression> {
    match &*name.name()? {
        "auto" => Ok(Compression::Auto),
        "store" => Ok(Compression::Store),
        "zstd" => Ok(Compression::Zstandard),
        _ => Err(argument(ruby, "compression must be :auto, :store or :zstd")),
    }
}

pub type Packed = (String, u64, u64, u64);
pub fn packed(report: &PackReport) -> Packed {
    (
        uuid(report.archive_id),
        report.archive_size,
        report.index_size,
        report.entries,
    )
}

fn report(report: gaga_app::ReadReport) -> (Info, Counters) {
    (convert::info(&report.info), counters(report.progress))
}

/// The arguments shared by pack and PackJobs#create, in the order in which
/// Ruby passes them.
pub type PackArguments = (FilePath, FilePath, bool, Symbol, Option<u64>, LimitsArg);

fn pack_options(
    ruby: &Ruby,
    (source, destination, index, compression, inventory, limits): PackArguments,
) -> RbResult<PackOptions> {
    Ok(PackOptions {
        compression: self::compression(ruby, compression)?,
        create_external_index: index,
        max_inventory_bytes: inventory,
        limits: self::limits(limits),
        ..PackOptions::new(source, destination)
    })
}

pub fn pack(ruby: &Ruby, options: PackArguments, cancel: Cancel) -> RbResult<Task> {
    let options = pack_options(ruby, options)?;
    Task::run(token(cancel), move |ctx| {
        gaga_app::pack(&options, ctx).map(|report| packed(&report))
    })
    .or_raise(ruby)
}

pub fn build_index(
    ruby: &Ruby,
    archive: Obj<Source>,
    destination: Option<FilePath>,
    limits: LimitsArg,
    cancel: Cancel,
) -> RbResult<Task> {
    let options = Source::with(ruby, &archive, limits)?;
    Task::run(token(cancel), move |ctx| {
        let report = gaga_app::index(&options, destination.as_deref(), ctx)?;
        Ok((
            LocalPath::from(&*report.destination),
            convert::info(&report.info),
        ))
    })
    .or_raise(ruby)
}

pub fn list_entries(
    ruby: &Ruby,
    archive: Obj<Source>,
    selection: SelectionArg,
    batch_size: usize,
    limits: LimitsArg,
    cancel: Cancel,
) -> RbResult<Task> {
    let options = Source::with(ruby, &archive, limits)?;
    let selection = self::selection(selection);
    Task::list(token(cancel), batch_size, move |stop, send| {
        let mut ignore = |_| {};
        let mut ctx = OperationContext::new(&mut ignore);
        ctx.cancellation = stop;
        selection
            .list(&options, &mut ctx, |entry| send(Entry(entry.clone())))
            .map(|_| ())
    })
    .or_raise(ruby)
}

pub fn verify(
    ruby: &Ruby,
    archive: Obj<Source>,
    limits: LimitsArg,
    cancel: Cancel,
) -> RbResult<Task> {
    let options = Source::with(ruby, &archive, limits)?;
    Task::read(token(cancel), move |ctx| {
        gaga_app::verify(&options, ctx).map(report)
    })
    .or_raise(ruby)
}

pub fn extract(
    ruby: &Ruby,
    archive: Obj<Source>,
    destination: FilePath,
    selection: SelectionArg,
    limits: LimitsArg,
    cancel: Cancel,
) -> RbResult<Task> {
    let options = Source::with(ruby, &archive, limits)?;
    let selection = self::selection(selection);
    Task::run(token(cancel), move |ctx| {
        selection.extract(&options, &destination, ctx).map(report)
    })
    .or_raise(ruby)
}

/// A store of durable local packing jobs. Jobs are only known by their ID.
#[magnus::wrap(class = "Gagarchive::Native::PackJobs", free_immediately)]
pub struct PackJobs(gaga_app::PackJobs);

type Status = (String, Symbol, bool, bool, u64, u64, u64, LocalPath);

fn status(ruby: &Ruby, job: &gaga_app::PackJobStatus) -> Status {
    (
        job.id.clone(),
        ruby.to_symbol(job.phase.as_str()),
        job.running,
        job.pause_requested,
        job.completed_entries,
        job.total_entries,
        job.durable_bytes,
        LocalPath::from(&*job.destination),
    )
}

impl PackJobs {
    pub fn new(ruby: &Ruby, root: FilePath) -> RbResult<Self> {
        gvl::brief(ruby, || gaga_app::PackJobs::new(root))?
            .map(Self)
            .or_raise(ruby)
    }

    pub fn create(
        ruby: &Ruby,
        this: &Self,
        options: PackArguments,
        cancel: Cancel,
    ) -> RbResult<Task> {
        let options = pack_options(ruby, options)?;
        let store = this.0.clone();
        Task::run(token(cancel), move |ctx| store.create_pack(&options, ctx)).or_raise(ruby)
    }

    pub fn list(ruby: &Ruby, this: &Self) -> RbResult<RArray> {
        let jobs = gvl::brief(ruby, || this.0.list())?.or_raise(ruby)?;
        Ok(ruby.ary_from_iter(jobs.iter().map(|job| status(ruby, job))))
    }
    pub fn status(ruby: &Ruby, this: &Self, id: String) -> RbResult<Status> {
        let job = gvl::brief(ruby, || this.0.status(&id))?.or_raise(ruby)?;
        Ok(status(ruby, &job))
    }
    pub fn pause(ruby: &Ruby, this: &Self, id: String) -> RbResult<()> {
        gvl::brief(ruby, || this.0.pause(&id))?.or_raise(ruby)
    }
    pub fn cancel(ruby: &Ruby, this: &Self, id: String) -> RbResult<()> {
        gvl::brief(ruby, || this.0.cancel(&id))?.or_raise(ruby)
    }
    pub fn resume(ruby: &Ruby, this: &Self, id: String, cancel: Cancel) -> RbResult<Task> {
        let store = this.0.clone();
        Task::run(token(cancel), move |ctx| {
            store.resume(&id, ctx).map(|report| packed(&report))
        })
        .or_raise(ruby)
    }
}
