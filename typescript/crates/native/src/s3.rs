//! Optional Amazon S3 operations. Creating a client is the only step that
//! resolves AWS configuration. Nothing here runs for local archives.

use crate::app::{PackReport, PackSettings, Source, batches, limits};
use crate::errors::raise;
use crate::reader::Limits;
use crate::session::{Feed, Outlet, Session, work};
use crate::types::optional;
use gaga_app::s3::{
    self, ArchiveClass, AwsOptions, RecoveryOptions, RestoreAction, RestoreOptions, RestoreTier,
    S3Uri, TransferOptions, UploadJobOptions,
};
use gaga_app::{ArchiveOptions, OperationContext, PackOptions, Result};
use napi::Env;
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::UNIX_EPOCH;

fn text(uri: &S3Uri) -> String {
    format!("s3://{}/{}", uri.bucket(), uri.key())
}

fn uri(uri: &str) -> napi::Result<S3Uri> {
    uri.parse().map_err(raise)
}

fn object(uri: &str) -> napi::Result<S3Uri> {
    S3Uri::parse_object(uri).map_err(raise)
}

/// The TypeScript side accepts only these two names.
fn storage_class(name: &str) -> ArchiveClass {
    match name {
        "STANDARD" => ArchiveClass::Standard,
        _ => ArchiveClass::DeepArchive,
    }
}

fn restore_options(tier: &str, days: i32) -> RestoreOptions {
    let tier = match tier {
        "standard" => RestoreTier::Standard,
        _ => RestoreTier::Bulk,
    };
    RestoreOptions { tier, days }
}

/// How to store the objects of one transfer or job.
#[napi(object)]
pub struct TransferSettings {
    #[napi(ts_type = "'DEEP_ARCHIVE' | 'STANDARD'")]
    pub storage_class: String,
    pub part_bytes: Option<BigInt>,
    pub work_dir: Option<String>,
}

impl TransferSettings {
    fn options(self) -> napi::Result<TransferOptions> {
        Ok(TransferOptions {
            storage_class: storage_class(&self.storage_class),
            part_bytes: optional(self.part_bytes)?,
            work_dir: self.work_dir.map(PathBuf::from),
        })
    }
}

#[napi(object, object_from_js = false)]
pub struct Identity {
    pub account: String,
    pub arn: String,
}

#[napi(object, object_from_js = false, use_nullable = true)]
pub struct ObjectMetadata {
    pub size: u64,
    pub version_id: Option<String>,
    pub etag: Option<String>,
    pub storage_class: String,
    pub restore: Option<String>,
    pub archive_status: Option<String>,
    pub archive_id: Option<String>,
    pub index_sha256: Option<String>,
}

impl From<s3::ObjectMetadata> for ObjectMetadata {
    fn from(object: s3::ObjectMetadata) -> Self {
        Self {
            size: object.size,
            version_id: object.version_id,
            etag: object.etag,
            storage_class: object.storage_class,
            restore: object.restore,
            archive_status: object.archive_status,
            archive_id: object.archive_id,
            index_sha256: object.index_sha256,
        }
    }
}

#[napi(object, object_from_js = false)]
pub struct S3Object {
    pub uri: String,
    pub key: String,
    pub size: u64,
    pub storage_class: String,
}

#[napi(object, object_from_js = false, use_nullable = true)]
pub struct RestoreStatus {
    pub object: ObjectMetadata,
    pub state: &'static str,
    pub available: bool,
    /// Milliseconds since the Unix epoch, as in Date.
    pub expires_at: Option<f64>,
}

impl From<s3::RestoreStatus> for RestoreStatus {
    fn from(status: s3::RestoreStatus) -> Self {
        Self {
            state: status.state.as_str(),
            available: status.state.available(),
            expires_at: status
                .expires_at
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|time| time.as_millis() as f64),
            object: status.object.into(),
        }
    }
}

#[napi(object, object_from_js = false)]
pub struct RestorePlan {
    pub before: RestoreStatus,
    pub tier: &'static str,
    pub days: i32,
    pub action: &'static str,
    pub restore_bytes: u64,
}

impl From<s3::RestorePlan> for RestorePlan {
    fn from(plan: s3::RestorePlan) -> Self {
        Self {
            restore_bytes: plan.restore_bytes(),
            tier: plan.options.tier.as_str(),
            days: plan.options.days,
            action: match plan.action {
                RestoreAction::WouldRequest => "would_request",
                RestoreAction::Accepted => "accepted",
                RestoreAction::AlreadyInProgress => "already_in_progress",
                RestoreAction::AlreadyAvailable => "already_available",
            },
            before: plan.before.into(),
        }
    }
}

/// Each client owns its configuration and credential cache.
#[napi]
pub struct S3Client {
    client: s3::S3Client,
    aws: AwsOptions,
}

