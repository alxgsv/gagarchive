//! Optional Amazon S3 operations. Creating a client is the only step that
//! resolves AWS configuration. Nothing here runs for local archives.

use crate::app::{Cancel, LimitsArg, Source, compression, limits, token};
use crate::errors::detached;
use crate::reader::check_batch;
use crate::task::{Callback, Feed, Outlet, run, run_read_only};
use crate::types::{self, Object, make};
use gaga_app::s3::{
    self, ArchiveClass, AwsOptions, RecoveryOptions, RestoreAction, RestoreOptions, RestoreTier,
    S3Uri, TransferOptions, UploadJobOptions,
};
use gaga_app::{ArchiveOptions, PackOptions};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use uuid::Uuid;

fn text(uri: &S3Uri) -> String {
    format!("s3://{}/{}", uri.bucket(), uri.key())
}

fn uuid(id: &str) -> PyResult<Uuid> {
    Uuid::parse_str(id).map_err(|e| PyValueError::new_err(e.to_string()))
}

fn uri(py: Python<'_>, uri: &str) -> PyResult<S3Uri> {
    detached(py, || uri.parse())
}

fn object(py: Python<'_>, uri: &str) -> PyResult<S3Uri> {
    detached(py, || S3Uri::parse_object(uri))
}

fn storage_class(name: &str) -> PyResult<ArchiveClass> {
    match name {
        "DEEP_ARCHIVE" => Ok(ArchiveClass::DeepArchive),
        "STANDARD" => Ok(ArchiveClass::Standard),
        _ => Err(PyValueError::new_err(
            "storage_class must be 'DEEP_ARCHIVE' or 'STANDARD'",
        )),
    }
}

fn restore_options(tier: &str, days: i32) -> PyResult<RestoreOptions> {
    let tier = match tier {
        "bulk" => RestoreTier::Bulk,
        "standard" => RestoreTier::Standard,
        _ => {
            return Err(PyValueError::new_err("tier must be 'bulk' or 'standard'"));
        }
    };
    Ok(RestoreOptions { tier, days })
}

fn metadata<'py>(py: Python<'py>, o: &s3::ObjectMetadata) -> Object<'py> {
    make(
        py,
        "ObjectMetadata",
        (
            o.size,
            &o.version_id,
            &o.etag,
            &o.storage_class,
            &o.restore,
            &o.archive_status,
            &o.archive_id,
            &o.index_sha256,
        ),
    )
}

fn restore_status<'py>(py: Python<'py>, s: &s3::RestoreStatus) -> Object<'py> {
    make(
        py,
        "RestoreStatus",
        (
            metadata(py, &s.object)?,
            s.state.as_str(),
            s.state.available(),
            s.expires_at,
        ),
    )
}

fn restore_plan<'py>(py: Python<'py>, plan: &s3::RestorePlan) -> Object<'py> {
    let action = match plan.action {
        RestoreAction::WouldRequest => "would_request",
        RestoreAction::Accepted => "accepted",
        RestoreAction::AlreadyInProgress => "already_in_progress",
        RestoreAction::AlreadyAvailable => "already_available",
    };
    make(
        py,
        "RestorePlan",
        (
            restore_status(py, &plan.before)?,
            plan.options.tier.as_str(),
            plan.options.days,
            action,
            plan.restore_bytes(),
        ),
    )
}

fn upload_job<'py>(py: Python<'py>, job: &s3::JobStatus) -> Object<'py> {
    make(
        py,
        "UploadJobStatus",
        (
            &job.id,
            job.phase.as_str(),
            job.running,
            job.pause_requested,
            job.confirmed_bytes,
            job.archive_bytes,
            job.archive_bytes_estimated,
            job.direct_pack,
            &job.aws.profile,
            &job.aws.region,
        ),
    )
}

/// Each client owns its configuration and credential cache.
#[pyclass(frozen, module = "gagarchive.s3")]
pub struct S3Client {
    client: s3::S3Client,
    aws: AwsOptions,
}

