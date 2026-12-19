#![cfg(feature = "http")]

#[path = "../../../tests/support/http.rs"]
mod http_fixture;
use gaga_app::*;
use gaga_core::{ByteSource, Reader};
use http_fixture::Server;

const SINGLE: &[u8] = include_bytes!("../../../tests/vectors/single.gga");
const INDEX: &[u8] = include_bytes!("../../../tests/vectors/single.ggi");

fn ranges(server: &Server) -> Vec<String> {
    server.requests().into_iter().map(|r| r.range).collect()
}

#[test]
fn appendix_b_then_only_the_payload_on_a_warm_source() -> Result<()> {
    let origin = Server::start(SINGLE, |_, _| {});
    let source = HttpSource::open(&origin.url)?;
    assert!(!format!("{source:?}").contains("private123"));
    let reader = Reader::open(&source, ReadOptions::default())?;
    let mut output = Vec::new();
    reader.read_to("a", &mut output)?;
    assert_eq!(output, b"abc");
    assert_eq!(
        ranges(&origin),
        [
            "bytes=-64",
            "bytes=0-31",
            "bytes=116-236",
            "bytes=35-115",
            "bytes=32-34"
        ]
    );
    for (i, request) in origin.requests().iter().enumerate() {
        assert_eq!(request.condition.as_deref(), (i > 0).then_some("\"v1\""));
    }
    let options = ArchiveOptions::http(source.clone(), None);
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    let mut names = Vec::new();
    list(&options, None, &mut ctx, |e| {
        names.push(e.path.clone());
        Ok(())
    })?;
    assert_eq!(names, ["a"]);
    let job = tempfile::tempdir().unwrap();
    let mut extract_options = ExtractOptions::from_archive(options);
    extract_options.destination = job.path().to_owned();
    extract_options.path = Some("a".into());
    extract(&extract_options, &mut ctx)?;
    assert_eq!(std::fs::read(job.path().join("a")).unwrap(), b"abc");
    assert_eq!(&ranges(&origin)[5..], ["bytes=32-34"]);
    Ok(())
}

#[test]
fn suffix_bytes_are_reused_for_partial_and_complete_roots() -> Result<()> {
    for (n, missing) in [(100, Some("bytes=116-200")), (185, None)] {
        let origin = Server::start(SINGLE, |_, _| {});
        let source = HttpSource::open_with(
            &origin.url,
            HttpOptions {
                suffix_bytes: n,
                ..Default::default()
            },
        )?;
        Reader::open(&source, ReadOptions::default())?.lookup("a")?;
        let mut expected = vec![format!("bytes=-{n}"), "bytes=0-31".into()];
        if let Some(gap) = missing {
            expected.push(gap.into());
        }
        expected.push("bytes=35-115".into());
        assert_eq!(ranges(&origin), expected);
    }
    Ok(())
}

#[test]
fn detached_listing_and_matched_pair_do_not_fetch_the_embedded_root() -> Result<()> {
    let offline = Server::start(INDEX, |_, _| {});
    let index = HttpSource::open(&offline.url)?;
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    let options = ArchiveOptions::http(index.clone(), None);
    assert_eq!(
        list(&options, None, &mut ctx, |_| Ok(()))?
            .progress
            .completed_entries,
        1
    );
    let data = Server::start(SINGLE, |_, _| {});
    let archive = HttpSource::open(&data.url)?;
    let pair = ArchiveOptions::http(archive, Some(index));
    list(&pair, Some("a"), &mut ctx, |_| Ok(()))?;
    let job = tempfile::tempdir().unwrap();
    let mut request = ExtractOptions::from_archive(pair);
    request.path = Some("a".into());
    request.destination = job.path().into();
    extract(&request, &mut ctx)?;
    assert_eq!(ranges(&data), ["bytes=-64", "bytes=0-31", "bytes=32-34"]);
    assert_eq!(
        ranges(&offline),
        ["bytes=-64", "bytes=81-201", "bytes=0-80"]
    );
    Ok(())
}

