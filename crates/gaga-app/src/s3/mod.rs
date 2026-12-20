//! Blocking Amazon S3 operations. The SDK signs requests and
//! refreshes credentials. Only an explicit call to S3Client::restore can start a restoration.

mod auth;
mod jobs;
pub use jobs::{JobFailure, JobPhase, JobStatus, ResumeReport, UploadJobOptions, UploadJobs};
mod multipart;
mod recovery;
pub use recovery::{RecoveryOptions, RecoveryReport};
mod restore;
pub use restore::{
    RestoreAction, RestoreOptions, RestorePlan, RestoreState, RestoreStatus, RestoreTier,
};
mod setup;
pub use setup::{SetupAction, SetupInspection, SetupLocation, SetupPlan};
mod source;
mod transfer;

pub use multipart::{PartReceipt, SpoolUsage};
pub use transfer::{
    ArchiveClass, Transfer, TransferOptions, TransferPlan, TransferReport, UploadSource,
};

pub use auth::AwsError;
pub use source::S3Source;

use crate::remote::unavailable;
use crate::{CancellationToken, Error, ErrorKind, Result};
use auth::{run, sdk_error};
use std::str::FromStr;

#[derive(Clone, Debug, Default)]
pub struct AwsOptions {
    pub profile: Option<String>,
    pub region: Option<String>,
}

/// Usable only in the process that created it. After a fork, create a new
/// client in the child.
#[derive(Clone)]
pub struct S3Client {
    s3: ProcessLocal<aws_sdk_s3::Client>,
    sts: Option<ProcessLocal<aws_sdk_sts::Client>>,
}

// A forked child inherits pooled connections but not the threads that serve
// them, so a request over one could wait forever. Refuse it instead.
#[derive(Clone)]
struct ProcessLocal<T> {
    process: u32,
    client: T,
}

impl<T> ProcessLocal<T> {
    fn new(client: T) -> Self {
        Self {
            process: std::process::id(),
            client,
        }
    }

    fn get(&self) -> Result<&T> {
        if self.process != std::process::id() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "S3 client was created before a fork. Create a new S3Client in this process",
            ));
        }
        Ok(&self.client)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub account: String,
    pub arn: String,
}

/// A general purpose bucket and literal UTF-8 key or prefix. Only the first
/// slash separates the bucket. Keys undergo no path or URL normalization.
#[derive(Clone, PartialEq, Eq)]
pub struct S3Uri {
    bucket: String,
    key: String,
}

fn valid_key(key: &str) -> bool {
    key.len() <= 1024 && !key.contains('\0')
}

impl FromStr for S3Uri {
    type Err = Error;
    fn from_str(uri: &str) -> Result<Self> {
        let invalid = || {
            Error::new(
                ErrorKind::Unsupported,
                "expected s3://bucket/key or s3://bucket/prefix",
            )
        };
        let rest = uri.strip_prefix("s3://").ok_or_else(invalid)?;
        let (bucket, key) = rest.split_once('/').unwrap_or((rest, ""));
        if !(3..=63).contains(&bucket.len())
            || !bucket
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
            || bucket.starts_with(['.', '-'])
            || bucket.ends_with(['.', '-'])
            || bucket.contains("..")
            || bucket.parse::<std::net::Ipv4Addr>().is_ok()
            || !valid_key(key)
        {
            return Err(invalid());
        }
        Ok(Self {
            bucket: bucket.to_owned(),
            key: key.to_owned(),
        })
    }
}

impl S3Uri {
    /// Parse an object address, rejecting bucket-only prefixes before AWS setup.
    pub fn parse_object(uri: &str) -> Result<Self> {
        let object: Self = uri.parse()?;
        object.require_key()?;
        Ok(object)
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }
    pub fn key(&self) -> &str {
        &self.key
    }
    fn require_key(&self) -> Result<()> {
        if self.key.is_empty() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "expected an S3 object key",
            ));
        }
        Ok(())
    }
}

// A null version in a response identifies the object, but only an explicit
// request for that version should add versionId=null to subsequent calls.
fn pinned_version<'a>(requested: Option<&'a str>, observed: Option<&'a str>) -> Option<&'a str> {
    requested.or_else(|| observed.filter(|id| *id != "null"))
}

/// Selected HeadObject fields, including optional offline pairing hints.
/// Caller-supplied metadata alone cannot establish a verified pairing.
#[derive(Clone, Debug)]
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

#[derive(Clone, Debug)]
pub struct Object {
    pub key: String,
    pub size: u64,
    pub storage_class: String,
}

/// A single level of a bucket, bounded to one ListObjectsV2 response.
/// Folder names and object keys include the requested prefix.
pub struct FolderPage {
    pub folders: Vec<String>,
    pub objects: Vec<Object>,
    pub next: Option<String>,
}

fn listed_object(object: &aws_sdk_s3::types::Object, prefix: &S3Uri) -> Result<Object> {
    let key = object
        .key()
        .filter(|key| key.starts_with(prefix.key()) && valid_key(key))
        .ok_or_else(|| unavailable("invalid S3 listing key"))?;
    Ok(Object {
        key: key.to_owned(),
        size: size(object.size())?,
        storage_class: object
            .storage_class()
            .map_or("STANDARD", |s| s.as_str())
            .to_owned(),
    })
}

