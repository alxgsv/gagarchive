//! Loopback-only fake for signed S3, STS and container credential requests.
//! Keep only the test principal and region from the Authorization header.
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub principal: String,
    pub region: String,
    pub range: Option<String>,
    pub condition: Option<String>,
    pub restore_xml: Option<String>,
}

pub struct Server {
    address: SocketAddr,
    worker: Option<JoinHandle<()>>,
    requests: Arc<Mutex<Vec<Request>>>,
    pub restored: Arc<std::sync::atomic::AtomicBool>,
}

impl Server {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        let restored = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ready = restored.clone();
        let worker = thread::spawn(move || {
            let mut pending = false;
            let mut setup = Setup::default();
            for incoming in listener.incoming() {
                let mut stream = incoming.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                let mut input = BufReader::new(&stream);
                let mut lines = input.by_ref().lines().map(Result::unwrap);
                let Some(first) = lines.next() else {
                    break;
                };
                let mut first = first.split_whitespace();
                let method = first.next().unwrap().to_owned();
                let path = first.next().unwrap().to_owned();
                let headers = lines
                    .take_while(|line| !line.is_empty())
                    .map(|line| {
                        let (name, value) = line.split_once(':').unwrap();
                        (name.to_ascii_lowercase(), value.trim().to_owned())
                    })
                    .collect::<HashMap<_, _>>();
                let n = headers
                    .get("content-length")
                    .map(|v| v.parse().unwrap())
                    .unwrap_or(0);
                let mut body = vec![0; n];
                input.read_exact(&mut body).unwrap();
                let (principal, region) = if path == "/role" || path.starts_with("/latest/") {
                    ("".into(), "".into())
                } else if path.starts_with("/federation/credentials") {
                    assert_eq!(headers["x-amz-sso_bearer_token"], "fixtureOnlyToken");
                    ("sso".into(), "".into())
                } else if method == "POST"
                    && String::from_utf8_lossy(&body).contains("AssumeRoleWithWebIdentity")
                {
                    ("web".into(), "".into())
                } else {
                    let auth = &headers["authorization"];
                    let parts: Vec<_> = auth
                        .strip_prefix("AWS4-HMAC-SHA256 Credential=")
                        .unwrap()
                        .split('/')
                        .collect();
                    assert!(auth.contains("Signature="));
                    if headers.contains_key("range") {
                        assert!(auth.contains("range"));
                    }
                    (parts[0].to_owned(), parts[2].to_owned())
                };
                if path.starts_with("/setup-") && !path.contains("delimiter=") {
                    if method == "PUT" {
                        assert!(!headers.contains_key("x-amz-acl"));
                        let xml = std::str::from_utf8(&body).unwrap();
                        assert!(xml.contains(&format!(
                            "<LocationConstraint>{region}</LocationConstraint>"
                        )));
                    } else {
                        assert_eq!(headers["x-amz-expected-bucket-owner"], "123456789012");
                    }
                }
                let restore_xml = (method == "POST" && path.contains("?restore"))
                    .then(|| String::from_utf8(body).unwrap());
                let request = Request {
                    restore_xml,
                    method,
                    path,
                    principal,
                    region,
                    range: headers.get("range").cloned(),
                    condition: headers.get("if-match").cloned(),
                };
                log.lock().unwrap().push(request.clone());
                respond(
                    &mut stream,
                    &request,
                    &mut pending,
                    ready.load(std::sync::atomic::Ordering::SeqCst),
                    &mut setup,
                );
            }
        });
        Self {
            address,
            worker: Some(worker),
            restored,
            requests,
        }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }
    pub fn trace(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = TcpStream::connect(self.address);
        if self.worker.take().unwrap().join().is_err() && !thread::panicking() {
            panic!("S3 fixture failed");
        }
    }
}

#[derive(Default)]
struct Setup {
    created: bool,
    change_role: bool,
}