#[pymethods]
impl S3Client {
    #[new]
    #[pyo3(signature = (*, profile=None, region=None))]
    fn new(py: Python<'_>, profile: Option<String>, region: Option<String>) -> PyResult<Self> {
        let aws = AwsOptions { profile, region };
        let options = aws.clone();
        let client = run_read_only(py, None, None, move |_| s3::S3Client::new(options))?;
        Ok(Self { client, aws })
    }

    fn identity<'py>(&self, py: Python<'py>) -> Object<'py> {
        let client = self.client.clone();
        let identity = run_read_only(py, None, None, move |_| client.identity())?;
        make(py, "Identity", (identity.account, identity.arn))
    }

    fn head<'py>(&self, py: Python<'py>, uri: &str) -> Object<'py> {
        let object = object(py, uri)?;
        let client = self.client.clone();
        let result = run_read_only(py, None, None, move |_| client.head(&object))?;
        metadata(py, &result)
    }

    #[pyo3(signature = (prefix, *, batch_size=1000, cancel=None))]
    fn list_objects(
        &self,
        py: Python<'_>,
        prefix: &str,
        batch_size: usize,
        cancel: Cancel<'_>,
    ) -> PyResult<Objects> {
        let size = check_batch(batch_size)?;
        let prefix = uri(py, prefix)?;
        let client = self.client.clone();
        let bucket = prefix.bucket().to_owned();
        let produce = move |outlet: &Outlet<Vec<s3::Object>>, token| {
            let mut batch = Vec::new();
            let result = client.list_objects(&prefix, &token, |object| {
                outlet.check()?;
                batch.push(object);
                if batch.len() == size {
                    outlet.send(std::mem::take(&mut batch))?;
                }
                Ok(())
            });
            if !batch.is_empty() {
                outlet.send(batch)?;
            }
            result
        };
        Ok(Objects {
            feed: Feed::spawn(token(cancel), produce)?.read_only(),
            ready: Vec::new().into_iter(),
            bucket,
        })
    }

    /// Pin one object version, and optionally its detached index.
    #[pyo3(signature = (uri, *, version_id=None, index_uri=None, cancel=None))]
    fn open(
        &self,
        py: Python<'_>,
        uri: &str,
        version_id: Option<String>,
        index_uri: Option<&str>,
        cancel: Cancel<'_>,
    ) -> PyResult<Source> {
        let archive = object(py, uri)?;
        let index = index_uri.map(|uri| object(py, uri)).transpose()?;
        let client = self.client.clone();
        run_read_only(py, token(cancel), None, move |ctx| {
            ctx.cancellation.check()?;
            let archive = client.open_version(&archive, version_id.as_deref())?;
            ctx.cancellation.check()?;
            let index = index.map(|index| client.open(&index)).transpose()?;
            Ok(Source(ArchiveOptions::s3(archive, index)))
        })
    }

    /// Scan the input and reserve scratch space. Only execute() contacts S3.
    #[pyo3(signature = (source, destination, *, compression="auto", storage_class="DEEP_ARCHIVE", part_bytes=None, work_dir=None, max_inventory_bytes=None, limits=None, cancel=None))]
    #[allow(clippy::too_many_arguments)]
    fn pack(
        &self,
        py: Python<'_>,
        source: PathBuf,
        destination: &str,
        compression: &str,
        storage_class: &str,
        part_bytes: Option<u64>,
        work_dir: Option<PathBuf>,
        max_inventory_bytes: Option<u64>,
        limits: LimitsArg<'_>,
        cancel: Cancel<'_>,
    ) -> PyResult<Transfer> {
        let options = PackOptions {
            compression: self::compression(compression)?,
            max_inventory_bytes,
            limits: self::limits(limits),
            ..PackOptions::s3(source, object(py, destination)?)
        };
        let settings = TransferOptions {
            storage_class: self::storage_class(storage_class)?,
            part_bytes,
            work_dir,
        };
        run(py, token(cancel), None, |ctx| {
            self.client.pack(&options, settings, ctx)
        })
        .map(Transfer::new)
    }

    /// Check a local archive. Only execute() contacts S3.
    #[pyo3(signature = (archive, destination, *, storage_class="DEEP_ARCHIVE", part_bytes=None, work_dir=None, limits=None, cancel=None))]
    #[allow(clippy::too_many_arguments)]
    fn upload(
        &self,
        py: Python<'_>,
        archive: PathBuf,
        destination: &str,
        storage_class: &str,
        part_bytes: Option<u64>,
        work_dir: Option<PathBuf>,
        limits: LimitsArg<'_>,
        cancel: Cancel<'_>,
    ) -> PyResult<Transfer> {
        let destination = uri(py, destination)?;
        let settings = TransferOptions {
            storage_class: self::storage_class(storage_class)?,
            part_bytes,
            work_dir,
        };
        let limits = self::limits(limits);
        run(py, token(cancel), None, |ctx| {
            self.client
                .upload(&archive, destination, settings, limits, ctx)
        })
        .map(Transfer::new)
    }

    #[pyo3(signature = (uri, *, version_id=None))]
    fn restore_status<'py>(
        &self,
        py: Python<'py>,
        uri: &str,
        version_id: Option<String>,
    ) -> Object<'py> {
        let archive = object(py, uri)?;
        let client = self.client.clone();
        let status = run_read_only(py, None, None, move |_| {
            client.restore_status(&archive, version_id.as_deref())
        })?;
        restore_status(py, &status)
    }

    #[pyo3(signature = (uri, *, version_id=None, tier="bulk", days=1))]
    fn plan_restore<'py>(
        &self,
        py: Python<'py>,
        uri: &str,
        version_id: Option<String>,
        tier: &str,
        days: i32,
    ) -> Object<'py> {
        let archive = object(py, uri)?;
        let options = restore_options(tier, days)?;
        let client = self.client.clone();
        let plan = run_read_only(py, None, None, move |_| {
            client.plan_restore(&archive, version_id.as_deref(), options)
        })?;
        restore_plan(py, &plan)
    }

    /// Request a temporary copy. This can incur AWS charges.
    #[pyo3(signature = (uri, *, version_id=None, tier="bulk", days=1, cancel=None))]
    fn restore<'py>(
        &self,
        py: Python<'py>,
        uri: &str,
        version_id: Option<&str>,
        tier: &str,
        days: i32,
        cancel: Cancel<'_>,
    ) -> Object<'py> {
        let archive = object(py, uri)?;
        let options = restore_options(tier, days)?;
        let plan = run(py, token(cancel), None, |ctx| {
            self.client
                .restore(&archive, version_id, options, &ctx.cancellation)
        })?;
        restore_plan(py, &plan)
    }

    #[pyo3(signature = (stage_uri, *, part_bytes=None, work_dir=None, limits=None, progress=None, cancel=None))]
    #[allow(clippy::too_many_arguments)]
    fn recover_index<'py>(
        &self,
        py: Python<'py>,
        stage_uri: &str,
        part_bytes: Option<u64>,
        work_dir: Option<PathBuf>,
        limits: LimitsArg<'_>,
        progress: Option<Callback>,
        cancel: Cancel<'_>,
    ) -> Object<'py> {
        let stage = object(py, stage_uri)?;
        let options = RecoveryOptions {
            work_dir,
            part_bytes,
            limits: self::limits(limits),
        };
        let report = run(py, token(cancel), progress, |ctx| {
            self.client.recover_index(&stage, options, ctx)
        })?;
        make(
            py,
            "RecoveryReport",
            (
                text(&report.archive),
                text(&report.index),
                uuid(&report.archive_id)?,
                report.index_size,
                report.already_published,
            ),
        )
    }
}

