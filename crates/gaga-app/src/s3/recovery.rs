//! Recover only a missing external index after the archive has been
//! published. The stage is the last durable copy until publication succeeds.
use super::{
    ARCHIVE_CHECKSUM, S3Client, S3Uri,
    auth::{request_error, run, sdk_error},
    delete_stage,
    multipart::{self, Multipart},
    size, transfer,
};
use crate::{
    Error, ErrorKind, Limits, OperationContext, Progress, Result,
    archive::Source,
    job::valid_id,
    local::{io_error, limit},
    remote::{changed, strong},
};
use aws_sdk_s3::types::{ChecksumMode, StorageClass};
use base64::prelude::*;
use gaga_core::Reader;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::PathBuf,
};

#[derive(Clone, Debug, Default)]
pub struct RecoveryOptions {
    /// Space for the verified index and one outgoing part.
    pub work_dir: Option<PathBuf>,
    pub part_bytes: Option<u64>,
    /// The byte limit applies to the staged index, not the cold archive.
    pub limits: Limits,
}

pub struct RecoveryReport {
    pub archive: S3Uri,
    pub index: S3Uri,
    pub archive_id: String,
    pub index_size: u64,
    /// A prior attempt already published a byte-identical index.
    pub already_published: bool,
}

fn invalid() -> Error {
    Error::new(
        ErrorKind::Integrity,
        "verify staged index and archive identity",
    )
}
fn conflict() -> Error {
    Error::new(
        ErrorKind::AlreadyExists,
        "a different index occupies the destination",
    )
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    etag: String,
    version: Option<String>,
    len: u64,
    checksum: Option<String>,
    class: String,
    identity_encoding: bool,
    metadata: HashMap<String, String>,
}

fn identity_encoding(encoding: Option<&str>) -> bool {
    encoding.is_none_or(|s| s.eq_ignore_ascii_case("identity"))
}

impl Snapshot {
    fn head(client: &S3Client, key: &S3Uri) -> Result<Option<Self>> {
        let head = run(async {
            match client
                .s3
                .get()?
                .head_object()
                .bucket(key.bucket())
                .key(key.key())
                .checksum_mode(ChecksumMode::Enabled)
                .send()
                .await
            {
                Ok(head) => Ok(Some(head)),
                Err(e) if e.raw_response().is_some_and(|r| r.status().as_u16() == 404) => Ok(None),
                Err(e) => Err(sdk_error(e)),
            }
        })?;
        let Some(head) = head else { return Ok(None) };
        Ok(Some(Self {
            class: head
                .storage_class()
                .map_or("STANDARD", StorageClass::as_str)
                .to_owned(),
            identity_encoding: identity_encoding(head.content_encoding()),
            etag: head
                .e_tag
                .filter(|s| strong(s.as_bytes()))
                .ok_or_else(invalid)?,
            version: head.version_id,
            len: size(head.content_length)?,
            checksum: head.checksum_sha256,
            metadata: head.metadata.unwrap_or_default(),
        }))
    }

    fn unchanged(&self, client: &S3Client, key: &S3Uri) -> Result<()> {
        if Self::head(client, key)?.as_ref() != Some(self) {
            return Err(changed());
        }
        Ok(())
    }

    fn field(&self, name: &str) -> Result<&str> {
        self.metadata
            .get(name)
            .map(String::as_str)
            .ok_or_else(invalid)
    }

    // Fetch only the selected index version, never the archive. Stream to
    // disk for validation or to a sink when checking an existing sibling.
    fn download(
        &self,
        client: &S3Client,
        key: &S3Uri,
        mut out: impl Write,
        prior_bytes: u64,
        ctx: &mut OperationContext<'_>,
    ) -> Result<String> {
        ctx.cancellation.check()?;
        let response = run(async {
            client
                .s3
                .get()?
                .get_object()
                .bucket(key.bucket())
                .key(key.key())
                .if_match(&self.etag)
                .set_version_id(self.version.clone().filter(|id| id != "null"))
                .send()
                .await
                .map_err(|e| request_error(e, true))
        })?;
        if response.e_tag() != Some(&self.etag)
            || response.version_id != self.version
            || size(response.content_length)? != self.len
            || identity_encoding(response.content_encoding()) != self.identity_encoding
        {
            return Err(changed());
        }
        let mut body = super::source::body(response);
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 256 << 10];
        let mut count = 0;
        loop {
            ctx.cancellation.check()?;
            let n = body
                .read(&mut buffer)
                .map_err(io_error("read recovery index"))?;
            if n == 0 {
                break;
            }
            count += n as u64;
            if count > self.len {
                return Err(invalid());
            }
            out.write_all(&buffer[..n])
                .map_err(io_error("save recovery index"))?;
            hash.update(&buffer[..n]);
            ctx.report(Progress {
                input_bytes: prior_bytes + count,
                ..Default::default()
            })?;
        }
        if count != self.len {
            return Err(invalid());
        }
        Ok(hex::encode(hash.finalize()))
    }
}

fn targets(stage: &S3Uri, metadata: &Snapshot) -> Result<(S3Uri, S3Uri)> {
    let raw = BASE64_STANDARD
        .decode(metadata.field("gagarchive-index-key-b64")?)
        .map_err(|_| invalid())?;
    let key = String::from_utf8(raw).map_err(|_| invalid())?;
    let stem = key.strip_suffix(".ggi").ok_or_else(invalid)?;
    let object = |ext: &str| {
        S3Uri::parse_object(&format!("s3://{}/{stem}.{ext}", stage.bucket())).map_err(|_| invalid())
    };
    Ok((object("gga")?, object("ggi")?))
}

