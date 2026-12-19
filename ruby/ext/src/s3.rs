//! Optional Amazon S3 operations. Creating a client is the only step that
//! resolves AWS configuration. Nothing here runs for local archives.

use crate::app::{Cancel, LimitsArg, Packed, Source, compression, limits, packed, token};
use crate::convert::{FilePath, LocalPath, argument};
use crate::errors::{OrRaise, RbResult, closed, raise};
use crate::fork::{Home, Process};
use crate::gvl;
use crate::task::Task;
use gaga_app::s3::{
    self, ArchiveClass, AwsOptions, RecoveryOptions, RestoreAction, RestoreOptions, RestoreTier,
    S3Uri, TransferOptions, UploadJobOptions,
};
use gaga_app::{ArchiveOptions, OperationContext, PackOptions, Result};
use magnus::{IntoValue, RArray, Ruby, Symbol, Value, typed_data::Obj};
use std::env::var_os;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::SystemTime;

/// Becomes a Symbol.
struct Name(&'static str);
impl IntoValue for Name {
    fn into_value_with(self, ruby: &Ruby) -> Value {
        ruby.to_symbol(self.0).into_value_with(ruby)
    }
}

fn text(uri: &S3Uri) -> String {
    format!("s3://{}/{}", uri.bucket(), uri.key())
}

fn uri(ruby: &Ruby, uri: &str) -> RbResult<S3Uri> {
    uri.parse().or_raise(ruby)
}

fn object(ruby: &Ruby, uri: &str) -> RbResult<S3Uri> {
    S3Uri::parse_object(uri).or_raise(ruby)
}

/// Refuse what would hang or crash in a child process. All clients of a
/// process share the threads of one AWS runtime. A child does not have them,
/// so every request would wait forever.
fn require_runtime(ruby: &Ruby) -> RbResult<()> {
    static STARTED: OnceLock<Process> = OnceLock::new();
    let message = if STARTED.get_or_init(Process::current).require().is_err() {
        "the parent process used S3 before fork. Create the first S3::Client after fork, or start \
         a new process"
    } else if cfg!(target_os = "macos")
        && !Process::loaded().is_current()
        && var_os("OBJC_DISABLE_INITIALIZE_FORK_SAFETY").is_none()
    {
        // The AWS SDK reads the system certificates.
        "macOS stops processes that load system certificates after fork. Start the parent with \
         OBJC_DISABLE_INITIALIZE_FORK_SAFETY=YES"
    } else {
        return Ok(());
    };
    let error = gaga_core::Error::new(gaga_core::ErrorKind::Unsupported, message);
    Err(raise(ruby, error))
}

/// Run an operation that contacts AWS.
fn start<T: IntoValue + Send + 'static>(
    ruby: &Ruby,
    cancel: Cancel,
    operation: impl FnOnce(&mut OperationContext<'_>) -> Result<T> + Send + 'static,
) -> RbResult<Task> {
    require_runtime(ruby)?;
    Task::run(token(cancel), operation).or_raise(ruby)
}

/// Like `start` for an operation that changes nothing, see Task::read.
fn read<T: IntoValue + Send + 'static>(
    ruby: &Ruby,
    cancel: Cancel,
    operation: impl FnOnce(&mut OperationContext<'_>) -> Result<T> + Send + 'static,
) -> RbResult<Task> {
    require_runtime(ruby)?;
    Task::read(token(cancel), operation).or_raise(ruby)
}

fn storage_class(ruby: &Ruby, name: &str) -> RbResult<ArchiveClass> {
    match name {
        "DEEP_ARCHIVE" => Ok(ArchiveClass::DeepArchive),
        "STANDARD" => Ok(ArchiveClass::Standard),
        _ => Err(argument(
            ruby,
            "storage_class must be \"DEEP_ARCHIVE\" or \"STANDARD\"",
        )),
    }
}

fn restore_options(ruby: &Ruby, tier: Symbol, days: i32) -> RbResult<RestoreOptions> {
    let tier = match &*tier.name()? {
        "bulk" => RestoreTier::Bulk,
        "standard" => RestoreTier::Standard,
        _ => return Err(argument(ruby, "tier must be :bulk or :standard")),
    };
    Ok(RestoreOptions { tier, days })
}

type Metadata = (
    u64,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);
fn metadata(o: s3::ObjectMetadata) -> Metadata {
    (
        o.size,
        o.version_id,
        o.etag,
        o.storage_class,
        o.restore,
        o.archive_status,
        o.archive_id,
        o.index_sha256,
    )
}

type Status = (Metadata, Name, bool, Option<SystemTime>);
fn status(s: s3::RestoreStatus) -> Status {
    (
        metadata(s.object),
        Name(s.state.as_str()),
        s.state.available(),
        s.expires_at,
    )
}

type Plan = (Status, Name, i32, Name, u64);
fn plan(plan: s3::RestorePlan) -> Plan {
    let action = match plan.action {
        RestoreAction::WouldRequest => "would_request",
        RestoreAction::Accepted => "accepted",
        RestoreAction::AlreadyInProgress => "already_in_progress",
        RestoreAction::AlreadyAvailable => "already_available",
    };
    let bytes = plan.restore_bytes();
    (
        status(plan.before),
        Name(plan.options.tier.as_str()),
        plan.options.days,
        Name(action),
        bytes,
    )
}

/// Options of a direct pack: source, destination, compression, storage class,
/// part size, inventory limit and limits.
pub type DirectPack = (
    FilePath,
    String,
    Symbol,
    String,
    Option<u64>,
    Option<u64>,
    LimitsArg,
);

fn direct_pack(
    ruby: &Ruby,
    (source, destination, compression, class, part_bytes, inventory, limits): DirectPack,
    work_dir: Option<FilePath>,
) -> RbResult<(PackOptions<S3Uri>, TransferOptions)> {
    let options = PackOptions {
        compression: self::compression(ruby, compression)?,
        max_inventory_bytes: inventory,
        limits: self::limits(limits),
        ..PackOptions::s3(source, object(ruby, &destination)?)
    };
    let transfer = TransferOptions {
        storage_class: storage_class(ruby, &class)?,
        part_bytes,
        work_dir,
    };
    Ok((options, transfer))
}

/// Each client owns its configuration and credential cache.
#[magnus::wrap(class = "Gagarchive::Native::Client", free_immediately)]
pub struct Client {
    client: s3::S3Client,
    aws: AwsOptions,
}

impl Client {
    pub fn connect(ruby: &Ruby, profile: Option<String>, region: Option<String>) -> RbResult<Task> {
        let aws = AwsOptions { profile, region };
        read(ruby, None, move |_| {
            let client = s3::S3Client::new(aws.clone())?;
            Ok(Self { client, aws })
        })
    }

    pub fn identity(ruby: &Ruby, this: &Self) -> RbResult<Task> {
        let client = this.client.clone();
        read(ruby, None, move |_| {
            client
                .identity()
                .map(|identity| (identity.account, identity.arn))
        })
    }

    pub fn head(ruby: &Ruby, this: &Self, uri: String) -> RbResult<Task> {
        let object = object(ruby, &uri)?;
        let client = this.client.clone();
        read(ruby, None, move |_| client.head(&object).map(metadata))
    }

    pub fn list_objects(
        ruby: &Ruby,
        this: &Self,
        prefix: String,
        batch_size: usize,
        cancel: Cancel,
    ) -> RbResult<Task> {
        let prefix = uri(ruby, &prefix)?;
        let client = this.client.clone();
        require_runtime(ruby)?;
        Task::list(token(cancel), batch_size, move |stop, send| {
            client.list_objects(&prefix, &stop, |object| {
                let uri = format!("s3://{}/{}", prefix.bucket(), object.key);
                send((uri, object.key, object.size, object.storage_class))
            })
        })
        .or_raise(ruby)
    }

    /// Pin one object version, and optionally its detached index.
    pub fn open(
        ruby: &Ruby,
        this: &Self,
        uri: String,
        version_id: Option<String>,
        index_uri: Option<String>,
        cancel: Cancel,
    ) -> RbResult<Task> {
        let archive = object(ruby, &uri)?;
        let index = index_uri.map(|uri| object(ruby, &uri)).transpose()?;
        let client = this.client.clone();
        read(ruby, cancel, move |ctx| {
            ctx.cancellation.check()?;
            let archive = client.open_version(&archive, version_id.as_deref())?;
            ctx.cancellation.check()?;
            let index = index.map(|index| client.open(&index)).transpose()?;
            Ok(Source::remote(ArchiveOptions::s3(archive, index)))
        })
    }

    /// Scan the input and reserve scratch space. Only execute contacts S3.
    pub fn pack(
        ruby: &Ruby,
        this: &Self,
        options: DirectPack,
        work_dir: Option<FilePath>,
        cancel: Cancel,
    ) -> RbResult<Task> {
        let (options, transfer) = direct_pack(ruby, options, work_dir)?;
        let client = this.client.clone();
        start(ruby, cancel, move |ctx| {
            client.pack(&options, transfer, ctx).map(Transfer::new)
        })
    }

    /// Check a local archive. Only execute contacts S3.
    pub fn upload(
        ruby: &Ruby,
        this: &Self,
        (archive, destination, class, part_bytes, limits): UploadArguments,
        work_dir: Option<FilePath>,
        cancel: Cancel,
    ) -> RbResult<Task> {
        let destination = uri(ruby, &destination)?;
        let settings = TransferOptions {
            storage_class: storage_class(ruby, &class)?,
            part_bytes,
            work_dir,
        };
        let limits = self::limits(limits);
        let client = this.client.clone();
        start(ruby, cancel, move |ctx| {
            client
                .upload(&archive, destination, settings, limits, ctx)
                .map(Transfer::new)
        })
    }

    pub fn restore_status(
        ruby: &Ruby,
        this: &Self,
        uri: String,
        version_id: Option<String>,
    ) -> RbResult<Task> {
        let archive = object(ruby, &uri)?;
        let client = this.client.clone();
        read(ruby, None, move |_| {
            client
                .restore_status(&archive, version_id.as_deref())
                .map(status)
        })
    }

    pub fn plan_restore(
        ruby: &Ruby,
        this: &Self,
        uri: String,
        version_id: Option<String>,
        tier: Symbol,
        days: i32,
    ) -> RbResult<Task> {
        let archive = object(ruby, &uri)?;
        let options = restore_options(ruby, tier, days)?;
        let client = this.client.clone();
        read(ruby, None, move |_| {
            client
                .plan_restore(&archive, version_id.as_deref(), options)
                .map(plan)
        })
    }

    /// Request a temporary copy. This can incur AWS charges.
    pub fn restore(
        ruby: &Ruby,
        this: &Self,
        uri: String,
        version_id: Option<String>,
        tier: Symbol,
        days: i32,
        cancel: Cancel,
    ) -> RbResult<Task> {
        let archive = object(ruby, &uri)?;
        let options = restore_options(ruby, tier, days)?;
        let client = this.client.clone();
        start(ruby, cancel, move |ctx| {
            client
                .restore(&archive, version_id.as_deref(), options, &ctx.cancellation)
                .map(plan)
        })
    }

    pub fn recover_index(
        ruby: &Ruby,
        this: &Self,
        stage_uri: String,
        part_bytes: Option<u64>,
        work_dir: Option<FilePath>,
        limits: LimitsArg,
        cancel: Cancel,
    ) -> RbResult<Task> {
        let stage = object(ruby, &stage_uri)?;
        let options = RecoveryOptions {
            work_dir,
            part_bytes,
            limits: self::limits(limits),
        };
        let client = this.client.clone();
        start(ruby, cancel, move |ctx| {
            let report = client.recover_index(&stage, options, ctx)?;
            Ok((
                text(&report.archive),
                text(&report.index),
                report.archive_id,
                report.index_size,
                report.already_published,
            ))
        })
    }
}

/// A single-use plan with private scratch files.
#[magnus::wrap(class = "Gagarchive::Native::Transfer", free_immediately)]
pub struct Transfer {
    process: Process,
    /// Empty after `execute` or `close`.
    plan: Mutex<Option<Home<s3::Transfer>>>,
}

type PlanFields = (
    String,
    String,
    String,
    String,
    String,
    u64,
    u64,
    u64,
    u64,
    LocalPath,
);

impl Transfer {
    fn new(transfer: s3::Transfer) -> Self {
        Self {
            process: Process::current(),
            plan: Mutex::new(Some(Home::new(transfer))),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<Home<s3::Transfer>>> {
        self.plan.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_closed(&self) -> bool {
        !self.process.is_current() || self.lock().is_none()
    }

    pub fn plan(ruby: &Ruby, this: &Self) -> RbResult<PlanFields> {
        this.process.require().or_raise(ruby)?;
        let fields = {
            let mut transfer = this.lock();
            transfer.as_mut().map(|transfer| {
                let plan = transfer.get()?.plan();
                Ok((
                    text(&plan.archive),
                    text(&plan.index),
                    text(&plan.stage),
                    plan.archive_id.to_string(),
                    plan.storage_class.as_str().to_owned(),
                    plan.max_archive_bytes,
                    plan.max_index_bytes,
                    plan.part_bytes,
                    plan.scratch_bytes,
                    LocalPath::from(&*plan.job_dir),
                ))
            })
        };
        fields
            .ok_or_else(|| closed(ruby, "transfer"))?
            .or_raise(ruby)
    }

    pub fn execute(ruby: &Ruby, this: &Self, cancel: Cancel) -> RbResult<Task> {
        this.process.require().or_raise(ruby)?;
        let transfer = this.lock().take();
        let transfer = transfer.ok_or_else(|| closed(ruby, "transfer"))?;
        let transfer = transfer.take().or_raise(ruby)?;
        start(
            ruby,
            cancel,
            move |ctx| -> Result<(Packed, String, usize, u64)> {
                let report = transfer.execute(ctx)?;
                Ok((
                    packed(&report.archive),
                    report.index_sha256.to_string(),
                    report.parts.len(),
                    report.spool.peak_bytes,
                ))
            },
        )
    }

    pub fn close(ruby: &Ruby, this: &Self) -> RbResult<()> {
        if !this.process.is_current() {
            return Ok(());
        }
        let transfer = this.lock().take();
        gvl::brief(ruby, || drop(transfer))
    }
}

/// Archive, destination, storage class, part size and limits.
pub type UploadArguments = (FilePath, String, String, Option<u64>, LimitsArg);

/// A store of durable uploads and direct packing jobs.
#[magnus::wrap(class = "Gagarchive::Native::UploadJobs", free_immediately)]
pub struct UploadJobs(s3::UploadJobs);

type JobStatus = (
    String,
    Symbol,
    bool,
    bool,
    u64,
    u64,
    bool,
    bool,
    Option<String>,
    Option<String>,
);
fn job_status(ruby: &Ruby, job: s3::JobStatus) -> JobStatus {
    (
        job.id,
        ruby.to_symbol(job.phase.as_str()),
        job.running,
        job.pause_requested,
        job.confirmed_bytes,
        job.archive_bytes,
        job.archive_bytes_estimated,
        job.direct_pack,
        job.aws.profile,
        job.aws.region,
    )
}

impl UploadJobs {
    pub fn new(ruby: &Ruby, root: FilePath) -> RbResult<Self> {
        gvl::brief(ruby, || s3::UploadJobs::new(root))?
            .map(Self)
            .or_raise(ruby)
    }

    pub fn create_pack(
        ruby: &Ruby,
        this: &Self,
        client: Obj<Client>,
        options: DirectPack,
        cancel: Cancel,
    ) -> RbResult<Task> {
        let (options, transfer) = direct_pack(ruby, options, None)?;
        let (store, aws, client) = (this.0.clone(), client.aws.clone(), client.client.clone());
        start(ruby, cancel, move |ctx| {
            store.create_pack(&client, &options, transfer, aws, ctx)
        })
    }

    pub fn create_upload(
        ruby: &Ruby,
        this: &Self,
        client: Obj<Client>,
        (archive, destination, class, part_bytes, limits): UploadArguments,
        cancel: Cancel,
    ) -> RbResult<Task> {
        let destination = uri(ruby, &destination)?;
        let options = UploadJobOptions {
            storage_class: storage_class(ruby, &class)?,
            part_bytes,
            limits: self::limits(limits),
            aws: client.aws.clone(),
        };
        let (store, client) = (this.0.clone(), client.client.clone());
        start(ruby, cancel, move |ctx| {
            store.create_upload(&client, archive, destination, options, ctx)
        })
    }

    pub fn list(ruby: &Ruby, this: &Self) -> RbResult<RArray> {
        let jobs = gvl::brief(ruby, || this.0.list())?.or_raise(ruby)?;
        Ok(ruby.ary_from_iter(jobs.into_iter().map(|job| job_status(ruby, job))))
    }
    pub fn status(ruby: &Ruby, this: &Self, id: String) -> RbResult<JobStatus> {
        let job = gvl::brief(ruby, || this.0.status(&id))?.or_raise(ruby)?;
        Ok(job_status(ruby, job))
    }
    pub fn pause(ruby: &Ruby, this: &Self, id: String) -> RbResult<()> {
        gvl::brief(ruby, || this.0.pause(&id))?.or_raise(ruby)
    }
    pub fn resume(
        ruby: &Ruby,
        this: &Self,
        id: String,
        client: Obj<Client>,
        cancel: Cancel,
    ) -> RbResult<Task> {
        let (store, client) = (this.0.clone(), client.client.clone());
        start(ruby, cancel, move |ctx| {
            store.resume(&id, &client, ctx).map(|report| {
                (
                    report.sent_bytes,
                    report.reused_bytes,
                    report.source_bytes_read,
                )
            })
        })
    }
    pub fn cancel(ruby: &Ruby, this: &Self, id: String, client: Obj<Client>) -> RbResult<Task> {
        let (store, client) = (this.0.clone(), client.client.clone());
        start(ruby, None, move |_| store.cancel(&id, &client))
    }
}