/// Objects under a prefix, fetched one S3 page at a time.
#[pyclass(module = "gagarchive.s3")]
pub struct Objects {
    feed: Feed<Vec<s3::Object>>,
    ready: std::vec::IntoIter<s3::Object>,
    bucket: String,
}

#[pymethods]
impl Objects {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }
    fn __next__<'py>(&mut self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        if self.ready.len() == 0 {
            self.ready = self.feed.next(py)?.unwrap_or_default().into_iter();
        }
        let Some(object) = self.ready.next() else {
            return Ok(None);
        };
        let uri = format!("s3://{}/{}", self.bucket, object.key);
        make(
            py,
            "S3Object",
            (uri, object.key, object.size, object.storage_class),
        )
        .map(Some)
    }
    fn close(&mut self, py: Python<'_>) {
        self.feed.close(py);
        self.ready = Vec::new().into_iter();
    }
    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }
    #[pyo3(signature = (*_args))]
    fn __exit__(&mut self, py: Python<'_>, _args: &Bound<'_, PyAny>) {
        self.close(py);
    }
}

/// A single-use plan with private scratch files.
#[pyclass(frozen, module = "gagarchive.s3")]
pub struct Transfer(Mutex<Option<s3::Transfer>>);

impl Transfer {
    fn new(transfer: s3::Transfer) -> Self {
        Self(Mutex::new(Some(transfer)))
    }
    fn take(&self) -> Option<s3::Transfer> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

fn used() -> PyErr {
    PyValueError::new_err("transfer has already been executed or closed")
}

#[pymethods]
impl Transfer {
    #[getter]
    fn plan<'py>(&self, py: Python<'py>) -> Object<'py> {
        let transfer = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let plan = transfer.as_ref().ok_or_else(used)?.plan();
        let args = (
            text(&plan.archive),
            text(&plan.index),
            text(&plan.stage),
            uuid(&plan.archive_id)?,
            plan.storage_class.as_str(),
            plan.max_archive_bytes,
            plan.max_index_bytes,
            plan.part_bytes,
            plan.scratch_bytes,
            plan.job_dir.clone(),
        );
        // Building the result runs Python code, which could use this handle.
        drop(transfer);
        make(py, "TransferPlan", args)
    }

    #[pyo3(signature = (*, progress=None, cancel=None))]
    fn execute<'py>(
        &self,
        py: Python<'py>,
        progress: Option<Callback>,
        cancel: Cancel<'_>,
    ) -> Object<'py> {
        let transfer = self.take().ok_or_else(used)?;
        let report = run(py, token(cancel), progress, |ctx| transfer.execute(ctx))?;
        make(
            py,
            "TransferReport",
            (
                types::pack(py, &report.archive)?,
                report.index_sha256,
                report.parts.len(),
                report.spool.peak_bytes,
            ),
        )
    }

    fn close(&self, py: Python<'_>) {
        let transfer = self.take();
        py.detach(|| drop(transfer));
    }
    fn __enter__(slf: PyRef<'_, Self>) -> PyResult<PyRef<'_, Self>> {
        if slf
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none()
        {
            return Err(used());
        }
        Ok(slf)
    }
    #[pyo3(signature = (*_args))]
    fn __exit__(&self, py: Python<'_>, _args: &Bound<'_, PyAny>) {
        self.close(py);
    }
}