#[napi]
pub fn open_s3_client<'env>(
    env: &'env Env,
    session: &Session,
    profile: Option<String>,
    region: Option<String>,
) -> napi::Result<PromiseRaw<'env, S3Client>> {
    let aws = AwsOptions { profile, region };
    let open = move |_: &mut OperationContext<'_>| {
        let client = s3::S3Client::new(aws.clone())?;
        Ok(S3Client { client, aws })
    };
    work(env, session, open, |client| client)
}

#[napi]
impl S3Client {
    #[napi]
    pub fn identity<'env>(
        &self,
        env: &'env Env,
        session: &Session,
    ) -> napi::Result<PromiseRaw<'env, Identity>> {
        let client = self.client.clone();
        work(
            env,
            session,
            move |_| client.identity(),
            |identity| Identity {
                account: identity.account,
                arn: identity.arn,
            },
        )
    }

    #[napi]
    pub fn head<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        uri: String,
    ) -> napi::Result<PromiseRaw<'env, ObjectMetadata>> {
        let (client, object) = (self.client.clone(), object(&uri)?);
        work(
            env,
            session,
            move |_| client.head(&object),
            ObjectMetadata::from,
        )
    }

    #[napi]
    pub fn list_objects(
        &self,
        session: &Session,
        prefix: String,
        size: u32,
    ) -> napi::Result<Objects> {
        let (client, prefix) = (self.client.clone(), uri(&prefix)?);
        let token = session.token.clone();
        let bucket = prefix.bucket().to_owned();
        let convert = move |object: s3::Object| S3Object {
            uri: format!("s3://{bucket}/{}", object.key),
            key: object.key,
            size: object.size,
            storage_class: object.storage_class,
        };
        let produce = move |outlet: &Outlet<Vec<S3Object>>| {
            token.check()?;
            let add = |batch: &mut Vec<_>, object| batch.push(convert(object));
            batches(
                outlet,
                size,
                |batch| batch,
                add,
                |add| client.list_objects(&prefix, &token, add),
            )
        };
        Feed::spawn(produce).map(Objects)
    }

    /// Pin one object version, and optionally its detached index.
    #[napi]
    pub fn open<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        uri: String,
        version_id: Option<String>,
        index_uri: Option<String>,
    ) -> napi::Result<PromiseRaw<'env, Source>> {
        let (client, archive) = (self.client.clone(), object(&uri)?);
        let index = index_uri.as_deref().map(object).transpose()?;
        let open = move |ctx: &mut OperationContext<'_>| {
            let archive = client.open_version(&archive, version_id.as_deref())?;
            ctx.cancellation.check()?;
            let index = index.map(|index| client.open(&index)).transpose()?;
            Ok(ArchiveOptions::s3(archive, index))
        };
        work(env, session, open, Source)
    }

    /// Scan the input and reserve scratch space. Only execute contacts S3.
    #[napi]
    pub fn pack<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        source: String,
        destination: String,
        settings: PackSettings,
        transfer: TransferSettings,
    ) -> napi::Result<PromiseRaw<'env, Transfer>> {
        let client = self.client.clone();
        let options = settings.options(PackOptions::s3(source, object(&destination)?))?;
        let transfer = transfer.options()?;
        let pack = move |ctx: &mut OperationContext<'_>| client.pack(&options, transfer, ctx);
        work(env, session, pack, Transfer::new)
    }

    /// Check a local archive. Only execute contacts S3.
    #[napi]
    pub fn upload<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        archive: String,
        destination: String,
        transfer: TransferSettings,
        limits: Limits,
    ) -> napi::Result<PromiseRaw<'env, Transfer>> {
        let client = self.client.clone();
        let destination = uri(&destination)?;
        let (transfer, limits) = (transfer.options()?, self::limits(&limits)?);
        let upload = move |ctx: &mut OperationContext<'_>| {
            client.upload(&archive, destination, transfer, limits, ctx)
        };
        work(env, session, upload, Transfer::new)
    }

    #[napi]
    pub fn restore_status<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        uri: String,
        version_id: Option<String>,
    ) -> napi::Result<PromiseRaw<'env, RestoreStatus>> {
        let (client, archive) = (self.client.clone(), object(&uri)?);
        let status = move |_: &mut OperationContext<'_>| {
            client.restore_status(&archive, version_id.as_deref())
        };
        work(env, session, status, RestoreStatus::from)
    }

    /// With submit, request a temporary copy. This can incur AWS charges.
    #[napi]
    #[allow(clippy::too_many_arguments)]
    pub fn restore<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        uri: String,
        version_id: Option<String>,
        #[napi(ts_arg_type = "'bulk' | 'standard'")] tier: String,
        days: i32,
        submit: bool,
    ) -> napi::Result<PromiseRaw<'env, RestorePlan>> {
        let (client, archive) = (self.client.clone(), object(&uri)?);
        let options = restore_options(&tier, days);
        let restore = move |ctx: &mut OperationContext<'_>| {
            let version = version_id.as_deref();
            match submit {
                true => client.restore(&archive, version, options, &ctx.cancellation),
                false => client.plan_restore(&archive, version, options),
            }
        };
        work(env, session, restore, RestorePlan::from)
    }

    #[napi]
    pub fn recover_index<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        stage_uri: String,
        part_bytes: Option<BigInt>,
        work_dir: Option<String>,
        limits: Limits,
    ) -> napi::Result<PromiseRaw<'env, RecoveryReport>> {
        let (client, stage) = (self.client.clone(), object(&stage_uri)?);
        let options = RecoveryOptions {
            work_dir: work_dir.map(PathBuf::from),
            part_bytes: optional(part_bytes)?,
            limits: self::limits(&limits)?,
        };
        let recover =
            move |ctx: &mut OperationContext<'_>| client.recover_index(&stage, options, ctx);
        work(env, session, recover, |report| RecoveryReport {
            archive: text(&report.archive),
            index: text(&report.index),
            archive_id: report.archive_id,
            index_size: report.index_size,
            already_published: report.already_published,
        })
    }
}

