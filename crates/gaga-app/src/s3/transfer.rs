use super::multipart::{self, Multipart, PartReceipt, Published, SpoolUsage};
use super::{S3Client, S3Uri};
use crate::local::{io_error, limit, open_input, os_error};
use crate::pack::PreparedPack;
use crate::{
    CancellationToken, Error, ErrorKind, Limits, OperationContext, PackOptions, PackReport,
    Progress, Result,
};
use aws_sdk_s3::types::StorageClass;
use base64::prelude::*;
use gaga_core::{FileSource, Reader, WriteOptions, new_archive_id};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{File, Metadata, Permissions};
use std::io::{Read, Seek, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArchiveClass {
    #[default]
    DeepArchive,
    Standard,
}
impl ArchiveClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DeepArchive => "DEEP_ARCHIVE",
            Self::Standard => "STANDARD",
        }
    }
}

#[derive(Default, Clone, Debug)]
pub struct TransferOptions {
    pub storage_class: ArchiveClass,
    /// An existing directory for private inventory, index and part files.
    pub work_dir: Option<PathBuf>,
    /// None chooses at least 256 MiB and grows to fit the part limit.
    pub part_bytes: Option<u64>,
}

pub struct TransferPlan {
    pub archive: S3Uri,
    pub index: S3Uri,
    pub stage: S3Uri,
    pub archive_id: String,
    pub storage_class: ArchiveClass,
    pub max_archive_bytes: u64,
    pub max_index_bytes: u64,
    pub part_bytes: u64,
    /// Estimated additional working space after inventory creation.
    pub scratch_bytes: u64,
    pub job_dir: PathBuf,
}
pub struct TransferReport {
    pub archive: PackReport,
    pub parts: Vec<PartReceipt>,
    pub spool: SpoolUsage,
    pub index_sha256: String,
}

/// Planning reads local input and creates private scratch files. Only
/// execute() sends S3 requests. Dropping an unused handle removes the job.
#[must_use]
pub struct Transfer {
    client: S3Client,
    plan: TransferPlan,
    job: TempDir,
    source: Input,
}
enum Input {
    Pack(Box<PreparedPack>, [u8; 16]),
    Upload(Box<Existing>),
}

/// Identity of the open file and embedded index used for an upload estimate.
/// Compare against a fresh plan before accepting a previously reviewed upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadSource {
    identity: String,
    archive_id: [u8; 16],
    root_digest: [u8; 32],
}

impl UploadSource {
    pub fn matches_listing(&self, listing: &crate::ReadReport) -> bool {
        self.archive_id == listing.info.archive_id && self.root_digest == listing.root_digest
    }
}

struct Existing {
    file: File,
    root_digest: [u8; 32],
    state: Metadata,
    report: PackReport,
    limits: Limits,
}

pub(super) fn uuid(id: [u8; 16]) -> String {
    let s = hex::encode(id);
    format!(
        "{}-{}-{}-{}-{}",
        &s[..8],
        &s[8..12],
        &s[12..16],
        &s[16..20],
        &s[20..]
    )
}
pub(super) fn workspace(prefix: &str, base: Option<&Path>) -> Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    builder
        .prefix(prefix)
        .rand_bytes(20)
        .permissions(Permissions::from_mode(0o700));
    match base {
        Some(path) => builder.tempdir_in(path),
        None => builder.tempdir(),
    }
    .map_err(io_error("create S3 workspace"))
}
fn unsupported() -> Error {
    Error::new(
        ErrorKind::Unsupported,
        "expected an S3 destination ending in .gga",
    )
}

impl PackOptions<S3Uri> {
    /// S3 packing always publishes a sibling index.
    pub fn s3(source: impl Into<PathBuf>, destination: S3Uri) -> Self {
        Self {
            source: source.into(),
            destination,
            compression: crate::Compression::Auto,
            create_external_index: true,
            limits: Limits::default(),
            max_inventory_bytes: None,
        }
    }
}

