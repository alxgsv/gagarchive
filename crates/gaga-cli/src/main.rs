use clap::{Args, Parser, Subcommand, ValueEnum};
use gaga_app::{
    ArchiveOptions, Compression, EntryKind, Error, ErrorKind, Limits, OperationContext, PackJobs,
    PackOptions, Progress, Result, Selection,
};
use serde_json::{Value, json};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

#[cfg(feature = "s3")]
mod init;

#[derive(Parser)]
#[command(
    name = "gaga",
    version,
    about = "Create, inspect and restore Gagarchive files"
)]
struct Cli {
    /// Emit JSON Lines on stdout.
    #[arg(long, global = true)]
    json: bool,
    /// Report cumulative counters on stderr.
    #[arg(long, global = true)]
    progress: bool,
    /// Limit packing input, decoded output or the staged index size for recovery.
    #[arg(long, global = true)]
    max_bytes: Option<u64>,
    /// Limit the number of entries in the entire archive.
    #[arg(long, global = true)]
    max_entries: Option<u64>,
    /// Private persistent workspace for resumable jobs.
    #[arg(long, global = true)]
    jobs_dir: Option<PathBuf>,
    #[command(flatten)]
    aws: Aws,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Aws {
    /// Use only this AWS profile for S3 and STS.
    #[cfg(feature = "s3")]
    #[arg(long, global = true)]
    profile: Option<String>,
    /// Override the SDK region for S3 and STS.
    #[cfg(feature = "s3")]
    #[arg(long, global = true)]
    region: Option<String>,
}

#[cfg(feature = "s3")]
impl Aws {
    fn client(&self) -> Result<gaga_app::s3::S3Client> {
        gaga_app::s3::S3Client::new(gaga_app::s3::AwsOptions {
            profile: self.profile.clone(),
            region: self.region.clone(),
        })
    }
}

#[derive(Args)]
struct Paths {
    /// Exact paths, directory trees or quoted globs. Omit to select everything.
    #[arg(value_name = "PATH", value_parser = entry_selector)]
    paths: Vec<String>,
    /// Treat every path literally, including *, ? and brackets.
    #[arg(long)]
    literal: bool,
}

// A second URI cannot be an archive entry. Reject it at the argument
// boundary so malformed commands follow the signed URL redaction path.
fn entry_selector(value: &str) -> std::result::Result<String, &'static str> {
    if value.contains("://") {
        return Err("expected an archive path or pattern");
    }
    Ok(value.to_owned())
}

impl Paths {
    fn selection(self) -> Result<Selection> {
        if self.literal {
            Selection::literal(self.paths)
        } else {
            Selection::new(self.paths)
        }
    }
}

#[derive(Args)]
struct Archive {
    /// Archive or index path, including enabled remote transports.
    archive: PathBuf,
    /// Ignore a local sibling .ggi and use the embedded index.
    #[arg(long)]
    embedded_only: bool,
    /// Match an explicit .ggi on the same transport (HTTP(S) or S3).
    #[cfg(any(feature = "http", feature = "s3"))]
    #[arg(long, conflicts_with = "embedded_only")]
    index_url: Option<String>,
    /// Pin the primary S3 object to this version.
    #[cfg(feature = "s3")]
    #[arg(long)]
    version_id: Option<String>,
}

fn remote_url(path: &std::path::Path) -> Option<&str> {
    path.to_str().filter(|text| {
        text.split_once("://").is_some_and(|(scheme, _)| {
            scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
        })
    })
}

fn s3_uri(path: &std::path::Path) -> Option<&str> {
    path.to_str().filter(|v| v.starts_with("s3://"))
}

fn local_output(path: &std::path::Path) -> Result<()> {
    require_local(path, "specify a local destination")
}

fn require_local(path: &std::path::Path, message: &'static str) -> Result<()> {
    if remote_url(path).is_some() || s3_uri(path).is_some() {
        return Err(Error::new(ErrorKind::Unsupported, message));
    }
    Ok(())
}

