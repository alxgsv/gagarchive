//! Test helper for the Python package. It uses only the public Rust APIs to
//! cross-read archives, serves the repository's loopback fixtures and times
//! the workloads of tests/bench.py without Python.

#[path = "../../../tests/support/http.rs"]
#[allow(dead_code)]
mod http;
#[path = "../../../tests/support/s3.rs"]
#[allow(dead_code)]
mod s3;
#[path = "../../../tests/support/upload.rs"]
#[allow(dead_code)]
mod upload;

use gaga_core::{Codec, EntryKind, EntryMetadata, FileSource, Reader, Writer};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::error::Error;
use std::fs::File;
use std::io::{BufRead, BufWriter};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["check", archive] => check(archive, None),
        ["check", archive, index] => check(archive, Some(index)),
        ["write", archive, index] => write(archive, index),
        ["serve-upload"] => serve_upload(),
        ["serve-restore"] => serve_restore(),
        ["serve-http", path] => serve_http(path),
        ["bench", name, dir] => bench(name, dir.as_ref()),
        _ => Err("unknown interop command".into()),
    }
}

/// Validate everything in Rust and print one JSON object per entry.
fn check(archive: &str, index: Option<&str>) -> Result<()> {
    let archive = FileSource::new(File::open(archive)?)?;
    let index = index
        .map(|path| -> Result<_> { Ok(FileSource::new(File::open(path)?)?) })
        .transpose()?;
    let reader = match &index {
        Some(index) => Reader::open_pair(&archive, index, Default::default())?,
        None => Reader::open(&archive, Default::default())?,
    };
    reader.verify()?;
    for entry in reader.entries("")? {
        let entry = entry?;
        let file = entry.kind == EntryKind::File;
        let mut data = Vec::new();
        if file {
            reader.read_to(&entry.path, &mut data)?;
        }
        println!(
            "{}",
            json!({
                "path_hex": hex::encode(&entry.path),
                "kind": if file { "file" } else { "directory" },
                "codec": if entry.codec == Codec::Store { "store" } else { "zstd" },
                "mode": entry.mode, "mtime_ns": entry.mtime_ns,
                "sha256": file.then(|| hex::encode(Sha256::digest(&data))),
            })
        );
    }
    Ok(())
}

fn write(archive: &str, index: &str) -> Result<()> {
    let mut writer = Writer::new(File::create_new(archive)?, Default::default())?;
    let known = EntryMetadata {
        mode: Some(0o640),
        mtime_ns: Some(i64::MAX),
    };
    let unknown = EntryMetadata::default();
    writer.add_file("empty", unknown, Codec::Zstandard, &b""[..])?;
    writer.add_directory("фото", known)?;
    let noise: Vec<u8> = (0u32..100_000)
        .flat_map(|n| Sha256::digest(n.to_le_bytes()))
        .collect();
    writer.add_file("фото/noise", unknown, Codec::Zstandard, &noise[..])?;
    writer.add_file("фото/\u{feff}🪿", known, Codec::Store, &b"goose"[..])?;
    writer.finish_with_index(File::create_new(index)?)?;
    Ok(())
}

fn commands(mut handle: impl FnMut(&[&str]) -> Result<String>) -> Result<()> {
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        println!("{}", handle(&line.split(' ').collect::<Vec<_>>())?);
    }
    Ok(())
}