fn validate_destination(dest: &S3Uri, settings: &TransferOptions) -> Result<()> {
    if !dest.key.ends_with(".gga") {
        return Err(unsupported());
    }
    // The part count also depends on the inventory and is checked later.
    multipart::part_size(0, settings.part_bytes)?;
    Ok(())
}

impl S3Client {
    /// Prepare a direct pack with a fixed local inventory and archive UUID.
    pub fn pack(
        &self,
        options: &PackOptions<S3Uri>,
        settings: TransferOptions,
        ctx: &OperationContext<'_>,
    ) -> Result<Transfer> {
        ctx.cancellation.check()?;
        if !options.create_external_index {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "S3 packing requires a sibling index",
            ));
        }
        validate_destination(&options.destination, &settings)?;
        let job = workspace(".gaga-upload-", settings.work_dir.as_deref())?;
        let prepared = PreparedPack::new(options, job.path(), ctx)?;
        self.prepare(
            options.destination.clone(),
            settings,
            job,
            Input::Pack(Box::new(prepared), new_archive_id()?),
        )
    }

    /// Prepare an existing archive for upload. A bucket or trailing slash
    /// preserves the source filename. Only the embedded index is used.
    pub fn upload(
        &self,
        path: impl AsRef<Path>,
        mut dest: S3Uri,
        settings: TransferOptions,
        limits: Limits,
        ctx: &OperationContext<'_>,
    ) -> Result<Transfer> {
        ctx.cancellation.check()?;
        let path = path.as_ref();
        if dest.key.is_empty() || dest.key.ends_with('/') {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(unsupported)?;
            dest = format!("s3://{}/{}{name}", dest.bucket, dest.key).parse()?;
        }
        validate_destination(&dest, &settings)?;
        let file = open_input(path)?;
        let state = file.metadata().map_err(io_error("stat local archive"))?;
        if !state.is_file() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "upload a regular archive file",
            ));
        }
        let source = FileSource::new(
            file.try_clone()
                .map_err(io_error("duplicate archive handle"))?,
        )?;
        let reader = Reader::open(&source, limits.read)?;
        let info = reader.info();
        if info.entry_count > limits.max_entries {
            return Err(limit("bound archive entries"));
        }
        let report = PackReport {
            archive_id: info.archive_id,
            archive_size: info.archive_size,
            index_size: info.index_size,
            entries: info.entry_count,
        };
        let job = workspace(".gaga-upload-", settings.work_dir.as_deref())?;
        self.prepare(
            dest,
            settings,
            job,
            Input::Upload(Box::new(Existing {
                file,
                root_digest: reader.root_digest(),
                state,
                report,
                limits,
            })),
        )
    }

    fn prepare(
        &self,
        archive: S3Uri,
        settings: TransferOptions,
        job: TempDir,
        source: Input,
    ) -> Result<Transfer> {
        let stem = archive.key.strip_suffix(".gga").ok_or_else(unsupported)?;
        let index = format!("s3://{}/{stem}.ggi", archive.bucket).parse()?;
        let stage = format!(
            "s3://{}/.gaga/jobs/{}/index.stage",
            archive.bucket,
            uuid(new_archive_id()?)
        )
        .parse()?;
        let (id, (max_archive_bytes, max_index_bytes)) = match &source {
            Input::Pack(prepared, id) => (*id, prepared.bounds()?),
            Input::Upload(old) => (
                old.report.archive_id,
                (old.report.archive_size, old.report.index_size),
            ),
        };
        let part_bytes = multipart::part_size(max_archive_bytes, settings.part_bytes)?;
        // The inventory already exists. Allow for its settings table and
        // SQLite rollback journal, two copies of the index and one part.
        let inventory = match &source {
            Input::Pack(..) => job
                .path()
                .join("inventory.sqlite")
                .metadata()
                .map_err(io_error("measure transfer inventory"))?
                .len(),
            Input::Upload(_) => 0,
        };
        let scratch_bytes = (part_bytes.min(max_archive_bytes) + max_index_bytes * 2)
            .saturating_add(inventory.saturating_mul(2))
            .saturating_add(64 << 10);
        let plan = TransferPlan {
            archive,
            index,
            stage,
            archive_id: uuid(id),
            storage_class: settings.storage_class,
            max_archive_bytes,
            max_index_bytes,
            part_bytes,
            scratch_bytes,
            job_dir: job.path().to_owned(),
        };
        plan.check_space()?;
        Ok(Transfer {
            client: self.clone(),
            plan,
            job,
            source,
        })
    }
}