#[napi(object, object_from_js = false)]
pub struct RecoveryReport {
    pub archive: String,
    pub index: String,
    pub archive_id: String,
    pub index_size: u64,
    pub already_published: bool,
}

/// Objects under a prefix, fetched one S3 page at a time.
#[napi]
pub struct Objects(Feed<Vec<S3Object>>);

#[napi]
impl Objects {
    #[napi]
    pub fn next<'env>(
        &self,
        env: &'env Env,
    ) -> napi::Result<PromiseRaw<'env, Option<Vec<S3Object>>>> {
        self.0.next(env)
    }
    #[napi]
    pub fn close(&self) {
        self.0.close();
    }
}

#[napi(object, object_from_js = false)]
pub struct TransferPlan {
    pub archive: String,
    pub index: String,
    pub stage: String,
    pub archive_id: String,
    pub storage_class: &'static str,
    pub max_archive_bytes: u64,
    pub max_index_bytes: u64,
    pub part_bytes: u64,
    pub scratch_bytes: u64,
    pub job_dir: String,
}

#[napi(object, object_from_js = false)]
pub struct TransferReport {
    pub archive: PackReport,
    pub index_sha256: String,
    pub parts: u32,
    pub peak_spool_bytes: u64,
}

/// A single-use plan with private scratch files.
#[napi]
pub struct Transfer(Mutex<Option<s3::Transfer>>);

impl Transfer {
    fn new(transfer: s3::Transfer) -> Self {
        Self(Mutex::new(Some(transfer)))
    }
    fn take(&self) -> Option<s3::Transfer> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

#[napi]
impl Transfer {
    /// Nothing once the transfer has been executed or closed.
    #[napi]
    pub fn plan(&self) -> Option<TransferPlan> {
        let transfer = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let plan = transfer.as_ref()?.plan();
        Some(TransferPlan {
            archive: text(&plan.archive),
            index: text(&plan.index),
            stage: text(&plan.stage),
            archive_id: plan.archive_id.clone(),
            storage_class: plan.storage_class.as_str(),
            max_archive_bytes: plan.max_archive_bytes,
            max_index_bytes: plan.max_index_bytes,
            part_bytes: plan.part_bytes,
            scratch_bytes: plan.scratch_bytes,
            job_dir: plan.job_dir.to_string_lossy().into_owned(),
        })
    }

    #[napi]
    pub fn execute<'env>(
        &self,
        env: &'env Env,
        session: &Session,
    ) -> napi::Result<PromiseRaw<'env, Option<TransferReport>>> {
        let transfer = self.take();
        let execute = move |ctx: &mut OperationContext<'_>| {
            transfer.map(|transfer| transfer.execute(ctx)).transpose()
        };
        work(env, session, execute, |report| {
            report.map(|report| TransferReport {
                archive: report.archive.into(),
                index_sha256: report.index_sha256,
                parts: report.parts.len() as u32,
                peak_spool_bytes: report.spool.peak_bytes,
            })
        })
    }

    /// Delete the scratch files of a transfer that was not executed.
    #[napi]
    pub fn close<'env>(
        &self,
        env: &'env Env,
        session: &Session,
    ) -> napi::Result<PromiseRaw<'env, ()>> {
        let transfer = self.take();
        let close = |_: &mut OperationContext<'_>| {
            drop(transfer);
            Ok(())
        };
        work(env, session, close, |()| ())
    }
}