/// A store of durable uploads and direct packing jobs.
#[pyclass(frozen, module = "gagarchive.s3")]
pub struct UploadJobs(s3::UploadJobs);

/// A handle that owns no worker. Dropping it leaves the job resumable.
#[pyclass(frozen, module = "gagarchive.s3")]
pub struct UploadJob {
    store: s3::UploadJobs,
    #[pyo3(get)]
    id: String,
}

impl UploadJobs {
    fn job(&self, id: String) -> UploadJob {
        UploadJob {
            store: self.0.clone(),
            id,
        }
    }
}

#[pymethods]
impl UploadJobs {
    #[new]
    fn new(py: Python<'_>, root: PathBuf) -> PyResult<Self> {
        detached(py, || s3::UploadJobs::new(root)).map(Self)
    }

    #[pyo3(signature = (client, source, destination, *, compression="auto", storage_class="DEEP_ARCHIVE", part_bytes=None, max_inventory_bytes=None, limits=None, cancel=None))]
    #[allow(clippy::too_many_arguments)]
    fn create_pack(
        &self,
        py: Python<'_>,
        client: &S3Client,
        source: PathBuf,
        destination: &str,
        compression: &str,
        storage_class: &str,
        part_bytes: Option<u64>,
        max_inventory_bytes: Option<u64>,
        limits: LimitsArg<'_>,
        cancel: Cancel<'_>,
    ) -> PyResult<UploadJob> {
        let options = PackOptions {
            compression: self::compression(compression)?,
            max_inventory_bytes,
            limits: self::limits(limits),
            ..PackOptions::s3(source, object(py, destination)?)
        };
        let transfer = TransferOptions {
            storage_class: self::storage_class(storage_class)?,
            part_bytes,
            work_dir: None,
        };
        run(py, token(cancel), None, |ctx| {
            self.0
                .create_pack(&client.client, &options, transfer, client.aws.clone(), ctx)
        })
        .map(|id| self.job(id))
    }