impl TransferPlan {
    fn check_space(&self) -> Result<()> {
        let v = rustix::fs::statvfs(&self.job_dir).map_err(os_error("check S3 scratch space"))?;
        if v.f_bavail.saturating_mul(v.f_frsize) < self.scratch_bytes {
            return Err(limit(
                "insufficient disk space for S3 part and index spools",
            ));
        }
        Ok(())
    }

    fn send_index(
        &self,
        client: &S3Client,
        archive_checksum: Option<String>,
        file: &mut File,
        length: u64,
        digest: &str,
        token: &CancellationToken,
    ) -> Result<Published> {
        let mut metadata = HashMap::from([
            ("gagarchive-id".into(), self.archive_id.clone()),
            ("gagarchive-index-sha256".into(), digest.to_owned()),
            (
                "gagarchive-index-key-b64".into(),
                BASE64_STANDARD.encode(self.index.key()),
            ),
        ]);
        let object = if let Some(checksum) = archive_checksum {
            metadata.insert(super::ARCHIVE_CHECKSUM.into(), checksum);
            &self.stage
        } else {
            &self.index
        };
        let mut parts = Multipart::begin(
            client.s3.get()?,
            object,
            token,
            &self.job_dir,
            self.part_bytes,
            StorageClass::Standard,
            metadata,
        )?;
        let actual = index_digest(file, token, Some(&mut parts));
        if parts.check(actual)? != digest {
            return Err(Error::new(ErrorKind::Integrity, "staged index changed"));
        }
        parts.complete(length)
    }
    fn remove_stage(&self, client: &S3Client, stage: Published) -> Result<()> {
        super::delete_stage(client.s3.get()?, &self.stage, stage.etag, stage.version)
    }
}

pub(super) fn index_digest(
    file: &mut (impl Read + Seek),
    token: &CancellationToken,
    mut sink: Option<&mut Multipart<'_>>,
) -> Result<String> {
    let mut hash = Sha256::new();
    file.rewind().map_err(io_error("rewind index"))?;
    let mut buffer = vec![0; 256 << 10];
    loop {
        token.check()?;
        let n = match file.read(&mut buffer) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_error("read local index")(e)),
        };
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        if let Some(parts) = &mut sink {
            parts
                .write_all(&buffer[..n])
                .map_err(io_error("send index"))?;
        }
    }
    Ok(hex::encode(hash.finalize()))
}

fn read_archive_bytes(file: &mut impl Read, bytes: &mut [u8]) -> Result<()> {
    file.read_exact(bytes).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            Error::new(
                ErrorKind::SourceChanged,
                "local archive changed during transfer",
            )
        } else {
            io_error("read archive for upload")(e)
        }
    })
}

impl Existing {
    fn verify(&self, token: &CancellationToken) -> Result<()> {
        self.check()?;
        let checked = crate::archive::Source::from_file(
            self.file
                .try_clone()
                .map_err(io_error("duplicate archive handle"))?,
            token,
        )?;
        Reader::open(&checked, self.limits.read)?.verify()?;
        self.check()
    }