fn serve_upload() -> Result<()> {
    let server = upload::Server::start();
    println!("{}", server.url());
    let mut barrier: Option<(Receiver<()>, Sender<()>)> = None;
    commands(|words| {
        // A blocked request holds the state lock until it is released.
        match words {
            ["wait"] => {
                let (blocked, _) = barrier.as_ref().ok_or("no barrier")?;
                blocked.recv_timeout(Duration::from_secs(30))?;
                return Ok("ok".into());
            }
            ["release"] => {
                barrier.take().ok_or("no barrier")?.1.send(())?;
                return Ok("ok".into());
            }
            _ => (),
        }
        let mut state = server.state.lock().unwrap();
        match words {
            // Hold the first accepted part before its response is sent.
            ["block"] => {
                let (notify, blocked) = channel();
                let (release, wait) = channel();
                state.part_barrier = Some((notify, wait));
                barrier = Some((blocked, release));
                Ok("ok".into())
            }
            // Hold the response to one part until it is released.
            ["hold", part] => {
                let (notify, blocked) = channel();
                let (release, wait) = channel();
                state.hold_part = Some((part.parse()?, notify, wait));
                barrier = Some((blocked, release));
                Ok("ok".into())
            }
            ["expire", part] => {
                state.expire_part = Some(part.parse()?);
                Ok("ok".into())
            }
            // Reject publication of one key, or of none.
            ["conflict", key @ ..] => {
                state.conflict = key.first().map(ToString::to_string);
                Ok("ok".into())
            }
            ["save", key, path] => {
                let object = state.objects.get(*key).ok_or("missing object")?;
                std::fs::write(path, &object.data)?;
                Ok(object.headers.replace("\r\n", "\\n"))
            }
            ["state"] => {
                let mut objects: Vec<_> = state.objects.keys().collect();
                objects.sort();
                let deleted: Vec<_> = state
                    .events
                    .iter()
                    .filter_map(|event| event.strip_prefix("DELETE "))
                    .collect();
                Ok(
                    json!({"accepted": state.accepted, "objects": objects, "deleted": deleted,
                    "signers": state.signing_keys, "requests": state.events.len()})
                    .to_string(),
                )
            }
            _ => Err("unknown command".into()),
        }
    })
}

fn serve_restore() -> Result<()> {
    let server = s3::Server::start();
    println!("{}", server.url());
    commands(|words| match words {
        ["restored"] => {
            server
                .restored
                .store(true, std::sync::atomic::Ordering::SeqCst);
            Ok("ok".into())
        }
        ["trace"] => {
            let trace = server.trace();
            let trace: Vec<_> = trace
                .iter()
                .map(|r| json!([r.method, r.path, r.principal, r.region, r.restore_xml]))
                .collect();
            Ok(json!(trace).to_string())
        }
        _ => Err("unknown command".into()),
    })
}

fn serve_http(path: &str) -> Result<()> {
    let server = http::Server::start(&std::fs::read(path)?, |_, _| {});
    println!("{}", server.url);
    commands(|_| Ok("ok".into()))
}

/// Each workload matches the function of the same name in tests/bench.py.
fn bench(name: &str, dir: &std::path::Path) -> Result<()> {
    let small = dir.join("small.gga");
    let large = dir.join("large.gga");
    let output = dir.join("rust-output");
    let open = |path: &std::path::Path| -> Result<_> { Ok(FileSource::new(File::open(path)?)?) };
    let start = Instant::now();
    match name {
        "write_small" => {
            let mut writer =
                Writer::new(BufWriter::new(File::create(&output)?), Default::default())?;
            let data = [42; 1024];
            for i in 0..100_000 {
                let path = format!("{i:06}");
                writer.add_file(&path, Default::default(), Codec::Store, &data[..])?;
            }
            writer.finish()?;
        }
        "list" => {
            let source = open(&small)?;
            let reader = Reader::open(&source, Default::default())?;
            let mut bytes = 0;
            for entry in reader.entries("")? {
                bytes += entry?.original_size;
            }
            assert_eq!(bytes, 100_000 * 1024);
        }
        "read_small" => {
            let source = open(&small)?;
            let reader = Reader::open(&source, Default::default())?;
            for i in (0..100_000).step_by(50) {
                let mut data = Vec::new();
                reader.read_to(&format!("{i:06}"), &mut data)?;
                assert_eq!(data.len(), 1024);
            }
        }
        "stream_large" | "stream_large_file_object" => {
            let source = open(&large)?;
            let reader = Reader::open(&source, Default::default())?;
            reader.read_to("large", &mut std::io::sink())?;
        }
        "verify_large" => {
            let source = open(&large)?;
            Reader::open(&source, Default::default())?.verify()?;
        }
        "pack" => {
            let mut report = |_| {};
            let mut ctx = gaga_app::OperationContext::new(&mut report);
            let options = gaga_app::PackOptions::new(dir.join("tree"), &output);
            gaga_app::pack(&options, &mut ctx)?;
        }
        _ => return Err("unknown workload".into()),
    }
    println!("{}", start.elapsed().as_secs_f64());
    let _ = std::fs::remove_file(output);
    Ok(())
}