impl Archive {
    fn options(self, limits: Limits, _aws: &Aws) -> Result<ArchiveOptions> {
        #[cfg(feature = "s3")]
        if self.version_id.is_some() && s3_uri(&self.archive).is_none() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "--version-id requires an S3 object",
            ));
        }
        let mut options = if let Some(uri) = s3_uri(&self.archive) {
            #[cfg(feature = "s3")]
            {
                let object = gaga_app::s3::S3Uri::parse_object(uri)?;
                if self.version_id.as_deref() == Some("") {
                    return Err(Error::new(ErrorKind::Unsupported, "empty S3 version ID"));
                }
                let index = self
                    .index_url
                    .as_deref()
                    .map(gaga_app::s3::S3Uri::parse_object)
                    .transpose()?;
                let client = _aws.client()?;
                let object = client.open_version(&object, self.version_id.as_deref())?;
                let index = index.as_ref().map(|i| client.open(i)).transpose()?;
                ArchiveOptions::s3(object, index)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = uri;
                return Err(Error::new(ErrorKind::Unsupported, "S3 support disabled"));
            }
        } else if let Some(url) = remote_url(&self.archive) {
            #[cfg(feature = "http")]
            {
                let object = gaga_app::HttpSource::open(url)?;
                let index = self
                    .index_url
                    .as_deref()
                    .map(gaga_app::HttpSource::open)
                    .transpose()?;
                ArchiveOptions::http(object, index)
            }
            #[cfg(not(feature = "http"))]
            {
                let _ = url;
                return Err(Error::new(ErrorKind::Unsupported, "HTTP support disabled"));
            }
        } else {
            #[cfg(any(feature = "http", feature = "s3"))]
            if self.index_url.is_some() {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "--index-url requires a remote archive",
                ));
            }
            ArchiveOptions::new(self.archive)
        };
        options.limits = limits;
        options.embedded_only = self.embedded_only;
        Ok(options)
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum Policy {
    Auto,
    Store,
    Zstd,
}

#[cfg(feature = "s3")]
#[derive(Args)]
struct TransferArgs {
    /// Estimate remote output and scratch space without writing to S3.
    #[arg(long)]
    dry_run: bool,
    /// Storage class of the .gga object. The .ggi is always Standard.
    #[arg(long,value_parser=["DEEP_ARCHIVE","STANDARD"])]
    storage_class: Option<String>,
    /// Existing local directory for private S3 scratch files.
    #[arg(long)]
    work_dir: Option<PathBuf>,
}

#[cfg(feature = "s3")]
impl TransferArgs {
    fn options(&self) -> gaga_app::s3::TransferOptions {
        use gaga_app::s3::{ArchiveClass, TransferOptions};
        TransferOptions {
            work_dir: self.work_dir.clone(),
            storage_class: match self.storage_class.as_deref() {
                Some("STANDARD") => ArchiveClass::Standard,
                _ => ArchiveClass::DeepArchive,
            },
            ..Default::default()
        }
    }
}

