//! One replayable disk part at a time. Only explicit completion publishes bytes.
use super::auth::{run, sdk_error};
use super::{S3Uri, size};
use crate::local::{io_error, limit};
use crate::remote::unavailable;
use crate::{CancellationToken, Error, ErrorKind, Result};
use aws_sdk_s3::{
    Client,
    primitives::ByteStream,
    types::{
        ChecksumAlgorithm, ChecksumMode, CompletedMultipartUpload, CompletedPart, StorageClass,
    },
};
use base64::prelude::*;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{self, Write},
    ops::Range,
    path::Path,
    time::Duration,
};
use tempfile::NamedTempFile;

const MIB: u64 = 1 << 20;
const MAX_PART: u64 = 5 * 1024 * MIB;
const MAX_PARTS: u64 = 10_000;

pub(super) fn part_size(bound: u64, requested: Option<u64>) -> Result<u64> {
    let size =
        requested.unwrap_or_else(|| (256 * MIB).max(bound.div_ceil(MAX_PARTS).div_ceil(MIB) * MIB));
    if !(5 * MIB..=MAX_PART).contains(&size) || bound.div_ceil(size) > MAX_PARTS {
        return Err(limit("S3 requires at most 10000 parts of 5 MiB to 5 GiB"));
    }
    Ok(size)
}

#[derive(Clone, Debug)]
pub struct PartReceipt {
    pub number: i32,
    pub range: Range<u64>,
    pub sha256: [u8; 32],
    pub etag: String,
}

#[derive(Default, Clone, Copy, Debug)]
pub struct SpoolUsage {
    pub peak_bytes: u64,
    /// Includes the one part in flight.
    pub peak_parts: u64,
}

struct Window {
    capacity: u64,
    buffered: u64,
    usage: SpoolUsage,
}
impl Window {
    fn new(capacity: u64) -> Self {
        Self {
            capacity,
            buffered: 0,
            usage: SpoolUsage::default(),
        }
    }
    fn append(&mut self, len: u64) -> u64 {
        let n = len.min(self.capacity - self.buffered);
        self.buffered += n;
        self.usage.peak_bytes = self.usage.peak_bytes.max(self.buffered);
        self.usage.peak_parts = self.usage.peak_parts.max(u64::from(self.buffered != 0));
        n
    }
    fn release(&mut self) {
        self.buffered = 0;
    }
}

fn conflict() -> Error {
    Error::new(
        ErrorKind::AlreadyExists,
        "S3 destination already exists or changed during publication",
    )
}

pub(super) fn check_free(client: &Client, object: &S3Uri) -> Result<()> {
    run(async {
        match client
            .head_object()
            .bucket(object.bucket())
            .key(object.key())
            .send()
            .await
        {
            Err(e) if e.raw_response().is_some_and(|r| r.status().as_u16() == 404) => Ok(()),
            Err(e) => Err(sdk_error(e)),
            Ok(_) => Err(conflict()),
        }
    })
}

pub(super) struct Multipart<'a> {
    client: &'a Client,
    object: &'a S3Uri,
    token: &'a CancellationToken,
    upload_id: String,
    work: &'a Path,
    window: Window,
    file: Option<NamedTempFile>,
    digest: Sha256,
    offset: u64,
    receipts: Vec<PartReceipt>,
    failure: Option<Error>,
    abort_on_drop: bool,
    metadata: HashMap<String, String>,
    class: StorageClass,
}

pub(super) struct Published {
    pub receipts: Vec<PartReceipt>,
    pub usage: SpoolUsage,
    pub etag: String,
    pub version: Option<String>,
}

impl<'a> Multipart<'a> {
    pub fn begin(
        client: &'a Client,
        object: &'a S3Uri,
        token: &'a CancellationToken,
        work: &'a Path,
        part_bytes: u64,
        class: StorageClass,
        metadata: HashMap<String, String>,
    ) -> Result<Self> {
        let mut upload = Self::new(client, object, token, work, part_bytes, class, metadata);
        upload.initiate()?;
        Ok(upload)
    }

    pub fn new(
        client: &'a Client,
        object: &'a S3Uri,
        token: &'a CancellationToken,
        work: &'a Path,
        part_bytes: u64,
        class: StorageClass,
        metadata: HashMap<String, String>,
    ) -> Self {
        Self {
            client,
            object,
            token,
            upload_id: String::new(),
            work,
            window: Window::new(part_bytes),
            file: None,
            digest: Sha256::new(),
            offset: 0,
            receipts: Vec::new(),
            failure: None,
            abort_on_drop: false,
            metadata,
            class,
        }
    }