#[test]
fn rejected_range_responses_cannot_be_mistaken_for_absent_entries() {
    for fault in [
        "whole",
        "truncated",
        "range",
        "length",
        "encoding",
        "weak",
        "no-tag",
        "missing",
        "redirect",
        "extra",
        "duplicate",
    ] {
        let origin = Server::start(SINGLE, move |_, r| match fault {
            "whole" => {
                r.status = 200;
                r.headers = "Content-Length: 9999999999\r\n".into();
                r.body.clear();
            }
            "truncated" => {
                r.body.pop();
            }
            "range" => r.headers = r.headers.replace("237-300", "236-299"),
            "length" => r.headers = r.headers.replace("Length: 64", "Length: 63"),
            "encoding" => r.headers.push_str("Content-Encoding: gzip\r\n"),
            "weak" => r.headers = r.headers.replace("\"v1\"", "W/\"v1\""),
            "no-tag" => r.headers = r.headers.replace("ETag: \"v1\"\r\n", ""),
            "missing" => r.status = 404,
            "redirect" => {
                r.status = 302;
                r.headers.push_str("Location: /other\r\n");
            }
            "extra" => {
                r.headers = r.headers.replace("Content-Length: 64\r\n", "");
                r.body.push(1);
            }
            "duplicate" => r.headers.push_str("Content-Range: bytes 237-300/301\r\n"),
            _ => unreachable!(),
        });
        let error = HttpSource::open(&origin.url).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Unavailable, "{fault}");
        assert!(!format!("{error:?} {error}").contains("private123"));
        assert_eq!(origin.requests().len(), 1, "{fault}");
    }
}

#[test]
fn version_change_invalidates_all_clones_and_prevents_publication() -> Result<()> {
    for fault in ["etag", "length", "precondition"] {
        let origin = Server::start(SINGLE, move |n, r| {
            if n == 4 {
                match fault {
                    "etag" => r.headers = r.headers.replace("\"v1\"", "\"v2\""),
                    "length" => r.headers = r.headers.replace("/301", "/302"),
                    _ => r.status = 412,
                }
            }
        });
        let source = HttpSource::open(&origin.url)?;
        let job = tempfile::tempdir().unwrap();
        let mut options = ExtractOptions::from_archive(ArchiveOptions::http(source.clone(), None));
        options.path = Some("a".into());
        options.destination = job.path().into();
        assert_eq!(
            extract(&options, &mut OperationContext::new(&mut |_| {}))
                .unwrap_err()
                .kind(),
            ErrorKind::SourceChanged
        );
        assert_eq!(std::fs::read_dir(job.path()).unwrap().count(), 0);
        assert_eq!(
            source.read_exact_at(0, &mut [0; 32]).unwrap_err().kind(),
            ErrorKind::SourceChanged
        );
        assert_eq!(origin.requests().len(), 5);
    }
    Ok(())
}

#[test]
fn retries_are_bounded_and_keep_the_original_validator() -> Result<()> {
    let origin = Server::start(SINGLE, |n, r| {
        if n == 1 {
            r.status = 503;
        }
    });
    HttpSource::open(&origin.url)?;
    assert_eq!(ranges(&origin), ["bytes=-64", "bytes=0-31", "bytes=0-31"]);
    assert_eq!(origin.requests()[1], origin.requests()[2]);
    let unavailable = Server::start(SINGLE, |_, r| r.status = 503);
    assert_eq!(
        HttpSource::open(&unavailable.url).unwrap_err().kind(),
        ErrorKind::Unavailable
    );
    assert_eq!(unavailable.requests().len(), 2);
    Ok(())
}

#[test]
fn many_decoder_chunks_use_one_payload_request() -> Result<()> {
    let mut bytes = Vec::new();
    let mut writer = gaga_core::Writer::new(&mut bytes, Default::default())?;
    let data = vec![45u8; (256 << 10) + 7];
    writer.add_file("large", Default::default(), Codec::Store, &data[..])?;
    writer.finish()?;
    let origin = Server::start(&bytes, |_, _| {});
    let source = HttpSource::open(&origin.url)?;
    let reader = Reader::open(&source, Default::default())?;
    let item = reader.item("large")?;
    let start = origin.requests().len();
    let mut out = Vec::new();
    item.read_to(&mut out)?;
    assert_eq!(out, data);
    assert_eq!(
        &ranges(&origin)[start..],
        [format!("bytes=32-{}", 31 + data.len())]
    );
    Ok(())
}

