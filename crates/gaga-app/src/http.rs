//! Synchronous HTTP(S) byte source for the format reader. Each open pins
//! one URL and strong ETag. Clones reuse that version and its metadata.

use crate::remote::{Body, Remote, Transport, changed, read_body, unavailable};
use crate::{Error, ErrorKind, Result};
use gaga_core::ByteSource;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;
use ureq::http::{HeaderMap, HeaderValue, Uri};

/// Limits for synchronous range requests.
#[derive(Clone, Copy, Debug)]
pub struct HttpOptions {
    /// Initial suffix length, between 64 bytes and 1 MiB.
    pub suffix_bytes: usize,
    /// Connection, header and individual I/O timeout, positive and at most one hour.
    pub timeout: Duration,
    /// Additional attempts before receiving a valid response, at most three.
    pub retries: u8,
}

impl Default for HttpOptions {
    fn default() -> Self {
        Self {
            suffix_bytes: 64,
            timeout: Duration::from_secs(30),
            retries: 1,
        }
    }
}

#[derive(Clone)]
pub struct HttpSource(Arc<Remote<Pinned>>);

impl fmt::Debug for HttpSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpSource")
            .field("length", &self.byte_len())
            .finish_non_exhaustive()
    }
}

struct Client {
    agent: ureq::Agent,
    uri: Uri,
    retries: u8,
}

struct Pinned {
    client: Client,
    etag: HeaderValue,
    length: u64,
}

fn single<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a HeaderValue>> {
    let mut values = headers.get_all(name).iter();
    let first = values.next();
    if values.next().is_some() {
        return Err(unavailable("duplicate HTTP range header"));
    }
    Ok(first)
}

fn strong(tag: &HeaderValue) -> bool {
    matches!(tag.as_bytes(), [b'"', opaque @ .., b'"']
        if opaque.iter().all(|&b| matches!(b, b'!' | 0x23..=0x7e | 0x80..=0xff)))
}

fn number(s: &str) -> Option<u64> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn content_range(header: &str) -> Option<(Range<u64>, u64)> {
    let (unit, rest) = header.split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range, total) = rest.split_once('/')?;
    let (start, last) = range.split_once('-')?;
    let (start, end, len) = (
        number(start)?,
        number(last)?.checked_add(1)?,
        number(total)?,
    );
    (start < end && end <= len).then_some((start..end, len))
}

enum Request<'a> {
    Suffix(usize),
    Exact(&'a Pinned, Range<u64>),
}

struct Response {
    length: u64,
    etag: HeaderValue,
    body: Body,
}