#[derive(Subcommand)]
enum Command {
    /// Check S3 prefix access or plan creation of a new bucket.
    #[cfg(feature = "s3")]
    Init(init::Init),
    /// Show the effective AWS account and principal ARN using STS.
    #[cfg(feature = "s3")]
    Whoami,
    /// Show S3 metadata without requesting object data or restoration.
    #[cfg(feature = "s3")]
    Head { object: String },
    /// Check archive availability and expiry with S3 metadata only.
    #[cfg(feature = "s3")]
    Status {
        archive: String,
        /// Address a specific S3 object version instead of the current key.
        #[arg(long)]
        version_id: Option<String>,
    },
    /// Request a temporary copy of an entire S3 archive. Charges may apply.
    #[cfg(feature = "s3")]
    Restore {
        archive: String,
        /// Address a specific S3 object version instead of the current key.
        #[arg(long)]
        version_id: Option<String>,
        /// Preview the request with HEAD only.
        #[arg(long)]
        dry_run: bool,
        /// Retrieval tier (default bulk).
        #[arg(long, value_parser = ["bulk", "standard"])]
        tier: Option<String>,
        /// Temporary copy duration in days (default 1).
        #[arg(long, value_parser = clap::value_parser!(i32).range(1..))]
        days: Option<i32>,
    },
    /// List S3 objects recursively under a prefix.
    #[cfg(feature = "s3")]
    Objects {
        prefix: String,
        /// Show only keys ending in .ggi.
        #[arg(long)]
        indexes_only: bool,
    },
    /// Recover a missing .ggi from a trusted S3 staging object, then remove that stage.
    #[cfg(feature = "s3")]
    RecoverIndex {
        /// Full S3 URI of the staging object under .gaga/jobs/.
        stage: String,
        /// Existing directory for the temporary index and one S3 part.
        #[arg(long)]
        work_dir: Option<PathBuf>,
    },
    /// List persistent jobs without contacting AWS.
    Jobs,
    /// Ask the current worker to pause at a checkpoint.
    Pause { id: String },
    /// Continue a recorded job.
    Resume { id: String },
    /// Discard an idle job before publication.
    Cancel { id: String },
    /// Upload an existing .gga and publish its embedded index beside it.
    #[cfg(feature = "s3")]
    Upload {
        /// Record the job in the persistent jobs directory. Ctrl+C pauses it.
        #[arg(long,conflicts_with_all=["dry_run","work_dir"])]
        resumable: bool,
        archive: PathBuf,
        destination: String,
        #[command(flatten)]
        transfer: TransferArgs,
    },
    /// Archive a file or the contents of a directory.
    Pack {
        /// Checkpoint packing. Ctrl+C pauses the job.
        #[cfg_attr(feature="s3",arg(conflicts_with_all=["dry_run","work_dir"]))]
        #[arg(long)]
        resumable: bool,
        source: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        /// Also create the sibling .ggi.
        #[arg(long)]
        index: bool,
        #[arg(long, value_enum)]
        compression: Option<Policy>,
        /// Limit bytes used by the temporary SQLite inventory file.
        #[arg(long)]
        max_inventory_bytes: Option<u64>,
        #[cfg(feature = "s3")]
        #[command(flatten)]
        transfer: TransferArgs,
    },
    /// Rebuild the external index without decoding files.
    Index {
        archive: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// List matching entries in an archive or offline .ggi.
    Ls {
        #[command(flatten)]
        source: Archive,
        #[command(flatten)]
        paths: Paths,
    },
    /// Check all entries, payloads and any associated external index.
    Verify {
        #[command(flatten)]
        source: Archive,
    },
    /// Extract matching entries without overwrites.
    Extract {
        #[command(flatten)]
        source: Archive,
        #[command(flatten)]
        paths: Paths,
        /// Target directory, defaulting to the current directory.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

fn safe_text(text: &str) -> String {
    if text.chars().any(char::is_control) {
        format!("{text:?}")
    } else {
        text.to_owned()
    }
}

fn emit(
    out: &mut impl Write,
    machine: bool,
    value: Value,
    text: std::fmt::Arguments<'_>,
) -> Result<()> {
    let result = if machine {
        writeln!(out, "{value}")
    } else {
        writeln!(out, "{text}")
    };
    result.map_err(|e| Error::new(ErrorKind::Unavailable, "write stdout").with_source(e))
}

#[cfg(feature = "s3")]
fn send_transfer(
    transfer: gaga_app::s3::Transfer,
    dry_run: bool,
    out: &mut impl Write,
    json: bool,
    ctx: &mut OperationContext<'_>,
) -> Result<()> {
    let plan = transfer.plan();
    let archive = format!("s3://{}/{}", plan.archive.bucket(), plan.archive.key());
    let index = format!("s3://{}/{}", plan.index.bucket(), plan.index.key());
    if dry_run {
        return emit(
            out,
            json,
            json!({"archive":archive,"index":index,"storage_class":plan.storage_class.as_str(),
            "index_storage_class":"STANDARD","max_archive_bytes":plan.max_archive_bytes,
            "max_index_bytes":plan.max_index_bytes,"part_bytes":plan.part_bytes,"scratch_bytes":plan.scratch_bytes}),
            format_args!(
                "{} ({}) and {} (STANDARD)\nAt most {} archive bytes, {} index bytes, {} bytes per part, {} additional scratch bytes",
                safe_text(&archive),
                plan.storage_class.as_str(),
                safe_text(&index),
                plan.max_archive_bytes,
                plan.max_index_bytes,
                plan.part_bytes,
                plan.scratch_bytes
            ),
        );
    }
    let job = plan.job_dir.clone();
    let id = plan.archive_id.clone();
    let stage = plan.stage.key().to_owned();
    let result = transfer.execute(ctx).inspect_err(|_| {
        if job.join("pending").exists() {
            eprintln!("gaga: incomplete publication. Check job {job:?} and staging key {stage}");
        }
    })?;
    emit(
        out,
        json,
        json!({"archive":archive,"index":index,"archive_id":id,"entries":result.archive.entries,
        "archive_size":result.archive.archive_size,"index_size":result.archive.index_size,
        "index_sha256":result.index_sha256,"parts":result.parts.len(),"peak_part_bytes":result.spool.peak_bytes}),
        format_args!(
            "Uploaded {} bytes in {} parts to {} and published {}",
            result.archive.archive_size,
            result.parts.len(),
            safe_text(&archive),
            safe_text(&index)
        ),
    )
}

fn job_root(root: Option<PathBuf>) -> Result<PathBuf> {
    let root = root
        .or_else(|| std::env::var_os("GAGA_JOBS_DIR").map(PathBuf::from))
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|p| !p.is_empty())
                .map(|p| PathBuf::from(p).join(".local/state/gaga/jobs"))
        })
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| Error::new(ErrorKind::Unsupported, "set --jobs-dir for persistent jobs"))?;
    Ok(root)
}