#[test]
fn interleaved_reads_keep_their_own_response_bodies() -> Result<()> {
    use std::io::Write;
    let mut bytes = Vec::new();
    let mut writer = gaga_core::Writer::new(&mut bytes, Default::default())?;
    let data = vec![7; 100_000];
    for path in ["a", "b"] {
        writer.add_file(path, Default::default(), Codec::Store, &data[..])?;
    }
    writer.finish()?;
    let origin = Server::start(&bytes, |_, _| {});
    let source = HttpSource::open(&origin.url)?;
    let reader = Reader::open(&source, ReadOptions::default())?;
    let a = reader.item("a")?;
    let b = reader.item("b")?;
    struct Interleave<F>(Option<F>);
    impl<F: FnOnce()> Write for Interleave<F> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if let Some(run) = self.0.take() {
                run();
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let start = origin.requests().len();
    a.read_to(&mut Interleave(Some(|| {
        b.read_to(&mut std::io::sink()).unwrap()
    })))?;
    assert_eq!(
        &ranges(&origin)[start..],
        ["bytes=32-100031", "bytes=100032-200031"]
    );
    Ok(())
}

#[test]
fn whole_object_response_is_closed_without_waiting_for_the_body() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::time::Duration;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/archive", listener.local_addr().unwrap());
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        for line in BufReader::new(&stream).lines() {
            if line.unwrap().is_empty() {
                break;
            }
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4294967296\r\n\r\n")
            .unwrap();
        // No body is sent. A draining client would leave the connection open.
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    });
    let error = HttpSource::open(&url).unwrap_err();
    worker.join().unwrap();
    assert_eq!(error.operation(), "server ignored HTTP Range");
}

#[test]
fn a_truncated_payload_never_reaches_its_final_path() -> Result<()> {
    let origin = Server::start(SINGLE, |n, r| {
        if n == 4 {
            r.body.pop();
        }
    });
    let job = tempfile::tempdir().unwrap();
    let mut options =
        ExtractOptions::from_archive(ArchiveOptions::http(HttpSource::open(&origin.url)?, None));
    options.destination = job.path().to_owned();
    options.path = Some("a".into());
    let error = extract(&options, &mut OperationContext::new(&mut |_| {})).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unavailable);
    assert_eq!(std::fs::read_dir(job.path()).unwrap().count(), 0);
    Ok(())
}

#[test]
fn stalled_headers_hit_the_configured_timeout() {
    use std::time::Duration;
    let origin = Server::start(SINGLE, |_, _| {
        std::thread::sleep(Duration::from_millis(250))
    });
    let options = HttpOptions {
        timeout: Duration::from_millis(50),
        retries: 0,
        ..Default::default()
    };
    let error = HttpSource::open_with(&origin.url, options).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unavailable);
    assert_eq!(origin.requests().len(), 1);
}

#[test]
fn precondition_failure_without_a_pinned_version_is_a_transport_failure() {
    let server = Server::start(SINGLE, |_, reply| reply.status = 412);
    let error = HttpSource::open(&server.url).unwrap_err();
    assert_eq!(server.requests()[0].condition, None);
    assert_eq!(error.kind(), ErrorKind::Unavailable);
}

#[test]
fn overlapping_globs_read_a_selected_payload_once_and_skip_other_files() -> Result<()> {
    let server = Server::start(
        include_bytes!("../../../tests/vectors/mixed.gga"),
        |_, _| {},
    );
    let archive = ArchiveOptions::http(HttpSource::open(&server.url)?, None);
    let selection = Selection::new(["**/b", "[b]"])?;
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    selection.list(&archive, &mut ctx, |entry| {
        assert_eq!(entry.path, "b");
        Ok(())
    })?;
    let before = ranges(&server);
    assert!(
        !before
            .iter()
            .any(|r| r.starts_with("bytes=32-") || r.starts_with("bytes=35-"))
    );
    let temp = tempfile::tempdir().unwrap();
    selection.extract(&archive, temp.path(), &mut ctx)?;
    assert_eq!(&ranges(&server)[before.len()..], ["bytes=35-44"]);
    assert!(!temp.path().join("a").exists());
    assert_eq!(std::fs::read(temp.path().join("b")).unwrap().len(), 64);
    Ok(())
}