    fn check(&self) -> Result<()> {
        let m = self
            .file
            .metadata()
            .map_err(io_error("check local archive"))?;
        let state = &self.state;
        if (m.len(), m.ctime(), m.ctime_nsec()) != (state.len(), state.ctime(), state.ctime_nsec())
        {
            return Err(Error::new(
                ErrorKind::SourceChanged,
                "local archive changed during transfer",
            ));
        }
        Ok(())
    }
    fn copy(
        mut self,
        parts: &mut Multipart<'_>,
        index: &mut File,
        ctx: &mut OperationContext<'_>,
    ) -> Result<PackReport> {
        let report = &self.report;
        let file = &mut self.file;
        file.rewind().map_err(io_error("rewind archive"))?;
        let mut buffer = vec![0; 256 << 10];
        let mut offset = 0;
        let start = report.archive_size - report.index_size;
        while offset < report.archive_size {
            ctx.cancellation.check()?;
            let n = (report.archive_size - offset).min(buffer.len() as u64) as usize;
            let bytes = &mut buffer[..n];
            read_archive_bytes(file, bytes)?;
            parts.write_all(bytes).map_err(io_error("send archive"))?;
            if offset + n as u64 > start {
                index
                    .write_all(&bytes[start.saturating_sub(offset) as usize..])
                    .map_err(io_error("persist embedded index"))?;
            }
            offset += n as u64;
            ctx.report(Progress {
                input_bytes: offset,
                output_bytes: offset,
                completed_entries: if offset == report.archive_size {
                    report.entries
                } else {
                    0
                },
            })?;
        }
        self.check()?;
        Ok(self.report)
    }
}
impl Transfer {
    /// Direct packs have no existing archive to pin.
    pub fn upload_source(&self) -> Option<UploadSource> {
        let Input::Upload(existing) = &self.source else {
            return None;
        };
        Some(UploadSource {
            identity: super::jobs::identity(&existing.state),
            archive_id: existing.report.archive_id,
            root_digest: existing.root_digest,
        })
    }

    pub fn check_upload_source(&self, expected: &UploadSource) -> Result<()> {
        let Some(actual) = self.upload_source() else {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "expected a local archive",
            ));
        };
        if &actual != expected {
            return Err(Error::new(
                ErrorKind::SourceChanged,
                "local archive changed since upload estimate",
            ));
        }
        Ok(())
    }

    pub fn plan(&self) -> &TransferPlan {
        &self.plan
    }

    /// Publish once. If completion is ambiguous or the final index fails,
    /// the local job and remote staging object remain available for recovery.
    pub fn execute(self, ctx: &mut OperationContext<'_>) -> Result<TransferReport> {
        let Self {
            client,
            plan,
            job,
            source,
        } = self;
        let token = ctx.cancellation.clone();
        token.check()?;
        plan.check_space()?;
        multipart::check_free(client.s3.get()?, &plan.archive)?;
        token.check()?;
        multipart::check_free(client.s3.get()?, &plan.index)?;
        if let Input::Upload(old) = &source {
            old.verify(&token)?;
        }
        let mut index = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(job.path().join("index.stage"))
            .map_err(io_error("create local index"))?;
        let mut parts = Multipart::begin(
            client.s3.get()?,
            &plan.archive,
            &token,
            &plan.job_dir,
            plan.part_bytes,
            StorageClass::from(plan.storage_class.as_str()),
            HashMap::from([("gagarchive-id".into(), plan.archive_id.clone())]),
        )?;
        let result = match source {
            Input::Pack(prepared, id) => prepared.write(
                job.path(),
                &mut parts,
                Some(&mut index),
                WriteOptions {
                    archive_id: Some(id),
                    ..Default::default()
                },
                ctx,
            ),
            Input::Upload(old) => old.copy(&mut parts, &mut index, ctx),
        };
        let archive = parts.check(result)?;
        parts.flush_part()?;
        index.sync_all().map_err(io_error("sync local index"))?;
        let digest = index_digest(&mut index, &token, None)?;
        let manifest = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            plan.archive.bucket(),
            BASE64_STANDARD.encode(plan.index.key()),
            plan.stage.key(),
            plan.archive_id,
            digest
        );
        let mut pending =
            File::create(job.path().join("pending")).map_err(io_error("create pending job"))?;
        pending
            .write_all(manifest.as_bytes())
            .and_then(|_| pending.sync_all())
            .map_err(io_error("save pending job"))?;
        drop(pending);
        // Even staging can commit before its response or verification fails.
        // Keep the manifest until we positively know cleanup is safe.
        let mut job = job;
        job.disable_cleanup(true);
        let stage = plan.send_index(
            &client,
            Some(parts.checksum()),
            &mut index,
            archive.index_size,
            &digest,
            &token,
        )?;
        let published = match parts.complete(archive.archive_size) {
            Ok(p) => p,
            Err(e) => {
                // Cancellation here precedes the completion request. A 412
                // alone is insufficient evidence that the object is foreign.
                let foreign = e.kind() == ErrorKind::AlreadyExists
                    && client
                        .head(&plan.archive)
                        .is_ok_and(|head| head.archive_id.is_some_and(|id| id != plan.archive_id));
                drop(index);
                if (foreign || e.kind() == ErrorKind::Cancelled)
                    && plan.remove_stage(&client, stage).is_ok()
                {
                    let _ = job.close();
                }
                return Err(e);
            }
        };
        plan.send_index(
            &client,
            None,
            &mut index,
            archive.index_size,
            &digest,
            &token,
        )?;
        // NFS may retain hidden files for open descriptors during unlink.
        drop(index);
        plan.remove_stage(&client, stage)?;
        job.close()
            .map_err(io_error("remove completed upload workspace"))?;
        Ok(TransferReport {
            archive,
            parts: published.receipts,
            spool: published.usage,
            index_sha256: digest,
        })
    }
}