    #[pyo3(signature = (client, archive, destination, *, storage_class="DEEP_ARCHIVE", part_bytes=None, limits=None, cancel=None))]
    #[allow(clippy::too_many_arguments)]
    fn create_upload(
        &self,
        py: Python<'_>,
        client: &S3Client,
        archive: PathBuf,
        destination: &str,
        storage_class: &str,
        part_bytes: Option<u64>,
        limits: LimitsArg<'_>,
        cancel: Cancel<'_>,
    ) -> PyResult<UploadJob> {
        let destination = uri(py, destination)?;
        let options = UploadJobOptions {
            storage_class: self::storage_class(storage_class)?,
            part_bytes,
            limits: self::limits(limits),
            aws: client.aws.clone(),
        };
        run(py, token(cancel), None, |ctx| {
            self.0
                .create_upload(&client.client, archive, destination, options, ctx)
        })
        .map(|id| self.job(id))
    }

    /// Reopen a job by ID, including one created by another process.
    fn open(&self, py: Python<'_>, id: String) -> PyResult<UploadJob> {
        detached(py, || self.0.status(&id))?;
        Ok(self.job(id))
    }

    fn list<'py>(&self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyAny>>> {
        let jobs = detached(py, || self.0.list())?;
        jobs.iter().map(|job| upload_job(py, job)).collect()
    }
}

#[pymethods]
impl UploadJob {
    fn status<'py>(&self, py: Python<'py>) -> Object<'py> {
        upload_job(py, &detached(py, || self.store.status(&self.id))?)
    }
    fn pause(&self, py: Python<'_>) -> PyResult<()> {
        detached(py, || self.store.pause(&self.id))
    }
    #[pyo3(signature = (client, *, progress=None, cancel=None))]
    fn resume<'py>(
        &self,
        py: Python<'py>,
        client: &S3Client,
        progress: Option<Callback>,
        cancel: Cancel<'_>,
    ) -> Object<'py> {
        let report = run(py, token(cancel), progress, |ctx| {
            self.store.resume(&self.id, &client.client, ctx)
        })?;
        make(
            py,
            "ResumeReport",
            (
                report.sent_bytes,
                report.reused_bytes,
                report.source_bytes_read,
            ),
        )
    }
    fn cancel(&self, py: Python<'_>, client: &S3Client) -> PyResult<()> {
        run(py, None, None, |_| {
            self.store.cancel(&self.id, &client.client)
        })
    }
}
