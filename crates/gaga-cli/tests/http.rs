#![cfg(feature = "http")]

#[path = "../../../tests/support/http.rs"]
mod http_fixture;

use gaga_app::{ArchiveOptions, ExtractOptions, HttpSource, OperationContext};
use http_fixture::Server;
use std::path::Path;
use std::process::Command;

const SINGLE: &[u8] = include_bytes!("../../../tests/vectors/single.gga");
const INDEX: &[u8] = include_bytes!("../../../tests/vectors/single.ggi");

fn cli(directory: &Path, args: &[&str], code: i32) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_gaga"))
        .current_dir(directory)
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stderr.contains("private123") && !stdout.contains("private123"));
    assert_eq!(output.status.code(), Some(code), "{stderr}");
    stdout
}

#[test]
fn cli_and_api_fetch_the_same_ranges_and_recover_the_same_bytes() {
    let job = tempfile::tempdir().unwrap();
    let origin = Server::start(SINGLE, |_, _| {});
    let archive = ArchiveOptions::http(HttpSource::open(&origin.url).unwrap(), None);
    let mut options = ExtractOptions::from_archive(archive);
    options.path = Some("a".into());
    options.destination = job.path().join("library");
    gaga_app::extract(&options, &mut OperationContext::new(&mut |_| {})).unwrap();
    let trace = origin.requests();
    assert_eq!(trace.len(), 5);
    cli(job.path(), &["extract", &origin.url, "a", "-o", "cli"], 0);
    assert_eq!(&origin.requests()[trace.len()..], trace);
    assert_eq!(
        std::fs::read(job.path().join("cli/a")).unwrap(),
        std::fs::read(job.path().join("library/a")).unwrap()
    );
    cli(job.path(), &["ls", &origin.url, "missing"], 3);
}

#[test]
fn cli_supports_standalone_index_explicit_pair_and_local_index_copy() {
    let job = tempfile::tempdir().unwrap();
    let data = Server::start(SINGLE, |_, _| {});
    let index = Server::start(INDEX, |_, _| {});
    assert_eq!(cli(job.path(), &["ls", &index.url], 0), "a\n");
    assert!(data.requests().is_empty());
    cli(
        job.path(),
        &["extract", &data.url, "a", "--index-url", &index.url],
        0,
    );
    assert_eq!(std::fs::read(job.path().join("a")).unwrap(), b"abc");
    assert_eq!(data.requests().len(), 3);
    cli(
        job.path(),
        &["verify", &data.url, "--index-url", &index.url],
        0,
    );
    cli(job.path(), &["index", &data.url, "-o", "copy.ggi"], 0);
    assert_eq!(std::fs::read(job.path().join("copy.ggi")).unwrap(), INDEX);
}

#[test]
fn errors_hide_signed_urls_and_never_publish_changed_data() {
    let job = tempfile::tempdir().unwrap();
    let missing = Server::start(SINGLE, |_, r| r.status = 404);
    cli(job.path(), &["ls", &missing.url], 1);
    let changed = Server::start(SINGLE, |n, r| {
        if n == 4 {
            r.status = 412;
        }
    });
    cli(job.path(), &["extract", &changed.url, "a"], 8);
    assert_eq!(std::fs::read_dir(job.path()).unwrap().count(), 0);
    cli(job.path(), &["ls", "https://name:private123@host/file"], 5);
}

#[test]
fn malformed_cli_invocation_does_not_print_a_signed_url() {
    let job = tempfile::tempdir().unwrap();
    cli(
        job.path(),
        &[
            "ls",
            "archive",
            "path",
            "https://example.invalid/?signature=private123",
        ],
        2,
    );
}