impl Transfer {
    pub(super) fn prepare_pack_job(self) -> Result<(TempDir, TransferPlan, [u8; 16], bool)> {
        let Input::Pack(pack, id) = self.source else {
            return Err(Error::new(ErrorKind::Unsupported, "expected a packing job"));
        };
        Ok((self.job, self.plan, id, pack.is_directory()))
    }

    /// Verify once before accepting a resumable upload. Persist the exact
    /// embedded suffix so final publication does not need the source file.
    pub(super) fn prepare_job(
        self,
        token: &CancellationToken,
    ) -> Result<(TempDir, TransferPlan, String, String)> {
        let Input::Upload(mut existing) = self.source else {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "expected a local archive",
            ));
        };
        existing.verify(token)?;
        let mut index = File::options()
            .create_new(true)
            .read(true)
            .write(true)
            .open(self.job.path().join("index.stage"))
            .map_err(io_error("create job index"))?;
        existing
            .file
            .seek(std::io::SeekFrom::Start(
                existing.report.archive_size - existing.report.index_size,
            ))
            .map_err(io_error("seek to embedded index"))?;
        let mut remaining = existing.report.index_size;
        let mut buf = vec![0; 256 << 10];
        while remaining > 0 {
            token.check()?;
            let n = remaining.min(buf.len() as u64) as usize;
            read_archive_bytes(&mut existing.file, &mut buf[..n])?;
            index
                .write_all(&buf[..n])
                .map_err(io_error("persist job index"))?;
            remaining -= n as u64;
        }
        existing.check()?;
        index.sync_all().map_err(io_error("sync job index"))?;
        let digest = index_digest(&mut index, token, None)?;
        Ok((
            self.job,
            self.plan,
            super::jobs::identity(&existing.state),
            digest,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Cursor, SeekFrom};

    #[test]
    fn truncated_embedded_index_is_a_source_change() {
        let mut file = Cursor::new(b"short");
        let err = read_archive_bytes(&mut file, &mut [0; 64]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::SourceChanged);
    }

    struct InterruptedOnce(Cursor<Vec<u8>>, bool);
    impl Read for InterruptedOnce {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.0.position() != 0 && !self.1 {
                self.1 = true;
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.0.read(&mut buf[..1])
        }
    }
    impl Seek for InterruptedOnce {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.0.seek(pos)
        }
    }
    #[test]
    fn interrupted_index_digest_keeps_the_prefix() -> Result<()> {
        let mut file = InterruptedOnce(Cursor::new(b"abc".to_vec()), false);
        assert_eq!(
            index_digest(&mut file, &CancellationToken::default(), None)?,
            hex::encode(Sha256::digest(b"abc"))
        );
        assert!(file.1);
        Ok(())
    }
}
