#![cfg(feature = "s3")]
#[path = "../../../tests/support/upload.rs"]
mod fixture;

use fixture::Server;
use serde_json::Value;
use std::process::Command;

#[test]
fn cli_plans_then_packs_and_uploads_without_overwrite() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code: i32| {
        let result = Command::new(env!("CARGO_BIN_EXE_gaga"))
            .env_clear()
            .current_dir(root.path())
            .env("TMPDIR", root.path())
            .env("HOME", root.path())
            .env("AWS_REGION", "us-east-1")
            .env("AWS_ACCESS_KEY_ID", "TEST")
            .env("AWS_SECRET_ACCESS_KEY", "fixture")
            .env("AWS_MAX_ATTEMPTS", "1")
            .env("AWS_ENDPOINT_URL", server.url())
            .arg("--json")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            result.status.code(),
            Some(code),
            "{args:?} {}",
            String::from_utf8_lossy(&result.stderr)
        );
        if code == 0 {
            serde_json::from_slice(&result.stdout).unwrap()
        } else {
            Value::Null
        }
    };
    std::fs::write(root.path().join("note"), "abc").unwrap();
    std::fs::write(
        root.path().join("a.gga"),
        include_bytes!("../../../tests/vectors/single.gga"),
    )
    .unwrap();
    let plan = run(
        &["pack", "note", "-o", "s3://photos/note.gga", "--dry-run"],
        0,
    );
    assert_eq!(plan["index"], "s3://photos/note.ggi");
    assert_eq!(plan["storage_class"], "DEEP_ARCHIVE");
    assert!(server.state.lock().unwrap().events.is_empty());
    let result = run(
        &[
            "pack",
            "note",
            "-o",
            "s3://photos/note.gga",
            "--storage-class",
            "STANDARD",
        ],
        0,
    );
    assert_eq!(result["parts"], 1);
    let upload = ["upload", "a.gga", "s3://photos/backup/"];
    assert_eq!(run(&upload, 0)["archive"], "s3://photos/backup/a.gga");
    run(&upload, 7);
    let state = server.state.lock().unwrap();
    assert!(state.objects["note.gga"].headers.contains("STANDARD"));
    assert!(
        state.objects["backup/a.gga"]
            .headers
            .contains("DEEP_ARCHIVE")
    );
    assert_eq!(state.objects.len(), 4);
}

#[test]
fn remote_upload_input_error_identifies_the_source() {
    for source in ["https://example.invalid/in.gga", "s3://photos/in.gga"] {
        let result = Command::new(env!("CARGO_BIN_EXE_gaga"))
            .env_clear()
            .args(["upload", source, "s3://photos/out.gga"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(5));
        assert!(String::from_utf8_lossy(&result.stderr).contains("local archive"));
    }
}

#[test]
fn fresh_process_recovers_job_after_a_lost_response() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code: i32| {
        let result = Command::new(env!("CARGO_BIN_EXE_gaga"))
            .env_clear()
            .current_dir(root.path())
            .env("TMPDIR", root.path())
            .env("HOME", root.path())
            .env("GAGA_JOBS_DIR", root.path().join("jobs"))
            .env("AWS_REGION", "us-east-1")
            .env("AWS_ACCESS_KEY_ID", "TEST")
            .env("AWS_SECRET_ACCESS_KEY", "fixture")
            .env("AWS_MAX_ATTEMPTS", "1")
            .env("AWS_ENDPOINT_URL", server.url())
            .arg("--json")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            result.status.code(),
            Some(code),
            "{args:?} {}",
            String::from_utf8_lossy(&result.stderr)
        );
        if code == 0 {
            serde_json::from_slice(&result.stdout).unwrap()
        } else {
            Value::Null
        }
    };
    let path = root.path().join("tiny.gga");
    std::fs::write(&path, include_bytes!("../../../tests/vectors/single.gga")).unwrap();
    server.state.lock().unwrap().lose_response = Some("tiny.gga".into());
    run(&["upload", "--resumable", "tiny.gga", "s3://photos/"], 1);
    let job = run(&["jobs"], 0);
    let id = job["id"].as_str().unwrap();
    assert_eq!(job["phase"], "completing");
    assert_eq!(job["running"], false);
    std::fs::remove_file(path).unwrap();
    run(&["pause", id], 0);
    let result = run(&["resume", id], 0);
    assert_eq!(result["source_bytes_read"], 0);
    assert_eq!(run(&["jobs"], 0)["phase"], "completed");
    assert_eq!(run(&["cancel", id], 0)["phase"], "completed");
    let state = server.state.lock().unwrap();
    assert_eq!(state.objects.len(), 2);
    assert_eq!(
        state.objects["tiny.ggi"].data,
        include_bytes!("../../../tests/vectors/single.ggi")
    );
}

#[test]
fn killed_worker_replays_spooled_part_without_the_original_file() {
    use std::process::Stdio;
    use std::sync::mpsc::channel;
    use std::time::Duration;
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    let cli = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_gaga"));
        cmd.env_clear()
            .current_dir(root.path())
            .env("TMPDIR", root.path())
            .env("HOME", root.path())
            .env("AWS_REGION", "us-east-1")
            .env("AWS_ACCESS_KEY_ID", "TEST")
            .env("AWS_SECRET_ACCESS_KEY", "test-only-credential")
            .env("AWS_MAX_ATTEMPTS", "1")
            .env("AWS_ENDPOINT_URL", server.url())
            .arg("--json");
        cmd
    };
    let path = root.path().join("test.gga");
    let bytes = include_bytes!("../../../tests/vectors/single.gga");
    std::fs::write(&path, bytes).unwrap();
    let (notify, ready) = channel();
    let (release, wait) = channel();
    server.state.lock().unwrap().part_barrier = Some((notify, wait));
    let mut child = cli()
        .args(["upload", "--resumable", "test.gga", "s3://photos/"])
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let accepted = ready.recv_timeout(Duration::from_secs(15));
    let _ = child.kill();
    let result = child.wait_with_output().unwrap();
    release.send(()).unwrap();
    assert!(accepted.is_ok(), "{:?}", result.stderr);
    let listed = cli().arg("jobs").output().unwrap();
    let job: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(job["confirmed_bytes"], 0);
    assert_eq!(job["running"], false);
    let id = job["id"].as_str().unwrap();
    let dir = root
        .path()
        .join(format!(".local/state/gaga/jobs/.gaga-upload-{id}"));
    assert_eq!(std::fs::read(dir.join("part")).unwrap(), bytes);
    assert!(
        !String::from_utf8_lossy(&std::fs::read(dir.join("job.sqlite")).unwrap())
            .contains("test-only-credential")
    );
    std::fs::remove_file(path).unwrap();
    let result = cli().args(["resume", id]).output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!dir.join("part").exists());
    let state = server.state.lock().unwrap();
    assert_eq!(state.objects["test.gga"].data, bytes);
    assert_eq!(
        state
            .accepted
            .iter()
            .filter(|(key, _)| key == "test.gga")
            .count(),
        2
    );
}

#[test]
fn empty_home_requires_an_explicit_workspace() {
    let root = tempfile::tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_gaga"))
        .env_clear()
        .env("HOME", "")
        .current_dir(root.path())
        .arg("jobs")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&result.stderr).contains("--jobs-dir"));
    assert!(!root.path().join(".local").exists());
}