#[napi(object, object_from_js = false, use_nullable = true)]
pub struct UploadJobStatus {
    pub id: String,
    pub phase: &'static str,
    pub running: bool,
    pub pause_requested: bool,
    pub confirmed_bytes: u64,
    pub archive_bytes: u64,
    pub archive_bytes_estimated: bool,
    pub direct_pack: bool,
    pub profile: Option<String>,
    pub region: Option<String>,
}

impl From<s3::JobStatus> for UploadJobStatus {
    fn from(job: s3::JobStatus) -> Self {
        Self {
            id: job.id,
            phase: job.phase.as_str(),
            running: job.running,
            pause_requested: job.pause_requested,
            confirmed_bytes: job.confirmed_bytes,
            archive_bytes: job.archive_bytes,
            archive_bytes_estimated: job.archive_bytes_estimated,
            direct_pack: job.direct_pack,
            profile: job.aws.profile,
            region: job.aws.region,
        }
    }
}

#[napi(object, object_from_js = false)]
pub struct ResumeReport {
    pub sent_bytes: u64,
    pub reused_bytes: u64,
    pub source_bytes_read: u64,
}

/// A store of durable uploads and direct packing jobs.
#[napi]
pub struct UploadJobs(s3::UploadJobs);

#[napi]
pub fn open_upload_jobs<'env>(
    env: &'env Env,
    session: &Session,
    root: String,
) -> napi::Result<PromiseRaw<'env, UploadJobs>> {
    work(env, session, |_| s3::UploadJobs::new(root), UploadJobs)
}

#[napi]
impl UploadJobs {
    #[napi]
    #[allow(clippy::too_many_arguments)]
    pub fn create_pack<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        client: &S3Client,
        source: String,
        destination: String,
        settings: PackSettings,
        transfer: TransferSettings,
    ) -> napi::Result<PromiseRaw<'env, String>> {
        let (store, aws) = (self.0.clone(), client.aws.clone());
        let client = client.client.clone();
        let options = settings.options(PackOptions::s3(source, object(&destination)?))?;
        let transfer = transfer.options()?;
        let create = move |ctx: &mut OperationContext<'_>| {
            store.create_pack(&client, &options, transfer, aws, ctx)
        };
        work(env, session, create, |id| id)
    }

    #[napi]
    #[allow(clippy::too_many_arguments)]
    pub fn create_upload<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        client: &S3Client,
        archive: String,
        destination: String,
        transfer: TransferSettings,
        limits: Limits,
    ) -> napi::Result<PromiseRaw<'env, String>> {
        let store = self.0.clone();
        let options = UploadJobOptions {
            storage_class: storage_class(&transfer.storage_class),
            part_bytes: optional(transfer.part_bytes)?,
            limits: self::limits(&limits)?,
            aws: client.aws.clone(),
        };
        let (client, destination) = (client.client.clone(), uri(&destination)?);
        let create = move |ctx: &mut OperationContext<'_>| {
            store.create_upload(&client, archive, destination, options, ctx)
        };
        work(env, session, create, |id| id)
    }

    #[napi]
    pub fn list<'env>(
        &self,
        env: &'env Env,
        session: &Session,
    ) -> napi::Result<PromiseRaw<'env, Vec<UploadJobStatus>>> {
        let store = self.0.clone();
        let jobs = |jobs: Vec<_>| jobs.into_iter().map(UploadJobStatus::from).collect();
        work(env, session, move |_| store.list(), jobs)
    }

    #[napi]
    pub fn status<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        id: String,
    ) -> napi::Result<PromiseRaw<'env, UploadJobStatus>> {
        let store = self.0.clone();
        work(
            env,
            session,
            move |_| store.status(&id),
            UploadJobStatus::from,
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
        client: &S3Client,
    ) -> napi::Result<PromiseRaw<'env, ResumeReport>> {
        let (store, client) = (self.0.clone(), client.client.clone());
        let resume = move |ctx: &mut OperationContext<'_>| store.resume(&id, &client, ctx);
        work(env, session, resume, |report| ResumeReport {
            sent_bytes: report.sent_bytes,
            reused_bytes: report.reused_bytes,
            source_bytes_read: report.source_bytes_read,
        })
    }

    #[napi]
    pub fn cancel<'env>(
        &self,
        env: &'env Env,
        session: &Session,
        id: String,
        client: &S3Client,
    ) -> napi::Result<PromiseRaw<'env, ()>> {
        let (store, client) = (self.0.clone(), client.client.clone());
        let cancel =
            move |_: &mut OperationContext<'_>| -> Result<()> { store.cancel(&id, &client) };
        work(env, session, cancel, |()| ())
    }
}
