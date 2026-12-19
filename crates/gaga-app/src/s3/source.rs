use super::auth::{request_error, run};
use super::{ProcessLocal, S3Client, S3Uri, size};
use crate::Result;
use crate::remote::{
    Body, Remote, Transport, changed, content_range, read_body, strong, unavailable,
};
use aws_sdk_s3::config::{
    ConfigBag, Intercept, RuntimeComponents,
    interceptors::BeforeDeserializationInterceptorContextRef,
};
use aws_sdk_s3::operation::get_object::GetObjectOutput;
use gaga_core::ByteSource;
use std::fmt;
use std::io::{self, Read};
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};

/// A cache shared only by clones of this object and version.
#[derive(Clone)]
pub struct S3Source(Arc<Remote<Pinned>>);

impl fmt::Debug for S3Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Source")
            .field("length", &self.byte_len())
            .finish_non_exhaustive()
    }
}

struct Pinned {
    client: ProcessLocal<aws_sdk_s3::Client>,
    object: S3Uri,
    etag: String,
    // A returned "null" still identifies the expected response, but
    // only an explicit version request should send versionId=null.
    request_version: Option<String>,
    version: Option<String>,
    length: u64,
}

// GetObject accepts both whole and ranged responses. Reject unexpected
// successful statuses before the SDK hands a whole-object body to the caller.
#[derive(Debug)]
struct PartialOnly;
impl Intercept for PartialOnly {
    fn name(&self) -> &'static str {
        "GagaPartialOnly"
    }
    fn read_before_deserialization(
        &self,
        context: &BeforeDeserializationInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), aws_sdk_s3::error::BoxError> {
        let status = context.response().status().as_u16();
        if (200..300).contains(&status) && status != 206 {
            return Err("expected S3 Partial Content".into());
        }
        Ok(())
    }
}

struct S3Body(Box<dyn AsyncRead + Unpin + Send>);
impl Read for S3Body {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        run(async {
            tokio::time::timeout(Duration::from_secs(30), self.0.read(dst))
                .await
                .map_err(|_| unavailable("S3 range body timed out"))?
                .map_err(|_| unavailable("read S3 response"))
        })
        .map_err(io::Error::other)
    }
}

fn get(
    client: &aws_sdk_s3::Client,
    object: &S3Uri,
    version: Option<&str>,
    pin: Option<(&Pinned, Range<u64>)>,
) -> Result<(GetObjectOutput, u64)> {
    let mut request = client
        .get_object()
        .bucket(object.bucket())
        .key(object.key())
        .set_version_id(version.map(str::to_owned));
    if let Some((p, range)) = &pin {
        request = request
            .range(format!("bytes={}-{}", range.start, range.end - 1))
            .if_match(&p.etag);
    } else {
        request = request.range("bytes=-64");
    }
    let output = run(async {
        request
            .customize()
            .interceptor(PartialOnly)
            .mutate_request(|req| {
                req.headers_mut().insert("accept-encoding", "identity");
            })
            .send()
            .await
            .map_err(|e| request_error(e, pin.is_some() || version.is_some()))
    })?;
    if version.is_some() && output.version_id() != version {
        return Err(changed());
    }
    let (actual, length) = output
        .content_range()
        .and_then(content_range)
        .ok_or_else(|| unavailable("invalid S3 Content-Range"))?;
    let expected = if let Some((p, range)) = pin {
        if length != p.length
            || output.e_tag() != Some(&p.etag)
            || output.version_id() != p.version.as_deref()
        {
            return Err(changed());
        }
        range
    } else {
        length.saturating_sub(64)..length
    };
    if actual != expected
        || size(output.content_length())? != actual.end - actual.start
        || output
            .content_encoding()
            .is_some_and(|v| !v.eq_ignore_ascii_case("identity"))
    {
        return Err(unavailable("unexpected S3 range response"));
    }
    Ok((output, length))
}

pub(super) fn body(output: GetObjectOutput) -> Body {
    Box::new(S3Body(Box::new(output.body.into_async_read())))
}