fn size(value: Option<i64>) -> Result<u64> {
    value
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| unavailable("invalid S3 object length"))
}

const ARCHIVE_CHECKSUM: &str = "gagarchive-archive-composite-sha256";

fn delete_stage(
    client: &aws_sdk_s3::Client,
    stage: &S3Uri,
    etag: String,
    version: Option<String>,
) -> Result<()> {
    run(async {
        client
            .delete_object()
            .bucket(stage.bucket())
            .key(stage.key())
            .if_match(etag)
            .set_version_id(version)
            .send()
            .await
            .map_err(|e| auth::request_error(e, true))?;
        Ok(())
    })
}

impl S3Client {
    /// Request only metadata, including for objects in Deep Archive.
    pub fn head(&self, object: &S3Uri) -> Result<ObjectMetadata> {
        self.head_version(object, None)
    }

    fn head_version(&self, object: &S3Uri, version: Option<&str>) -> Result<ObjectMetadata> {
        object.require_key()?;
        let output = run(async {
            self.s3
                .get()?
                .head_object()
                .set_version_id(version.map(str::to_owned))
                .bucket(&object.bucket)
                .key(&object.key)
                .send()
                .await
                .map_err(|e| auth::request_error(e, version.is_some()))
        })?;
        if version.is_some() && output.version_id() != version {
            return Err(crate::remote::changed());
        }
        let mut metadata = output.metadata.unwrap_or_default();
        Ok(ObjectMetadata {
            size: size(output.content_length)?,
            version_id: output.version_id,
            etag: output.e_tag,
            storage_class: output
                .storage_class
                .map_or_else(|| "STANDARD".to_owned(), |s| s.as_str().to_owned()),
            restore: output.restore,
            archive_status: output.archive_status.map(|s| s.as_str().to_owned()),
            archive_id: metadata.remove("gagarchive-id"),
            index_sha256: metadata.remove("gagarchive-index-sha256"),
        })
    }

    /// Read one level without recursively enumerating nested prefixes.
    /// Pass the previous page's opaque token only with the same prefix.
    pub fn list_folder_page(
        &self,
        prefix: &S3Uri,
        continuation: Option<&str>,
        token: &CancellationToken,
    ) -> Result<FolderPage> {
        token.check()?;
        if continuation == Some("") {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "empty S3 continuation token",
            ));
        }
        if !prefix.key.is_empty() && !prefix.key.ends_with('/') {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "expected a bucket or prefix ending in /",
            ));
        }
        let page = run(async {
            self.s3
                .get()?
                .list_objects_v2()
                .bucket(&prefix.bucket)
                .prefix(&prefix.key)
                .delimiter("/")
                .max_keys(100)
                .set_continuation_token(continuation.map(str::to_owned))
                .send()
                .await
                .map_err(sdk_error)
        })?;
        token.check()?;
        let mut folders = Vec::new();
        for entry in page.common_prefixes() {
            let key = entry
                .prefix()
                .ok_or_else(|| unavailable("missing S3 folder name"))?;
            if !valid_key(key)
                || key
                    .strip_prefix(prefix.key())
                    .and_then(|s| s.strip_suffix('/'))
                    .is_none_or(|s| s.contains('/'))
            {
                return Err(unavailable("invalid S3 folder name"));
            }
            folders.push(key.to_owned());
        }
        let mut objects = Vec::new();
        for entry in page.contents() {
            let object = listed_object(entry, prefix)?;
            if object.key[prefix.key.len()..].contains('/') {
                return Err(unavailable("invalid S3 folder contents"));
            }
            if object.key != prefix.key {
                objects.push(object);
            }
        }
        let next = match page.is_truncated() {
            Some(false) => None,
            Some(true) => Some(
                page.next_continuation_token
                    .filter(|s| !s.is_empty() && Some(s.as_str()) != continuation)
                    .ok_or_else(|| unavailable("missing or repeated S3 continuation token"))?,
            ),
            None => return Err(unavailable("missing S3 pagination status")),
        };
        Ok(FolderPage {
            folders,
            objects,
            next,
        })
    }

    /// Recursively enumerate a prefix, one S3 page at a time. No delimiter
    /// is sent. Stop immediately on cancellation or a callback error.
    pub fn list_objects(
        &self,
        prefix: &S3Uri,
        token: &CancellationToken,
        mut visit: impl FnMut(Object) -> Result<()>,
    ) -> Result<()> {
        let mut continuation = None;
        let mut seen = std::collections::HashSet::new();
        loop {
            token.check()?;
            let page = run(async {
                self.s3
                    .get()?
                    .list_objects_v2()
                    .bucket(&prefix.bucket)
                    .prefix(&prefix.key)
                    .set_continuation_token(continuation.clone())
                    .send()
                    .await
                    .map_err(sdk_error)
            })?;
            for object in page.contents() {
                token.check()?;
                visit(listed_object(object, prefix)?)?;
            }
            token.check()?;
            match page.is_truncated() {
                Some(false) => return Ok(()),
                Some(true) => {
                    let next = page
                        .next_continuation_token
                        .filter(|s| !s.is_empty() && seen.insert(s.clone()))
                        .ok_or_else(|| unavailable("missing or repeated S3 continuation token"))?;
                    continuation = Some(next);
                }
                None => return Err(unavailable("missing S3 pagination status")),
            }
        }
    }
}