    pub fn initiate(&mut self) -> Result<&str> {
        self.token.check()?;
        let response = run(async {
            self.client
                .create_multipart_upload()
                .bucket(self.object.bucket())
                .key(self.object.key())
                .storage_class(self.class.clone())
                .set_metadata(Some(self.metadata.clone()))
                .checksum_algorithm(ChecksumAlgorithm::Sha256)
                .send()
                .await
                .map_err(sdk_error)
        })?;
        self.upload_id = response
            .upload_id
            .filter(|s| !s.is_empty())
            .ok_or_else(|| unavailable("missing S3 multipart upload ID"))?;
        self.abort_on_drop = true;
        Ok(&self.upload_id)
    }

    // A journaled upload survives the loss of a worker. Only explicit
    // cancellation aborts its upload ID.
    pub fn attach(&mut self, id: String) {
        self.upload_id = id;
        self.abort_on_drop = false;
    }

    pub fn record(&mut self, part: PartReceipt) -> Result<()> {
        if part.number != self.receipts.len() as i32 + 1
            || part.range.start != self.offset
            || part.range.is_empty()
        {
            return Err(Error::new(
                ErrorKind::Integrity,
                "check consecutive S3 receipts",
            ));
        }
        self.offset = part.range.end;
        self.receipts.push(part);
        Ok(())
    }

    fn append(&mut self, bytes: &[u8]) -> Result<usize> {
        self.token.check()?;
        if bytes.is_empty() {
            return Ok(0);
        }
        if self.file.is_none() {
            self.file = Some(NamedTempFile::new_in(self.work).map_err(io_error("create S3 part"))?);
        }
        let n = self.window.append(bytes.len() as u64) as usize;
        self.file
            .as_mut()
            .unwrap()
            .write_all(&bytes[..n])
            .map_err(io_error("spool S3 part"))?;
        self.digest.update(&bytes[..n]);
        if self.window.buffered == self.window.capacity {
            self.flush_part()?;
        }
        Ok(n)
    }

    pub fn flush_part(&mut self) -> Result<()> {
        self.token.check()?;
        let Some(file) = self.file.take() else {
            return Ok(());
        };
        let number = self.receipts.len() as i32 + 1;
        if number > MAX_PARTS as i32 {
            return Err(limit("too many S3 parts"));
        }
        let sha256: [u8; 32] = self.digest.finalize_reset().into();
        let length = self.window.buffered;
        let etag = self.send_part(file.path(), number, length, sha256)?;
        self.record(PartReceipt {
            number,
            range: self.offset..self.offset + length,
            sha256,
            etag,
        })?;
        file.close().map_err(io_error("remove S3 part"))?;
        self.window.release();
        Ok(())
    }