impl Transport for Pinned {
    fn fetch(&self, range: Range<u64>) -> Result<Body> {
        let (output, _) = get(
            self.client.get()?,
            &self.object,
            self.request_version.as_deref(),
            Some((self, range)),
        )?;
        Ok(body(output))
    }
}

impl S3Client {
    /// Pin the ETag and, when present, S3 version ID on a signed suffix GET.
    /// No HEAD, LIST, STS identity lookup or restore request is required.
    pub fn open(&self, object: &S3Uri) -> Result<S3Source> {
        self.open_version(object, None)
    }

    /// Start range reads on the same version selected for restoration.
    pub fn open_version(&self, object: &S3Uri, version: Option<&str>) -> Result<S3Source> {
        self.open_pinned(object, version, None)
    }

    /// Bind the first range read to a previous restore status, even without versioning.
    pub fn open_checked(
        &self,
        object: &S3Uri,
        requested_version: Option<&str>,
        expected: &super::ObjectMetadata,
    ) -> Result<S3Source> {
        let version = super::pinned_version(requested_version, expected.version_id.as_deref());
        self.open_pinned(object, version, Some(expected))
    }

    fn open_pinned(
        &self,
        object: &S3Uri,
        version: Option<&str>,
        expected: Option<&super::ObjectMetadata>,
    ) -> Result<S3Source> {
        object.require_key()?;
        if version == Some("") {
            return Err(crate::Error::new(
                crate::ErrorKind::Unsupported,
                "empty S3 version ID",
            ));
        }
        let (output, length) = get(self.s3.get()?, object, version, None)?;
        if let Some(expected) = expected
            && (expected.version_id != output.version_id
                || expected.size != length
                || expected.etag != output.e_tag)
        {
            return Err(changed());
        }
        let etag = output
            .e_tag
            .filter(|v| strong(v.as_bytes()))
            .ok_or_else(|| unavailable("S3 range reads require a strong ETag"))?;
        let mut suffix = vec![0; length.min(64) as usize];
        read_body(
            &mut S3Body(Box::new(output.body.into_async_read())),
            &mut suffix,
            true,
        )?;
        let pin = Pinned {
            client: self.s3.clone(),
            object: object.clone(),
            etag,
            request_version: super::pinned_version(version, output.version_id.as_deref())
                .map(str::to_owned),
            version: output.version_id,
            length,
        };
        Ok(S3Source(Arc::new(Remote::new(pin, length, suffix)?)))
    }
}

impl S3Source {
    pub fn is_index(&self) -> bool {
        self.0.is_index()
    }
}

impl ByteSource for S3Source {
    fn byte_len(&self) -> u64 {
        self.0.byte_len()
    }
    fn read_exact_at(&self, offset: u64, bytes: &mut [u8]) -> Result<()> {
        self.0.read_exact_at(offset, bytes)
    }
    fn open_payload(&self, range: Range<u64>) -> Result<Option<gaga_core::PayloadStream>> {
        self.0.open_payload(range)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll};

    struct Probe {
        first: Option<std::thread::ThreadId>,
        dropped: Arc<AtomicBool>,
    }

    impl AsyncRead for Probe {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            let id = std::thread::current().id();
            assert_eq!(*self.first.get_or_insert(id), id);
            buf.put_slice(&[1]);
            Poll::Ready(Ok(()))
        }
    }
    impl Drop for Probe {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }
    #[test]
    fn blocking_host_reuses_thread_and_releases_unfinished_body() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::task::spawn_blocking(|| {
                    let dropped = Arc::new(AtomicBool::new(false));
                    let mut body = S3Body(Box::new(Probe {
                        first: None,
                        dropped: dropped.clone(),
                    }));
                    body.read_exact(&mut [0; 128]).unwrap();
                    drop(body);
                    assert!(dropped.load(Ordering::SeqCst));
                })
                .await
                .unwrap();
            });
    }
}