enum Store {
    Pack(PackJobs),
    #[cfg(feature = "s3")]
    Upload(gaga_app::s3::UploadJobs),
}

fn job_store(root: Option<PathBuf>, id: &str) -> Result<Store> {
    let root = job_root(root)?;
    if PackJobs::is_pack_id(id) {
        return Ok(Store::Pack(PackJobs::new(root)?));
    }
    #[cfg(feature = "s3")]
    return Ok(Store::Upload(gaga_app::s3::UploadJobs::new(root)?));
    #[cfg(not(feature = "s3"))]
    Err(Error::new(
        ErrorKind::Unsupported,
        "expected a local pack job ID",
    ))
}

fn resume_pack(
    store: &PackJobs,
    id: &str,
    out: &mut impl Write,
    json: bool,
    ctx: &mut OperationContext<'_>,
) -> Result<()> {
    eprintln!("gaga: pack job {id}");
    let result = store.resume(id, ctx)?;
    emit(
        out,
        json,
        json!({"id":id,"phase":"completed","entries":result.entries,
            "archive_size":result.archive_size,"index_size":result.index_size}),
        format_args!(
            "Completed {id}, packed {} entries into {} bytes",
            result.entries, result.archive_size
        ),
    )
}

#[cfg(feature = "s3")]
fn job_client(
    store: &gaga_app::s3::UploadJobs,
    id: &str,
    aws: &Aws,
) -> Result<gaga_app::s3::S3Client> {
    let mut saved = store.status(id)?.aws;
    if aws.profile.is_some() {
        saved.profile = aws.profile.clone();
    }
    if aws.region.is_some() {
        saved.region = aws.region.clone();
    }
    gaga_app::s3::S3Client::new(saved)
}

#[cfg(feature = "s3")]
fn resume_upload(
    store: &gaga_app::s3::UploadJobs,
    id: &str,
    client: &gaga_app::s3::S3Client,
    out: &mut impl Write,
    json: bool,
    ctx: &mut OperationContext<'_>,
) -> Result<()> {
    eprintln!("gaga: upload job {id}");
    let stats = store.resume(id, client, ctx)?;
    emit(
        out,
        json,
        json!({"id":id,"phase":"completed","sent_bytes":stats.sent_bytes,
        "reused_bytes":stats.reused_bytes,"source_bytes_read":stats.source_bytes_read}),
        format_args!(
            "Completed {id}, sent {} bytes, reused {} bytes",
            stats.sent_bytes, stats.reused_bytes
        ),
    )
}

#[cfg(feature = "s3")]
fn describe_restore(archive: &str, status: &gaga_app::s3::RestoreStatus) -> String {
    let meta = &status.object;
    let mut text = format!(
        "{} ({} bytes, {}, {})",
        safe_text(archive),
        meta.size,
        safe_text(&meta.storage_class),
        status.state.as_str()
    );
    if let Some(version) = &meta.version_id {
        text.push_str(&format!(", version {}", safe_text(version)));
    }
    if let Some(expiry) = status.expiration() {
        text.push_str(&format!(", expires {expiry}"));
    }
    text
}