    pub fn send_part(
        &self,
        path: &Path,
        number: i32,
        length: u64,
        sha256: [u8; 32],
    ) -> Result<String> {
        self.token.check()?;
        let encoded = BASE64_STANDARD.encode(sha256);
        let result = run(async {
            let body = ByteStream::from_path(path)
                .await
                .map_err(|_| unavailable("open S3 part"))?;
            // Large parts can outlast the short timeout for range requests.
            let timeout = aws_config::timeout::TimeoutConfig::builder()
                .operation_timeout(Duration::from_secs(3600))
                .build();
            let upload = async {
                self.client
                    .upload_part()
                    .bucket(self.object.bucket())
                    .key(self.object.key())
                    .upload_id(&self.upload_id)
                    .part_number(number)
                    .content_length(length as i64)
                    .checksum_sha256(&encoded)
                    .body(body)
                    .customize()
                    .config_override(aws_sdk_s3::config::Builder::new().timeout_config(timeout))
                    .send()
                    .await
                    .map_err(sdk_error)
            };
            let cancelled = async {
                loop {
                    self.token.check()?;
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            };
            futures_lite::future::or(upload, cancelled).await
        })?;
        if result.checksum_sha256() != Some(encoded.as_str()) {
            return Err(Error::new(ErrorKind::Integrity, "verify S3 part checksum"));
        }
        let etag = result
            .e_tag
            .filter(|s| !s.is_empty())
            .ok_or_else(|| unavailable("missing S3 part ETag"))?;
        Ok(etag)
    }

    /// Restore a typed SDK or cancellation error wrapped by std::io::Write.
    pub fn check<T>(&mut self, result: Result<T>) -> Result<T> {
        self.failure.take().map_or(result, Err)
    }

    /// Composite SHA-256 over all flushed, acknowledged parts in order.
    pub fn checksum(&self) -> String {
        let mut composite = Sha256::new();
        for part in &self.receipts {
            composite.update(part.sha256);
        }
        format!(
            "{}-{}",
            BASE64_STANDARD.encode(composite.finalize()),
            self.receipts.len()
        )
    }

    pub fn complete(mut self, length: u64) -> Result<Published> {
        self.flush_part()?;
        if self.offset != length || self.receipts.is_empty() {
            return Err(Error::new(ErrorKind::Integrity, "check S3 upload length"));
        }
        let checksum = self.checksum();
        let parts = self
            .receipts
            .iter()
            .map(|r| {
                CompletedPart::builder()
                    .part_number(r.number)
                    .e_tag(&r.etag)
                    .checksum_sha256(BASE64_STANDARD.encode(r.sha256))
                    .build()
            })
            .collect();
        // Retrying a conditional completion after losing its response can
        // turn our own successful publication into a misleading conflict.
        let config = aws_sdk_s3::config::Builder::new()
            .retry_config(aws_config::retry::RetryConfig::disabled())
            .timeout_config(
                aws_config::timeout::TimeoutConfig::builder()
                    .connect_timeout(Duration::from_secs(10))
                    .operation_timeout(Duration::from_secs(3600))
                    .build(),
            );
        let output = run(async {
            self.client
                .complete_multipart_upload()
                .bucket(self.object.bucket())
                .key(self.object.key())
                .upload_id(&self.upload_id)
                .if_none_match("*")
                .mpu_object_size(length as i64)
                .multipart_upload(
                    CompletedMultipartUpload::builder()
                        .set_parts(Some(parts))
                        .build(),
                )
                .customize()
                .config_override(config)
                .send()
                .await
                .map_err(|e| {
                    if e.raw_response().is_some_and(|r| r.status().as_u16() == 412) {
                        conflict()
                    } else {
                        sdk_error(e)
                    }
                })
        })?;
        self.abort_on_drop = false;
        let etag = output
            .e_tag
            .filter(|s| !s.is_empty())
            .ok_or_else(|| unavailable("missing S3 object ETag"))?;
        let head = run(async {
            self.client
                .head_object()
                .bucket(self.object.bucket())
                .key(self.object.key())
                .if_match(&etag)
                .checksum_mode(ChecksumMode::Enabled)
                .send()
                .await
                .map_err(sdk_error)
        })?;
        if size(head.content_length)? != length
            || head.e_tag() != Some(&etag)
            || head.version_id != output.version_id
            || head.checksum_sha256() != Some(&checksum)
            || head
                .storage_class()
                .map_or("STANDARD", StorageClass::as_str)
                != self.class.as_str()
            || !self
                .metadata
                .iter()
                .all(|(k, v)| head.metadata().and_then(|m| m.get(k)) == Some(v))
        {
            return Err(Error::new(
                ErrorKind::Integrity,
                "verify published S3 object",
            ));
        }
        Ok(Published {
            receipts: std::mem::take(&mut self.receipts),
            usage: self.window.usage,
            etag,
            version: output.version_id,
        })
    }
}

impl Write for Multipart<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.append(buf).map_err(|error| {
            self.failure = Some(error);
            io::Error::other("write S3 part")
        })
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Multipart<'_> {
    fn drop(&mut self) {
        if self.abort_on_drop {
            let _ = run(async {
                self.client
                    .abort_multipart_upload()
                    .bucket(self.object.bucket())
                    .key(self.object.key())
                    .upload_id(&self.upload_id)
                    .send()
                    .await
                    .map_err(sdk_error)
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn limits_and_two_tib_spool() {
        let bytes = 2u64 << 40;
        let mut spool = Window::new(part_size(bytes, None).unwrap());
        let mut left = bytes;
        let mut parts = 0;
        while left != 0 {
            left -= spool.append(left.min(19 * MIB));
            if spool.buffered == spool.capacity || left == 0 {
                parts += 1;
                spool.release();
            }
        }
        eprintln!("{parts} parts, peak {:?}", spool.usage);
        assert_eq!(parts, 8192);
        assert_eq!(spool.usage.peak_bytes, 256 * MIB);
        assert_eq!(spool.usage.peak_parts, 1);
        assert_eq!(part_size(MAX_PART * MAX_PARTS, None).unwrap(), MAX_PART);
        assert!(part_size(MAX_PART * MAX_PARTS + 1, None).is_err());
        assert!(part_size(bytes, Some(5 * MIB)).is_err());
        assert!(part_size(1, Some(5 * MIB - 1)).is_err());
    }
}