fn respond(
    stream: &mut TcpStream,
    request: &Request,
    pending: &mut bool,
    ready: bool,
    setup: &mut Setup,
) {
    let mut reply = |status: u16, headers: &str, bytes: &[u8]| {
        let _ = write!(
            stream,
            "HTTP/1.1 {status} Response\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n",
            bytes.len()
        );
        if request.method != "HEAD" {
            let _ = stream.write_all(bytes);
        }
    };
    let path = request.path.split('?').next().unwrap();
    if path.starts_with("/setup-") {
        if request.path.contains("delimiter=") {
            return reply(200, "Content-Type: application/xml\r\n",
                b"<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>archives/photos.ggi</Key><Size>301</Size></Contents></ListBucketResult>");
        }
        let bucket = path.trim_matches('/');
        return match request.method.as_str() {
            "GET" => {
                assert!(request.path.contains("list-type=2"));
                assert!(request.path.contains("max-keys=1"));
                if bucket == "setup-root" {
                    assert!(!request.path.contains("prefix=archives"));
                } else {
                    assert!(request.path.contains("prefix=archives%2F"));
                }
                match bucket {
                    "setup-forbidden" => {
                        reply(403, "", b"<Error><Code>AccessDenied</Code></Error>")
                    }
                    "setup-ambiguous" => reply(404, "", b""),
                    _ if setup.created || matches!(bucket, "setup-existing" | "setup-root" | "setup-wrong-region") => reply(
                        200,
                        "",
                        b"<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>",
                    ),
                    _ => {
                        setup.change_role = bucket == "setup-changed-role";
                        setup.created = matches!(bucket, "setup-race" | "setup-region-race");
                        reply(404, "", b"<Error><Code>NoSuchBucket</Code></Error>")
                    }
                }
            }
            "HEAD" => {
                let region = if matches!(bucket, "setup-wrong-region" | "setup-region-race") {
                    "eu-north-1"
                } else {
                    &request.region
                };
                reply(200, &format!("x-amz-bucket-region: {region}\r\n"), b"")
            }
            "PUT" => match bucket {
                "setup-denied" => reply(403, "", b"<Error><Code>AccessDenied</Code></Error>"),
                "setup-collision" => reply(
                    409,
                    "",
                    b"<Error><Code>BucketAlreadyOwnedByYou</Code></Error>",
                ),
                "setup-lost" => (),
                "setup-new" => {
                    assert!(!setup.created);
                    setup.created = true;
                    reply(200, "", b"")
                }
                _ => panic!("unexpected create request"),
            },
            _ => panic!("unexpected setup operation"),
        };
    }
    if path == "/latest/api/token" {
        assert_eq!(request.method, "PUT");
        return reply(
            200,
            "x-aws-ec2-metadata-token-ttl-seconds: 21600\r\n",
            b"imds-test-token",
        );
    }
    if path == "/latest/meta-data/iam/security-credentials/" {
        return reply(200, "", b"test-role");
    }
    if path == "/latest/meta-data/iam/security-credentials/test-role" || path == "/role" {
        return reply(200,"Content-Type: application/json\r\n",
            br#"{"AccessKeyId":"ROLEKEY","SecretAccessKey":"fixtureOnlySecret","Token":"fixtureOnlyToken","Expiration":"2099-04-01T00:00:00Z"}"#);
    }
    if request.path.contains("precondition") {
        return reply(412, "", b"<Error><Code>PreconditionFailed</Code></Error>");
    }
    if request.path.contains("prefix=cycle") {
        let next = if request.path.contains("continuation-token=A") {
            "B"
        } else {
            "A"
        };
        return reply(200,"",format!("<ListBucketResult><IsTruncated>true</IsTruncated><NextContinuationToken>{next}</NextContinuationToken><Contents><Key>cycle/file</Key><Size>1</Size></Contents></ListBucketResult>").as_bytes());
    }
    if request.principal == "sso" && request.path.contains("RetryRole") {
        return reply(
            503,
            "Content-Type: application/json\r\n",
            br#"{"message":"retry"}"#,
        );
    }
    if request.principal == "sso" {
        if request.path.contains("GagaRestore") {
            return reply(200,"Content-Type: application/json\r\n",br#"{"roleCredentials":{"accessKeyId":"RESTOREKEY","secretAccessKey":"fixtureOnlySecret","sessionToken":"fixtureOnlyToken","expiration":4070908800000}}"#);
        }
        return reply(200,"Content-Type: application/json\r\n",br#"{"roleCredentials":{"accessKeyId":"SSOKEY","secretAccessKey":"fixtureOnlySecret","sessionToken":"fixtureOnlyToken","expiration":4070908800000}}"#);
    }
    if request.principal == "web" {
        return reply(200,"Content-Type: text/xml\r\n",br#"<AssumeRoleWithWebIdentityResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/"><AssumeRoleWithWebIdentityResult><Credentials><AccessKeyId>WEBKEY</AccessKeyId><SecretAccessKey>fixtureOnlySecret</SecretAccessKey><SessionToken>fixtureOnlyToken</SessionToken><Expiration>2099-01-01T00:00:00Z</Expiration></Credentials></AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>"#);
    }
    if request.restore_xml.is_some() {
        if path == "/photos/null-version.gga" {
            return reply(202, "", b"");
        }
        if path == "/photos/cold.gga" {
            assert!(!request.path.contains("versionId="));
            return reply(202, "", b"");
        }
        assert!(request.path.contains("versionId=original"));
        if path == "/photos/race.gga" {
            return reply(
                409,
                "",
                b"<Error><Code>RestoreAlreadyInProgress</Code></Error>",
            );
        }
        if path == "/photos/denied.gga" {
            return reply(403, "", b"<Error><Code>AccessDenied</Code></Error>");
        }
        if path == "/photos/lost.gga" {
            return;
        }
        assert!(matches!(
            path,
            "/photos/lifecycle.gga" | "/photos/selection.gga"
        ));
        *pending = true;
        return reply(202, "", b"");
    }
    if request.method == "POST" {
        if setup.change_role {
            return reply(200,"Content-Type: text/xml\r\n",br#"<GetCallerIdentityResponse><GetCallerIdentityResult><Arn>arn:aws:sts::123456789012:assumed-role/Other/host</Arn><Account>123456789012</Account><UserId>other</UserId></GetCallerIdentityResult></GetCallerIdentityResponse>"#);
        }
        return reply(200,"Content-Type: text/xml\r\n",br#"<GetCallerIdentityResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/"><GetCallerIdentityResult><Arn>arn:aws:sts::123456789012:assumed-role/Backup/host</Arn><Account>123456789012</Account><UserId>test</UserId></GetCallerIdentityResult></GetCallerIdentityResponse>"#);
    }
    if request.path.contains("list-type=2") && request.path.contains("delimiter=") {
        let xml = if request.path.contains("prefix=denied") {
            return reply(403, "", b"<Error><Code>AccessDenied</Code></Error>");
        } else if request.path.contains("prefix=invalid") {
            "<IsTruncated>false</IsTruncated><CommonPrefixes><Prefix>other/</Prefix></CommonPrefixes>"
        } else if request.path.contains("prefix=broken") {
            "<IsTruncated>true</IsTruncated>"
        } else if request.path.contains("prefix=albums") {
            "<IsTruncated>false</IsTruncated>
             <Contents><Key>albums/</Key><Size>0</Size></Contents>
             <Contents><Key>albums/Фото %2F.ggi</Key><Size>301</Size></Contents>"
        } else if request.path.contains("continuation-token=next") {
            "<IsTruncated>false</IsTruncated>
             <Contents><Key>online.gga</Key><Size>301</Size></Contents>"
        } else {
            "<IsTruncated>true</IsTruncated><NextContinuationToken>next</NextContinuationToken>
             <CommonPrefixes><Prefix>albums/</Prefix></CommonPrefixes>
             <CommonPrefixes><Prefix>denied/</Prefix></CommonPrefixes>
             <Contents><Key>cold.gga</Key><Size>301</Size><StorageClass>DEEP_ARCHIVE</StorageClass></Contents>
             <Contents><Key>notes.txt</Key><Size>80</Size></Contents>"
        };
        return reply(
            200,
            "Content-Type: application/xml\r\n",
            format!("<ListBucketResult>{xml}</ListBucketResult>").as_bytes(),
        );
    }
    if request.path.contains("list-type=2") {
        let (key, more) = if request.path.contains("continuation-token=next") {
            ("photos/nested/two.ggi", "<IsTruncated>false</IsTruncated>")
        } else {
            (
                "photos/one.gga",
                "<IsTruncated>true</IsTruncated><NextContinuationToken>next</NextContinuationToken>",
            )
        };
        let xml = format!(
            "<ListBucketResult>{more}<Contents><Key>{key}</Key><Size>301</Size><StorageClass>STANDARD</StorageClass></Contents></ListBucketResult>"
        );
        return reply(200, "Content-Type: application/xml\r\n", xml.as_bytes());
    }
    let index = path.ends_with(".ggi");
    let bytes: &[u8] = if path == "/photos/selection.ggi" {
        include_bytes!("../vectors/multipage.ggi")
    } else if path == "/photos/selection.gga" {
        include_bytes!("../vectors/multipage.gga")
    } else if index {
        include_bytes!("../vectors/single.ggi")
    } else {
        include_bytes!("../vectors/single.gga")
    };
    if request.method == "HEAD" && path != "/photos/cold.gga" && path.ends_with(".gga") {
        if path == "/photos/selection.gga" && request.path.contains("versionId=older") {
            return reply(
                200,
                "ETag: \"v0\"\r\nx-amz-version-id: older\r\nx-amz-storage-class: DEEP_ARCHIVE\r\n",
                include_bytes!("../vectors/single.gga"),
            );
        }
        if path == "/photos/null-version.gga" {
            return reply(
                200,
                "ETag: \"v1\"\r\nx-amz-version-id: null\r\nx-amz-storage-class: DEEP_ARCHIVE\r\n",
                bytes,
            );
        }
        if path == "/photos/replaceable.gga" {
            let etag = if ready { "v2" } else { "v1" };
            return reply(
                200,
                &format!("ETag: \"{etag}\"\r\nx-amz-storage-class: DEEP_ARCHIVE\r\n"),
                bytes,
            );
        }
        if path == "/photos/missing.gga" {
            return reply(404, "", b"");
        }
        let mut headers = String::from("ETag: \"v1\"\r\nx-amz-version-id: original\r\n");
        if path != "/photos/online.gga" {
            headers += "x-amz-storage-class: DEEP_ARCHIVE\r\n";
        }
        headers += match path {
            "/photos/lifecycle.gga" | "/photos/selection.gga" if ready => {
                "x-amz-restore: ongoing-request=\"false\", expiry-date=\"Thu, 01 Jan 2099 00:00:00 GMT\"\r\n"
            }
            "/photos/lifecycle.gga" | "/photos/selection.gga" if *pending => {
                "x-amz-restore: ongoing-request=\"true\"\r\n"
            }
            "/photos/past.gga" => {
                "x-amz-restore: ongoing-request=\"false\", expiry-date=\"Fri, 21 Dec 2012 00:00:00 GMT\"\r\n"
            }
            "/photos/bad.gga" => {
                "x-amz-restore: ongoing-request=\"false\", expiry-date=\"invalid\"\r\n"
            }
            _ => "",
        };
        return reply(200, &headers, bytes);
    }
    if request.method == "HEAD" {
        return reply(
            200,
            "x-amz-storage-class: DEEP_ARCHIVE\r\nx-amz-meta-gagarchive-id: abc\r\nx-amz-meta-private: fixtureOnlySecret\r\nETag: \"v1\"\r\n",
            bytes,
        );
    }
    let fault = if request.principal == "EXPIRED" {
        Some((403, "ExpiredToken"))
    } else if matches!(path, "/photos/lifecycle.gga" | "/photos/selection.gga") && !ready {
        Some((403, "InvalidObjectState"))
    } else if path.contains("denied") {
        Some((403, "AccessDenied"))
    } else if path.contains("expired") {
        Some((403, "ExpiredToken"))
    } else if path.contains("cold") {
        Some((403, "InvalidObjectState"))
    } else if path.contains("changed") && request.condition.is_some() {
        Some((412, "PreconditionFailed"))
    } else {
        None
    };
    if let Some((status, code)) = fault {
        let err = format!("<Error><Code>{code}</Code><Message>fixtureOnlySecret</Message></Error>");
        return reply(status, "Content-Type: application/xml\r\n", err.as_bytes());
    }
    let (a, b) = request
        .range
        .as_ref()
        .unwrap()
        .strip_prefix("bytes=")
        .unwrap()
        .split_once('-')
        .unwrap();
    let (start, end) = if a.is_empty() {
        (bytes.len() - b.parse::<usize>().unwrap(), bytes.len())
    } else {
        (a.parse().unwrap(), b.parse::<usize>().unwrap() + 1)
    };
    let version = if path.contains("unversioned") {
        ""
    } else if path.contains("swap") && request.condition.is_some() {
        "x-amz-version-id: replaced\r\n"
    } else if path.contains("null-version") {
        "x-amz-version-id: null\r\n"
    } else {
        "x-amz-version-id: original\r\n"
    };
    let header = format!(
        "ETag: \"v1\"\r\n{version}Content-Range: bytes {start}-{}/{}\r\n",
        end - 1,
        bytes.len()
    );
    reply(
        if path.contains("whole") { 200 } else { 206 },
        &header,
        &bytes[start..end],
    );
}