fn is_stage(key: &str) -> bool {
    key.strip_prefix(".gaga/jobs/")
        .and_then(|s| s.strip_suffix("/index.stage"))
        .is_some_and(|id| {
            id.len() == 36
                && id.bytes().enumerate().all(|(i, b)| {
                    if matches!(i, 8 | 13 | 18 | 23) {
                        b == b'-'
                    } else {
                        b.is_ascii_hexdigit()
                    }
                })
        })
}

impl S3Client {
    /// Repair a sibling .ggi from a trusted staging URI without a local job
    /// journal or a GET on the archive. An existing sibling must match.
    /// On success delete only the pinned staging object. S3 metadata cannot
    /// replace byte-for-byte pairing checks when the archive is restored.
    pub fn recover_index(
        &self,
        stage: &S3Uri,
        options: RecoveryOptions,
        ctx: &mut OperationContext<'_>,
    ) -> Result<RecoveryReport> {
        ctx.cancellation.check()?;
        if !is_stage(stage.key()) {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "expected .gaga/jobs/<uuid>/index.stage",
            ));
        }
        let staged = Snapshot::head(self, stage)?
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "staged index not found"))?;
        let (archive, index) = targets(stage, &staged)?;
        let id = staged.field("gagarchive-id")?;
        let digest = staged.field("gagarchive-index-sha256")?;
        let job = staged.metadata.get("gagarchive-job");
        if !staged.identity_encoding
            || staged.class != "STANDARD"
            || staged.len < 136
            || job.is_some_and(|v| !valid_id(v))
            || digest.len() != 64
            || !digest
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            return Err(invalid());
        }
        if staged.len > options.limits.read.max_output_bytes {
            return Err(limit("bound recovery index size"));
        }
        let part_bytes = multipart::part_size(staged.len, options.part_bytes)?;
        let cold = Snapshot::head(self, &archive)?
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "archive not published"))?;
        if cold.field("gagarchive-id")? != id
            || cold.metadata.get("gagarchive-job") != job
            || cold
                .metadata
                .get("gagarchive-index-sha256")
                .is_some_and(|d| d != digest)
            || staged
                .metadata
                .get(ARCHIVE_CHECKSUM)
                .is_some_and(|expected| cold.checksum.as_ref() != Some(expected))
        {
            return Err(invalid());
        }
        let mut metadata = staged.metadata.clone();
        metadata.retain(|k, _| {
            matches!(
                k.as_str(),
                "gagarchive-id"
                    | "gagarchive-job"
                    | "gagarchive-index-sha256"
                    | "gagarchive-index-key-b64"
            )
        });
        let existing = Snapshot::head(self, &index)?;
        if let Some(obj) = &existing
            && (obj.len != staged.len
                || !obj.identity_encoding
                || obj.class != "STANDARD"
                || obj.metadata.get("gagarchive-job") != job
                || !metadata.iter().all(|(k, v)| obj.metadata.get(k) == Some(v)))
        {
            return Err(conflict());
        }
        let dir = transfer::workspace(".gaga-recover-", options.work_dir.as_deref())?;
        let mut file =
            tempfile::tempfile_in(dir.path()).map_err(io_error("create recovery index"))?;
        if staged.download(self, stage, &mut file, 0, ctx)? != digest {
            return Err(invalid());
        }
        let source = Source::from_file(
            file.try_clone().map_err(io_error("open recovery index"))?,
            &ctx.cancellation,
        )?;
        let reader = Reader::open_index(&source, options.limits.read)?;
        let info = reader.info();
        if info.archive_size != cold.len
            || info.index_size != staged.len
            || transfer::uuid(info.archive_id) != id
        {
            return Err(invalid());
        }
        if info.entry_count > options.limits.max_entries {
            return Err(limit("bound recovery entry count"));
        }
        reader.verify_index()?;
        ctx.cancellation.check()?;
        let already_published = existing.is_some();
        let published = if let Some(obj) = existing {
            if obj.download(self, &index, std::io::sink(), staged.len, ctx)? != digest {
                return Err(conflict());
            }
            obj
        } else {
            let mut parts = Multipart::begin(
                self.s3.get()?,
                &index,
                &ctx.cancellation,
                dir.path(),
                part_bytes,
                StorageClass::Standard,
                metadata.clone(),
            )?;
            let actual = transfer::index_digest(&mut file, &ctx.cancellation, Some(&mut parts));
            if parts.check(actual)? != digest {
                return Err(invalid());
            }
            parts.flush_part()?;
            cold.unchanged(self, &archive)?;
            staged.unchanged(self, stage)?;
            ctx.cancellation.check()?;
            let checksum = parts.checksum();
            let result = parts.complete(staged.len)?;
            Snapshot {
                etag: result.etag,
                version: result.version,
                checksum: Some(checksum),
                len: staged.len,
                class: "STANDARD".to_owned(),
                identity_encoding: true,
                metadata,
            }
        };
        // A lost completion response or a cleanup failure leaves the stage
        // available for a retry that verifies the existing sibling.
        ctx.cancellation.check()?;
        cold.unchanged(self, &archive)?;
        staged.unchanged(self, stage)?;
        published.unchanged(self, &index)?;
        let archive_id = id.to_owned();
        ctx.cancellation.check()?;
        delete_stage(self.s3.get()?, stage, staged.etag, staged.version)?;
        Ok(RecoveryReport {
            archive,
            index,
            archive_id,
            index_size: staged.len,
            already_published,
        })
    }
}