impl Client {
    fn send(&self, request: Request<'_>) -> Result<Response> {
        let range = match &request {
            Request::Suffix(n) => format!("bytes=-{n}"),
            Request::Exact(_, r) => format!("bytes={}-{}", r.start, r.end - 1),
        };
        for attempt in 0..=self.retries {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(100 << (attempt - 1)));
            }
            let mut get = self
                .agent
                .get(self.uri.clone())
                .header("Range", &range)
                .header("Accept-Encoding", "identity");
            if let Request::Exact(pin, _) = &request {
                get = get.header("If-Match", &pin.etag);
            }
            // Never include the URI or a transport error in a diagnostic.
            let response = match get.call() {
                Ok(r) => r,
                Err(ureq::Error::Io(_) | ureq::Error::Timeout(_)) => continue,
                Err(_) => return Err(unavailable("send HTTP range request")),
            };
            match response.status().as_u16() {
                206 => {}
                412 if matches!(request, Request::Exact(..)) => return Err(changed()),
                408 | 429 | 500 | 502 | 503 | 504 => continue,
                200 => return Err(unavailable("server ignored HTTP Range")),
                _ => return Err(unavailable("expected HTTP 206 Partial Content")),
            }
            let headers = response.headers();
            let tag = single(headers, "etag")?.filter(|tag| strong(tag));
            if let Request::Exact(pin, _) = &request
                && tag != Some(&pin.etag)
            {
                return Err(changed());
            }
            let etag = tag
                .ok_or_else(|| unavailable("HTTP range reads require a strong ETag"))?
                .clone();
            let (actual, length) = single(headers, "content-range")?
                .and_then(|s| s.to_str().ok())
                .and_then(content_range)
                .ok_or_else(|| unavailable("parse HTTP Content-Range"))?;
            let expected = match &request {
                Request::Suffix(n) => length.saturating_sub(*n as u64)..length,
                Request::Exact(pin, _) if pin.length != length => return Err(changed()),
                Request::Exact(_, r) => r.clone(),
            };
            if actual != expected {
                return Err(unavailable("unexpected HTTP Content-Range"));
            }
            if let Some(encoding) = single(headers, "content-encoding")?
                && !encoding.as_bytes().eq_ignore_ascii_case(b"identity")
            {
                return Err(unavailable("expected identity HTTP representation"));
            }
            if let Some(value) = single(headers, "content-length")?
                && (headers.contains_key("transfer-encoding")
                    || value.to_str().ok().and_then(number) != Some(actual.end - actual.start))
            {
                return Err(unavailable("unexpected HTTP Content-Length"));
            }
            return Ok(Response {
                length,
                etag,
                body: Box::new(response.into_body().into_reader()),
            });
        }
        Err(unavailable("HTTP range request attempts exhausted"))
    }
}

impl Transport for Pinned {
    fn fetch(&self, range: Range<u64>) -> Result<Body> {
        Ok(self.client.send(Request::Exact(self, range))?.body)
    }
}

impl HttpSource {
    /// Open one archive or detached index. No sibling URL is inferred.
    pub fn open(url: &str) -> Result<Self> {
        Self::open_with(url, HttpOptions::default())
    }

    pub fn open_with(url: &str, options: HttpOptions) -> Result<Self> {
        let invalid = || {
            Error::new(
                ErrorKind::Unsupported,
                "expected an HTTP(S) URL without userinfo or fragment",
            )
        };
        let uri: Uri = url.parse().map_err(|_| invalid())?;
        if !matches!(uri.scheme_str(), Some("http" | "https"))
            || uri.host().is_none_or(str::is_empty)
            || url.contains('#')
            || uri.authority().is_some_and(|v| v.as_str().contains('@'))
        {
            return Err(invalid());
        }
        if !(64..=1 << 20).contains(&options.suffix_bytes)
            || options.retries > 3
            || options.timeout.is_zero()
            || options.timeout > Duration::from_secs(3600)
        {
            return Err(Error::new(ErrorKind::ResourceLimit, "bound HTTP options"));
        }
        let timeout = Some(options.timeout);
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(None)
            .timeout_connect(timeout)
            .timeout_resolve(timeout)
            .timeout_recv_response(timeout)
            .timeout_send_request(timeout)
            .timeout_per_read(timeout)
            .timeout_per_write(timeout)
            .build()
            .new_agent();
        let client = Client {
            agent,
            uri,
            retries: options.retries,
        };
        let Response {
            length,
            etag,
            mut body,
        } = client.send(Request::Suffix(options.suffix_bytes))?;
        let mut suffix = vec![0; length.min(options.suffix_bytes as u64) as usize];
        read_body(&mut body, &mut suffix, true)?;
        let transport = Pinned {
            client,
            length,
            etag,
        };
        Ok(Self(Arc::new(Remote::new(transport, length, suffix)?)))
    }

    pub fn is_index(&self) -> bool {
        self.0.is_index()
    }
}

impl ByteSource for HttpSource {
    fn byte_len(&self) -> u64 {
        self.0.byte_len()
    }
    fn read_exact_at(&self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        self.0.read_exact_at(offset, buffer)
    }
    fn open_payload(&self, range: Range<u64>) -> Result<Option<gaga_core::PayloadStream>> {
        self.0.open_payload(range)
    }
}
