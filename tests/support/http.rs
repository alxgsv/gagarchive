//! Small loopback origin for exercising the public API and the real CLI.
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub range: String,
    pub condition: Option<String>,
}

pub struct Reply {
    pub status: u16,
    pub headers: String,
    pub body: Vec<u8>,
}

pub struct Server {
    pub url: String,
    requests: Arc<Mutex<Vec<Request>>>,
    worker: Option<JoinHandle<()>>,
    address: std::net::SocketAddr,
}

impl Server {
    pub fn start(bytes: &[u8], adjust: impl Fn(usize, &mut Reply) + Send + 'static) -> Self {
        let bytes = bytes.to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        let worker = thread::spawn(move || {
            for (n, stream) in listener.incoming().enumerate() {
                let mut stream = stream.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut lines = BufReader::new(&stream).lines().map(Result::unwrap);
                let Some(first) = lines.next() else {
                    break;
                };
                assert_eq!(first, "GET /object?signature=private123 HTTP/1.1");
                let headers = lines
                    .take_while(|line| !line.is_empty())
                    .map(|line| {
                        let (k, v) = line.split_once(':').unwrap();
                        (k.to_ascii_lowercase(), v.trim().to_owned())
                    })
                    .collect::<std::collections::HashMap<_, _>>();
                assert_eq!(headers["accept-encoding"], "identity");
                let value = &headers["range"];
                log.lock().unwrap().push(Request {
                    range: value.clone(),
                    condition: headers.get("if-match").cloned(),
                });
                let (a, b) = value
                    .strip_prefix("bytes=")
                    .unwrap()
                    .split_once('-')
                    .unwrap();
                let (start, end) = if a.is_empty() {
                    (bytes.len().saturating_sub(b.parse().unwrap()), bytes.len())
                } else {
                    (a.parse().unwrap(), b.parse::<usize>().unwrap() + 1)
                };
                let mut reply = Reply {
                    status: 206,
                    headers: format!(
                        "ETag: \"v1\"\r\nContent-Range: bytes {start}-{}/{}\r\nContent-Length: {}\r\n",
                        end - 1,
                        bytes.len(),
                        end - start
                    ),
                    body: bytes[start..end].to_vec(),
                };
                adjust(n, &mut reply);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {} Response\r\nConnection: close\r\n{}\r\n",
                    reply.status, reply.headers
                );
                let _ = stream.write_all(&reply.body);
            }
        });
        Self {
            url: format!("http://{address}/object?signature=private123"),
            address,
            worker: Some(worker),
            requests,
        }
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = TcpStream::connect(self.address);
        if self.worker.take().unwrap().join().is_err() && !thread::panicking() {
            panic!("HTTP fixture failed");
        }
    }
}
