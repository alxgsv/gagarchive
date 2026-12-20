//! Local S3 multipart endpoint. Reassemble the XML-selected parts and
//! independently compute S3 checksums over the received bytes.
use base64::prelude::*;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Default)]
pub struct Object {
    pub data: Vec<u8>,
    pub headers: String,
    parts: BTreeMap<usize, Vec<u8>>,
}
#[derive(Default)]
pub struct State {
    pub objects: HashMap<String, Object>,
    pub events: Vec<String>,
    pub conflict: Option<String>,
    pub check_closed: Option<std::path::PathBuf>,
    pub bad_checksum: bool,
    pub part_barrier: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
    pub hold_part: Option<(
        usize,
        std::sync::mpsc::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
    pub lose_part: Option<usize>,
    pub accepted: Vec<(String, usize)>,
    pub signing_keys: Vec<String>,
    pub role_key: Option<&'static str>,
    pub expire_part: Option<usize>,
    pub transient_part_failures: usize,
    pub expired: bool,
    pub missing_bucket: bool,
    pub deny_cleanup: bool,
    pub delete_error: Option<(u16, &'static str)>,
    pub encoded_get: bool,
    pub deny_index_head: bool,
    pub forget_first: bool,
    pub lose_response: Option<String>,
    pub fail_stage_head: bool,
    pub race: bool,
    pub matching_conflict: bool,
    pending: HashMap<String, Object>,
}
pub struct Server {
    pub state: Arc<Mutex<State>>,
    address: SocketAddr,
    worker: Option<JoinHandle<()>>,
}
impl Server {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        let worker = thread::spawn(move || {
            for client in listener.incoming() {
                let mut stream = client.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut lines = reader.by_ref().lines().map(Result::unwrap);
                let Some(line) = lines.next() else { break };
                let mut words = line.split_whitespace();
                let method = words.next().unwrap();
                let path = words.next().unwrap();
                let headers = lines
                    .take_while(|l| !l.is_empty())
                    .map(|line| {
                        let (name, value) = line.split_once(':').unwrap();
                        (name.to_ascii_lowercase(), value.trim().to_owned())
                    })
                    .collect::<HashMap<_, _>>();
                if path == "/role" {
                    assert_eq!(method, "GET");
                    assert!(!headers.contains_key("authorization"));
                    let key = shared.lock().unwrap().role_key.unwrap();
                    let json = format!(
                        r#"{{"AccessKeyId":"{key}","SecretAccessKey":"fixtureOnlySecret","Token":"fixtureOnlyToken","Expiration":"2099-04-01T00:00:00Z"}}"#
                    );
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}", json.len()).unwrap();
                    continue;
                }
                assert!(headers["authorization"].contains("Signature="));
                if headers.contains_key("expect") {
                    (&stream)
                        .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                        .unwrap();
                }
                let mut body = vec![
                    0;
                    headers
                        .get("content-length")
                        .map_or(0, |s| s.parse().unwrap())
                ];
                reader.read_exact(&mut body).unwrap();
                shared
                    .lock()
                    .unwrap()
                    .respond(&mut stream, method, path, headers, body);
            }
        });
        Self {
            state,
            address,
            worker: Some(worker),
        }
    }
    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = TcpStream::connect(self.address);
        if self.worker.take().unwrap().join().is_err() && !thread::panicking() {
            panic!("multipart fixture failed");
        }
    }
}