fn run(cli: Cli) -> Result<()> {
    let mut limits = Limits::default();
    if let Some(n) = cli.max_bytes {
        limits.read.max_output_bytes = n;
    }
    if let Some(n) = cli.max_entries {
        limits.max_entries = n;
    }
    let mut report = |p: Progress| {
        if cli.progress {
            let _ = writeln!(
                io::stderr(),
                "{} entries, {} bytes in, {} bytes out",
                p.completed_entries,
                p.input_bytes,
                p.output_bytes
            );
        }
    };
    let mut ctx = OperationContext::new(&mut report);
    let token = ctx.cancellation.clone();
    ctrlc::set_handler(move || token.cancel())
        .map_err(|e| Error::new(ErrorKind::Unavailable, "install Ctrl+C handler").with_source(e))?;
    let mut out = io::stdout().lock();
    match cli.command {
        #[cfg(feature = "s3")]
        Command::Init(init) => init.run(&cli.aws, cli.json, &mut out, &ctx.cancellation),
        #[cfg(feature = "s3")]
        Command::Whoami => {
            let identity = cli.aws.client()?.identity()?;
            emit(
                &mut out,
                cli.json,
                json!({"account":identity.account,"arn":identity.arn}),
                format_args!(
                    "{} {}",
                    safe_text(&identity.account),
                    safe_text(&identity.arn)
                ),
            )
        }
        #[cfg(feature = "s3")]
        Command::Head { object } => {
            let object = gaga_app::s3::S3Uri::parse_object(&object)?;
            let info = cli.aws.client()?.head(&object)?;
            emit(
                &mut out,
                cli.json,
                json!({
                    "size":info.size, "storage_class":info.storage_class, "etag":info.etag,
                    "version_id":info.version_id, "restore":info.restore, "archive_id":info.archive_id,
                    "index_sha256":info.index_sha256
                }),
                format_args!(
                    "{} bytes, {}, restore header {}",
                    info.size,
                    safe_text(&info.storage_class),
                    safe_text(info.restore.as_deref().unwrap_or("absent"))
                ),
            )
        }
        #[cfg(feature = "s3")]
        Command::Status {
            archive,
            version_id,
        } => {
            let object = gaga_app::s3::S3Uri::parse_object(&archive)?;
            object.validate_restore_target(version_id.as_deref())?;
            let status = cli
                .aws
                .client()?
                .restore_status(&object, version_id.as_deref())?;
            let expiry = status.expiration();
            emit(
                &mut out,
                cli.json,
                json!({
                    "archive": archive, "state":status.state.as_str(), "available":status.state.available(),
                    "size":status.object.size, "storage_class":status.object.storage_class,
                    "version_id":status.object.version_id, "archive_id":status.object.archive_id,
                    "etag":status.object.etag, "expires_at":expiry
                }),
                format_args!("{}", describe_restore(&archive, &status)),
            )
        }
        #[cfg(feature = "s3")]
        Command::Restore {
            archive,
            version_id,
            dry_run,
            tier,
            days,
        } => {
            use gaga_app::s3::{RestoreAction, RestoreOptions, RestoreTier, S3Uri};
            let object = S3Uri::parse_object(&archive)?;
            object.validate_restore_target(version_id.as_deref())?;
            let mut options = RestoreOptions::default();
            if let Some(tier) = tier {
                options.tier = if tier == "standard" {
                    RestoreTier::Standard
                } else {
                    RestoreTier::Bulk
                };
            }
            if let Some(days) = days {
                options.days = days;
            }
            let client = cli.aws.client()?;
            let plan = if dry_run {
                client.plan_restore(&object, version_id.as_deref(), options)?
            } else {
                client.restore(&object, version_id.as_deref(), options, &ctx.cancellation)?
            };
            let (action, message) = match plan.action {
                RestoreAction::WouldRequest => (
                    "would_request",
                    "Would restore the entire archive. Charges may apply.",
                ),
                RestoreAction::Accepted => (
                    "accepted",
                    "S3 accepted the restore request. Check availability with gaga status.",
                ),
                RestoreAction::AlreadyInProgress => {
                    ("already_in_progress", "Restore already in progress.")
                }
                RestoreAction::AlreadyAvailable => {
                    ("already_available", "Archive already available.")
                }
            };
            let meta = &plan.before.object;
            let expiry = plan.before.expiration();
            let parameters = if matches!(
                plan.action,
                RestoreAction::WouldRequest | RestoreAction::Accepted
            ) {
                format!(", tier {}, days {}", options.tier.as_str(), options.days)
            } else {
                String::new()
            };
            emit(
                &mut out,
                cli.json,
                json!({
                    "archive":archive,"dry_run":dry_run,"action":action,"state_before":plan.before.state.as_str(),
                    "size":meta.size,"storage_class":meta.storage_class,"version_id":meta.version_id,
                    "archive_id":meta.archive_id,"etag":meta.etag,"expires_at":expiry,
                    "restore_bytes":plan.restore_bytes(),"tier":options.tier.as_str(),"days":options.days
                }),
                format_args!(
                    "{}{parameters}. {message}",
                    describe_restore(&archive, &plan.before)
                ),
            )
        }
        #[cfg(feature = "s3")]
        Command::Objects {
            prefix,
            indexes_only,
        } => {
            let prefix = prefix.parse()?;
            let token = ctx.cancellation.clone();
            let mut progress = Progress::default();
            cli.aws.client()?.list_objects(&prefix, &token, |object| {
                if indexes_only && !object.key.ends_with(".ggi") {
                    return Ok(());
                }
                if progress.completed_entries >= limits.max_entries {
                    return Err(Error::new(ErrorKind::ResourceLimit, "bound listed objects"));
                }
                let uri = format!("s3://{}/{}", prefix.bucket(), object.key);
                emit(
                    &mut out,
                    cli.json,
                    json!({"uri":uri,"size":object.size,"storage_class":object.storage_class}),
                    format_args!("{}", safe_text(&uri)),
                )?;
                progress.completed_entries += 1;
                ctx.report(progress)
            })
        }
        #[cfg(feature = "s3")]
        Command::RecoverIndex { stage, work_dir } => {
            let stage = gaga_app::s3::S3Uri::parse_object(&stage)?;
            let result = cli.aws.client()?.recover_index(
                &stage,
                gaga_app::s3::RecoveryOptions {
                    work_dir,
                    limits,
                    ..Default::default()
                },
                &mut ctx,
            )?;
            let index = format!("s3://{}/{}", result.index.bucket(), result.index.key());
            let archive = format!("s3://{}/{}", result.archive.bucket(), result.archive.key());
            emit(
                &mut out,
                cli.json,
                json!({"archive":archive,"index":index,"archive_id":result.archive_id,
                   "index_size":result.index_size,"already_published":result.already_published}),
                format_args!(
                    "{} {} and removed the staging object",
                    if result.already_published {
                        "Verified"
                    } else {
                        "Recovered"
                    },
                    safe_text(&index)
                ),
            )
        }
        Command::Jobs => {
            let root = job_root(cli.jobs_dir)?;
            for status in PackJobs::new(&root)?.list()? {
                let phase = status.phase.as_str();
                emit(
                    &mut out,
                    cli.json,
                    json!({"kind":"pack","id":status.id,"phase":phase,"running":status.running,
                    "pause_requested":status.pause_requested,"completed_entries":status.completed_entries,
                    "total_entries":status.total_entries,"durable_bytes":status.durable_bytes}),
                    format_args!(
                        "{}  {}  {}  {}/{} entries, {} bytes",
                        status.id,
                        phase,
                        if status.running { "running" } else { "idle" },
                        status.completed_entries,
                        status.total_entries,
                        status.durable_bytes
                    ),
                )?;
            }
            #[cfg(feature = "s3")]
            for status in gaga_app::s3::UploadJobs::new(root)?.list()? {
                let phase = status.phase.as_str();
                let kind = if status.direct_pack {
                    "s3-pack"
                } else {
                    "upload"
                };
                let estimate = status.archive_bytes_estimated;
                emit(
                    &mut out,
                    cli.json,
                    json!({"kind":kind,"estimated":estimate,"id":status.id,"phase":phase,"running":status.running,"pause_requested":status.pause_requested,
                    "confirmed_bytes":status.confirmed_bytes,"archive_bytes":status.archive_bytes}),
                    format_args!(
                        "{}  {}  {}  {}  {}/{}{} bytes",
                        status.id,
                        kind,
                        phase,
                        if status.running { "running" } else { "idle" },
                        status.confirmed_bytes,
                        if estimate { "≤" } else { "" },
                        status.archive_bytes
                    ),
                )?;
            }
            Ok(())
        }
        Command::Pause { id } => {
            match job_store(cli.jobs_dir, &id)? {
                Store::Pack(store) => store.pause(&id)?,
                #[cfg(feature = "s3")]
                Store::Upload(store) => store.pause(&id)?,
            }
            emit(
                &mut out,
                cli.json,
                json!({"id":id,"request":"pause"}),
                format_args!("Pause requested for {id}"),
            )
        }
        Command::Cancel { id } => {
            let phase = match job_store(cli.jobs_dir, &id)? {
                Store::Pack(store) => {
                    store.cancel(&id)?;
                    store.status(&id)?.phase
                }
                #[cfg(feature = "s3")]
                Store::Upload(store) => {
                    store.cancel(&id, &job_client(&store, &id, &cli.aws)?)?;
                    store.status(&id)?.phase
                }
            }
            .as_str();
            emit(
                &mut out,
                cli.json,
                json!({"id":id,"phase":phase}),
                format_args!("{id} {phase}"),
            )
        }
        Command::Resume { id } => match job_store(cli.jobs_dir, &id)? {
            Store::Pack(store) => resume_pack(&store, &id, &mut out, cli.json, &mut ctx),
            #[cfg(feature = "s3")]
            Store::Upload(store) => resume_upload(
                &store,
                &id,
                &job_client(&store, &id, &cli.aws)?,
                &mut out,
                cli.json,
                &mut ctx,
            ),
        },
        #[cfg(feature = "s3")]
        Command::Upload {
            resumable,
            archive,
            destination,
            transfer,
        } => {
            require_local(&archive, "specify a local archive")?;
            let dest = destination.parse()?;
            if resumable {
                let store = gaga_app::s3::UploadJobs::new(job_root(cli.jobs_dir)?)?;
                let client = cli.aws.client()?;
                let id = store.create_upload(
                    &client,
                    &archive,
                    dest,
                    gaga_app::s3::UploadJobOptions {
                        storage_class: transfer.options().storage_class,
                        part_bytes: None,
                        limits,
                        aws: gaga_app::s3::AwsOptions {
                            profile: cli.aws.profile,
                            region: cli.aws.region,
                        },
                    },
                    &ctx,
                )?;
                return resume_upload(&store, &id, &client, &mut out, cli.json, &mut ctx);
            }
            let job = cli
                .aws
                .client()?
                .upload(archive, dest, transfer.options(), limits, &ctx)?;
            send_transfer(job, transfer.dry_run, &mut out, cli.json, &mut ctx)
        }
        Command::Pack {
            resumable,
            source,
            output,
            index,
            compression,
            max_inventory_bytes,
            #[cfg(feature = "s3")]
            transfer,
        } => {
            let compression = match compression.unwrap_or(Policy::Auto) {
                Policy::Auto => Compression::Auto,
                Policy::Store => Compression::Store,
                Policy::Zstd => Compression::Zstandard,
            };
            #[cfg(feature = "s3")]
            if let Some(uri) = s3_uri(&output) {
                let dest = gaga_app::s3::S3Uri::parse_object(uri)?;
                let mut options = PackOptions::s3(source, dest);
                options.compression = compression;
                options.limits = limits;
                options.max_inventory_bytes = max_inventory_bytes;
                if resumable {
                    let jobs = gaga_app::s3::UploadJobs::new(job_root(cli.jobs_dir)?)?;
                    let client = cli.aws.client()?;
                    let id = jobs.create_pack(
                        &client,
                        &options,
                        transfer.options(),
                        gaga_app::s3::AwsOptions {
                            profile: cli.aws.profile,
                            region: cli.aws.region,
                        },
                        &ctx,
                    )?;
                    return resume_upload(&jobs, &id, &client, &mut out, cli.json, &mut ctx);
                }
                let job = cli.aws.client()?.pack(&options, transfer.options(), &ctx)?;
                return send_transfer(job, transfer.dry_run, &mut out, cli.json, &mut ctx);
            } else if transfer.dry_run
                || transfer.storage_class.is_some()
                || transfer.work_dir.is_some()
            {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "transfer options require an S3 destination",
                ));
            }
            local_output(&output)?;
            let mut options = PackOptions::new(source, output);
            options.create_external_index = index;
            options.max_inventory_bytes = max_inventory_bytes;
            options.limits = limits;
            options.compression = compression;
            if resumable {
                let jobs = PackJobs::new(job_root(cli.jobs_dir)?)?;
                let id = jobs.create_pack(&options, &ctx)?;
                return resume_pack(&jobs, &id, &mut out, cli.json, &mut ctx);
            }
            let result = gaga_app::pack(&options, &mut ctx)?;
            emit(
                &mut out,
                cli.json,
                json!({"entries":result.entries,"archive_size":result.archive_size,"index_size":result.index_size}),
                format_args!(
                    "Packed {} entries into {} bytes",
                    result.entries, result.archive_size
                ),
            )
        }
        Command::Index { archive, output } => {
            if let Some(path) = &output {
                local_output(path)?;
            }
            let remote = (cfg!(feature = "http") && remote_url(&archive).is_some())
                || (cfg!(feature = "s3") && s3_uri(&archive).is_some());
            if remote && output.is_none() {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "specify -o for a remote archive",
                ));
            }
            let options = Archive {
                archive,
                embedded_only: true,
                #[cfg(any(feature = "http", feature = "s3"))]
                index_url: None,
                #[cfg(feature = "s3")]
                version_id: None,
            }
            .options(limits, &cli.aws)?;
            let result = gaga_app::index(&options, output.as_deref(), &mut ctx)?;
            emit(
                &mut out,
                cli.json,
                json!({"path":result.destination.to_string_lossy(),"index_size":result.info.index_size}),
                format_args!(
                    "Wrote {} index bytes to {}",
                    result.info.index_size,
                    result.destination.display()
                ),
            )
        }
        Command::Ls { source, paths } => {
            paths.selection()?.list(
                &source.options(limits, &cli.aws)?,
                &mut ctx,
                |entry| {
                    let directory = entry.kind == EntryKind::Directory;
                    let name = safe_text(&entry.path);
                    emit(
                        &mut out,
                        cli.json,
                        json!({
                            "path":entry.path,"kind":if directory {"directory"} else {"file"},
                            "codec":match entry.codec {gaga_app::Codec::Store=>"store",gaga_app::Codec::Zstandard=>"zstd"},
                            "original_size":entry.original_size,"stored_size":entry.stored_size,
                            "mode":entry.mode,"mtime_ns":entry.mtime_ns.map(|n| n.to_string())
                        }),
                        format_args!("{}{}", name, if directory { "/" } else { "" }),
                    )
                },
            )?;
            Ok(())
        }
        Command::Verify { source } => {
            let result = gaga_app::verify(&source.options(limits, &cli.aws)?, &mut ctx)?;
            emit(
                &mut out,
                cli.json,
                json!({"verified":true,"entries":result.info.entry_count}),
                format_args!("Verified {} entries", result.info.entry_count),
            )
        }
        Command::Extract {
            source,
            paths,
            output,
        } => {
            if let Some(path) = &output {
                local_output(path)?;
            }
            let result = paths.selection()?.extract(
                &source.options(limits, &cli.aws)?,
                &output.unwrap_or_else(|| ".".into()),
                &mut ctx,
            )?;
            emit(
                &mut out,
                cli.json,
                json!({"entries":result.progress.completed_entries,"bytes":result.progress.output_bytes}),
                format_args!(
                    "Extracted {} entries ({} bytes)",
                    result.progress.completed_entries, result.progress.output_bytes
                ),
            )
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::try_parse().unwrap_or_else(|error| {
        // clap normally quotes unexpected arguments, including entire signed URLs.
        if error.use_stderr() && error.to_string().contains("://") {
            eprintln!("gaga: invalid arguments (URL omitted). See gaga --help.");
            std::process::exit(2);
        }
        error.exit()
    });
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("gaga: {error}");
            #[cfg(feature = "s3")]
            if let Some(cause) = gaga_app::s3::AwsError::from_error(&error) {
                use gaga_app::s3::AwsError;
                return ExitCode::from(match cause {
                    AwsError::Credentials => 9,
                    AwsError::ExpiredSession => 10,
                    AwsError::AccessDenied => 11,
                    AwsError::MissingRegion => 12,
                    AwsError::RestoreRequired => 13,
                });
            }
            ExitCode::from(match error.kind() {
                ErrorKind::NotFound => 3,
                ErrorKind::Integrity | ErrorKind::Malformed => 4,
                ErrorKind::Unsupported => 5,
                ErrorKind::ResourceLimit => 6,
                ErrorKind::AlreadyExists => 7,
                ErrorKind::SourceChanged => 8,
                ErrorKind::Cancelled => 130,
                _ => 1,
            })
        }
    }
}