impl State {
    fn respond(
        &mut self,
        stream: &mut TcpStream,
        method: &str,
        path: &str,
        h: HashMap<String, String>,
        body: Vec<u8>,
    ) {
        let (key, query) = path.split_once('?').unwrap_or((path, ""));
        let key = match key {
            "/photos" => "",
            _ => key.strip_prefix("/photos/").unwrap(),
        };
        let signer = h["authorization"]
            .split_once("Credential=")
            .unwrap()
            .1
            .split('/')
            .next()
            .unwrap();
        self.signing_keys.push(signer.into());
        self.events.push(format!("{method} {key}"));
        let mut send = |status: u16, headers: &str, xml: &str, size: usize| {
            // An interrupted client may be gone.
            let _ = write!(
                stream,
                "HTTP/1.1 {status} Response\r\nContent-Length: {size}\r\nConnection: close\r\n{headers}\r\n{xml}"
            );
        };
        if self.missing_bucket && query.contains("uploadId=") && matches!(method, "DELETE" | "GET")
        {
            let xml = "<Error><Code>NoSuchBucket</Code></Error>";
            return send(404, "", xml, xml.len());
        }
        match method {
            "HEAD" => {
                if self.deny_index_head && key.ends_with(".ggi") {
                    return send(403, "", "", 0);
                }
                if self.fail_stage_head && key.ends_with("/index.stage") {
                    return send(403, "", "", 0);
                }
                if let Some(obj) = self.objects.get(key) {
                    send(200, &obj.headers, "", obj.data.len());
                } else {
                    send(404, "", "", 0);
                }
            }
            "POST" if query.contains("uploads") => {
                assert_eq!(h["x-amz-checksum-algorithm"], "SHA256");
                let headers = h
                    .iter()
                    .filter(|(k, _)| k.starts_with("x-amz-meta-") || *k == "x-amz-storage-class")
                    .map(|(k, v)| format!("{k}: {v}\r\n"))
                    .collect();
                self.pending.insert(
                    key.to_owned(),
                    Object {
                        headers,
                        ..Default::default()
                    },
                );
                let xml = "<InitiateMultipartUploadResult><UploadId>fixture</UploadId></InitiateMultipartUploadResult>";
                send(200, "", xml, xml.len());
            }
            "GET" if key.is_empty() && query.contains("list-type=2") => {
                assert!(query.contains("prefix=archives%2F"));
                let mut xml = String::from("<ListBucketResult><IsTruncated>false</IsTruncated>");
                for (name, obj) in &self.objects {
                    if name.starts_with("archives/") {
                        xml += &format!(
                            "<Contents><Key>{name}</Key><Size>{}</Size></Contents>",
                            obj.data.len()
                        );
                    }
                }
                xml += "</ListBucketResult>";
                send(200, "", &xml, xml.len());
            }
            "GET" if query.contains("uploadId=fixture") => {
                if self.expired || !self.pending.contains_key(key) {
                    let xml = "<Error><Code>NoSuchUpload</Code></Error>";
                    return send(404, "", xml, xml.len());
                }
                let start = query
                    .split('&')
                    .find_map(|s| s.strip_prefix("part-number-marker="))
                    .map_or(0, |v| v.parse::<usize>().unwrap());
                if self.forget_first && key.ends_with(".gga") {
                    self.pending.get_mut(key).unwrap().parts.remove(&1);
                    self.forget_first = false;
                }
                let mut parts = self.pending[key].parts.range((start + 1)..);
                let mut xml = "<ListPartsResult>".to_string();
                if let Some((&n, data)) = parts.next() {
                    xml += &format!(
                        "<Part><PartNumber>{n}</PartNumber><ETag>\"p{n}\"</ETag><ChecksumSHA256>{}</ChecksumSHA256><Size>{}</Size></Part>",
                        BASE64_STANDARD.encode(Sha256::digest(data)),
                        data.len()
                    );
                    xml += &format!("<NextPartNumberMarker>{n}</NextPartNumberMarker>");
                }
                xml += &format!(
                    "<IsTruncated>{}</IsTruncated></ListPartsResult>",
                    parts.next().is_some()
                );
                send(200, "", &xml, xml.len());
            }
            "GET" if h.contains_key("range") => {
                let data = &self.objects[key].data;
                let len = data.len();
                let (start, end) = if h["range"] == "bytes=-64" {
                    (len.saturating_sub(64), len - 1)
                } else {
                    assert_eq!(h["if-match"], "\"done\"");
                    let (a, b) = h["range"]
                        .strip_prefix("bytes=")
                        .unwrap()
                        .split_once('-')
                        .unwrap();
                    (a.parse().unwrap(), b.parse().unwrap())
                };
                let bytes = &data[start..=end];
                let headers =
                    format!("ETag: \"done\"\r\nContent-Range: bytes {start}-{end}/{len}\r\n");
                send(206, &headers, "", bytes.len());
                stream.write_all(bytes).unwrap();
            }
            "GET" => {
                assert!(
                    key.ends_with("/index.stage") || key.ends_with(".ggi"),
                    "unexpected object read: {key}"
                );
                let Some(obj) = self.objects.get(key) else {
                    return send(404, "", "", 0);
                };
                assert_eq!(h["if-match"], "\"done\"");
                if obj.headers.contains("x-amz-version-id: pinned") {
                    assert!(query.contains("versionId=pinned"));
                }
                if self.encoded_get {
                    send(
                        200,
                        &format!("{}Content-Encoding: gzip\r\n", obj.headers),
                        "",
                        obj.data.len(),
                    );
                } else {
                    send(200, &obj.headers, "", obj.data.len());
                }
                stream.write_all(&obj.data).unwrap();
            }
            "PUT" => {
                assert!(query.contains("uploadId=fixture"));
                let n = query
                    .split('&')
                    .find_map(|s| s.strip_prefix("partNumber="))
                    .unwrap()
                    .parse()
                    .unwrap();
                let digest = BASE64_STANDARD.encode(Sha256::digest(&body));
                assert_eq!(h["x-amz-checksum-sha256"], digest);
                if self.expire_part == Some(n) {
                    self.expire_part = None;
                    let xml = "<Error><Code>ExpiredToken</Code></Error>";
                    return send(403, "", xml, xml.len());
                }
                if self.transient_part_failures > 0 {
                    self.transient_part_failures -= 1;
                    let xml = "<Error><Code>SlowDown</Code></Error>";
                    return send(503, "", xml, xml.len());
                }
                self.pending.get_mut(key).unwrap().parts.insert(n, body);
                self.accepted.push((key.into(), n));
                if let Some((ready, release)) = self.part_barrier.take() {
                    ready.send(()).unwrap();
                    let _ = release.recv_timeout(Duration::from_secs(20));
                    return;
                }
                if let Some((_, ready, release)) = self.hold_part.take_if(|hold| hold.0 == n) {
                    // Nobody waits if it was released in advance.
                    let _ = ready.send(());
                    let _ = release.recv_timeout(Duration::from_secs(20));
                }
                if self.lose_part == Some(n) {
                    self.lose_part = None;
                    return;
                }
                let checksum = if self.bad_checksum { "bad" } else { &digest };
                send(
                    200,
                    &format!("ETag: \"p{n}\"\r\nx-amz-checksum-sha256: {checksum}\r\n"),
                    "",
                    0,
                );
            }
            "POST" => {
                assert_eq!(h["if-none-match"], "*");
                if self.race && key.ends_with(".gga") {
                    let xml = "<Error><Code>ConditionalRequestConflict</Code></Error>";
                    return send(409, "", xml, xml.len());
                }
                if self.conflict.as_deref() == Some(key) && key.ends_with(".gga") {
                    let headers = if self.matching_conflict {
                        self.pending[key].headers.clone()
                    } else {
                        "x-amz-meta-gagarchive-id: different\r\n".into()
                    };
                    self.objects.insert(
                        key.into(),
                        Object {
                            headers,
                            ..Default::default()
                        },
                    );
                }
                if self.conflict.as_deref() == Some(key) || self.objects.contains_key(key) {
                    let xml = "<Error><Code>PreconditionFailed</Code></Error>";
                    return send(412, "", xml, xml.len());
                }
                let mut obj = self.pending.remove(key).unwrap();
                let parts = std::mem::take(&mut obj.parts);
                let count = parts.len();
                let mut digest = Sha256::new();
                let xml = String::from_utf8(body).unwrap();
                let mut rest = xml.as_str();
                for (n, bytes) in parts {
                    let sha = Sha256::digest(&bytes);
                    digest.update(sha);
                    assert!(xml.contains(&BASE64_STANDARD.encode(sha)));
                    assert!(xml.contains(&format!("p{n}")));
                    rest = rest
                        .split_once(&format!("<PartNumber>{n}</PartNumber>"))
                        .unwrap()
                        .1;
                    if n < count {
                        assert!(bytes.len() >= 5 << 20);
                    }
                    obj.data.extend(bytes);
                }
                assert_eq!(obj.data.len().to_string(), h["x-amz-mp-object-size"]);
                obj.headers += &format!(
                    "ETag: \"done\"\r\nx-amz-checksum-sha256: {}-{count}\r\n",
                    BASE64_STANDARD.encode(digest.finalize())
                );
                self.objects.insert(key.into(), obj);
                if self.lose_response.as_deref() == Some(key) {
                    return;
                }
                let xml = "<CompleteMultipartUploadResult><ETag>\"done\"</ETag></CompleteMultipartUploadResult>";
                send(200, "", xml, xml.len());
            }
            "DELETE" => {
                if query.contains("uploadId=") {
                    self.pending.remove(key);
                } else {
                    if self.deny_cleanup {
                        return send(403, "", "", 0);
                    }
                    if let Some(dir) = &self.check_closed {
                        assert_workspace_closed(dir);
                    }
                    assert!(key.ends_with("/index.stage"));
                    if self.objects[key]
                        .headers
                        .contains("x-amz-version-id: pinned")
                    {
                        assert!(query.contains("versionId=pinned"));
                    }
                    assert_eq!(h["if-match"], "\"done\"");
                    if let Some((status, code)) = self.delete_error.take() {
                        let xml = format!("<Error><Code>{code}</Code></Error>");
                        return send(status, "", &xml, xml.len());
                    }
                    self.objects.remove(key);
                }
                send(204, "", "", 0);
            }
            _ => panic!("unexpected {method} {path}"),
        }
    }
}

// Check at the start of remote cleanup, before the local directory is
// removed. A successful unlink alone would hide open files on local Unix.
fn assert_workspace_closed(dir: &std::path::Path) {
    assert!(dir.join("pending").exists() && dir.join("index.stage").exists());
    #[cfg(target_os = "linux")]
    for entry in std::fs::read_dir("/proc/self/fd").unwrap().flatten() {
        if let Ok(path) = std::fs::read_link(entry.path()) {
            assert!(!path.starts_with(dir), "still open: {path:?}");
        }
    }
    #[cfg(target_os = "macos")]
    {
        let list = std::process::Command::new("/usr/sbin/lsof")
            .args(["-nP", "-Fn", "-p", &std::process::id().to_string()])
            .output()
            .unwrap();
        assert!(list.status.success());
        let path = dir.canonicalize().unwrap();
        assert!(!String::from_utf8_lossy(&list.stdout).contains(path.to_str().unwrap()));
    }
}
