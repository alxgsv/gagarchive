#![cfg(feature = "s3")]
#[path = "../../../tests/support/upload.rs"]
mod fixture;

use fixture::Server;
use serde_json::Value;
use std::process::Command;

#[test]
fn first_backup_with_a_workload_role_and_offline_index() {
    let server = Server::start();
    server.state.lock().unwrap().role_key = Some("BACKUP");
    let root = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let result = Command::new(env!("CARGO_BIN_EXE_gaga"))
            .env_clear()
            .current_dir(root.path())
            .env("HOME", root.path())
            .env("TMPDIR", root.path())
            .env("AWS_EC2_METADATA_DISABLED", "true")
            .env(
                "AWS_CONTAINER_CREDENTIALS_FULL_URI",
                format!("{}/role", server.url()),
            )
            .env("AWS_ENDPOINT_URL", server.url())
            .env("AWS_MAX_ATTEMPTS", "1")
            .args(["--region", "eu-west-1"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    let archive = "s3://photos/archives/check.gga";
    let index = "s3://photos/archives/check.ggi";
    let discover = ["objects", "s3://photos/archives/", "--indexes-only"];
    assert!(run(&discover).is_empty());
    std::fs::create_dir(root.path().join("input")).unwrap();
    let original = b"My first archive\n";
    std::fs::write(root.path().join("input/hello.txt"), original).unwrap();
    let pack = |mode| {
        run(&[
            "pack",
            "./input",
            "-o",
            archive,
            "--storage-class",
            "STANDARD",
            mode,
        ])
    };
    let requests_before = server.state.lock().unwrap().events.len();
    pack("--dry-run");
    assert_eq!(server.state.lock().unwrap().events.len(), requests_before);
    assert!(server.state.lock().unwrap().objects.is_empty());
    pack("--resumable");
    assert_eq!(run(&discover).trim(), index);
    assert_eq!(run(&["ls", index, "*.txt"]).trim(), "hello.txt");
    let status: Value = serde_json::from_str(&run(&["status", archive, "--json"])).unwrap();
    assert_eq!(status["available"], true);
    run(&["index", archive, "-o", "./offline.ggi"]);
    let offline = Command::new(env!("CARGO_BIN_EXE_gaga"))
        .env_clear()
        .current_dir(root.path())
        .args(["ls", "./offline.ggi"])
        .output()
        .unwrap();
    assert!(offline.status.success());
    assert_eq!(offline.stdout, b"hello.txt\n");
    run(&[
        "extract",
        archive,
        "--index-url",
        index,
        "--literal",
        "hello.txt",
        "-o",
        "./restored",
    ]);
    assert_eq!(
        std::fs::read(root.path().join("restored/hello.txt")).unwrap(),
        original
    );
    let state = server.state.lock().unwrap();
    assert_eq!(state.objects.len(), 2);
    assert!(state.signing_keys.iter().all(|key| key == "BACKUP"));
    assert_eq!(
        std::fs::read(root.path().join("offline.ggi")).unwrap(),
        state.objects["archives/check.ggi"].data
    );
}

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
    restart_after_kill(false)
}

#[test]
fn killed_direct_pack_resumes_with_rotated_credentials_without_original_input() {
    restart_after_kill(true)
}

fn restart_after_kill(direct: bool) {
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
    let args: &[&str] = if direct {
        &[
            "pack",
            "--resumable",
            "test.gga",
            "-o",
            "s3://photos/test.gga",
        ]
    } else {
        &["upload", "--resumable", "test.gga", "s3://photos/"]
    };
    let mut child = cli()
        .args(args)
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
    let pending = std::fs::read(dir.join("part")).unwrap();
    if direct {
        assert_eq!(job["kind"], "s3-pack");
        assert_eq!(job["phase"], "staging");
        assert!(pending.ends_with(&std::fs::read(dir.join("index.stage")).unwrap()));
    } else {
        assert_eq!(pending, bytes);
    }
    assert!(
        server
            .state
            .lock()
            .unwrap()
            .signing_keys
            .iter()
            .all(|s| s == "TEST")
    );
    assert!(
        !String::from_utf8_lossy(&std::fs::read(dir.join("job.sqlite")).unwrap())
            .contains("test-only-credential")
    );
    std::fs::remove_file(path).unwrap();
    let result = cli()
        .env("AWS_ACCESS_KEY_ID", "ROTATED")
        .env("AWS_SECRET_ACCESS_KEY", "new-fixture-secret")
        .args(["resume", id])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!dir.join("part").exists());
    let state = server.state.lock().unwrap();
    assert_eq!(state.objects["test.gga"].data, pending);
    assert!(
        state.objects["test.gga"]
            .data
            .ends_with(&state.objects["test.ggi"].data)
    );
    assert_eq!(state.signing_keys.last().unwrap(), "ROTATED");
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

#[test]
fn direct_pack_of_current_directory_rejects_a_symlink_swap_on_resume() {
    for source in [".", "./"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let src = root.join("source");
        let server = Server::start();
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("file"), b"original").unwrap();
        let cli = || {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_gaga"));
            cmd.env_clear()
                .current_dir(root)
                .env("TMPDIR", root)
                .env("HOME", root)
                .env("GAGA_JOBS_DIR", root.join("jobs"))
                .env("AWS_REGION", "us-east-1")
                .env("AWS_ACCESS_KEY_ID", "TEST")
                .env("AWS_SECRET_ACCESS_KEY", "fixture")
                .env("AWS_MAX_ATTEMPTS", "1")
                .env("AWS_ENDPOINT_URL", server.url())
                .arg("--json");
            cmd
        };
        // Leave a durable job before any entries have been encoded.
        server.state.lock().unwrap().deny_index_head = true;
        let first = cli()
            .current_dir(&src)
            .args([
                "pack",
                source,
                "-o",
                "s3://photos/current.gga",
                "--resumable",
            ])
            .output()
            .unwrap();
        assert!(!first.status.success());
        server.state.lock().unwrap().deny_index_head = false;
        let listing = cli().arg("jobs").output().unwrap();
        let job: Value = serde_json::from_slice(&listing.stdout).unwrap();
        assert_eq!(job["phase"], "writing");
        let id = job["id"].as_str().unwrap();
        // Keep the file's identity unchanged so only O_NOFOLLOW can catch this.
        std::fs::rename(&src, root.join("moved")).unwrap();
        std::os::unix::fs::symlink("moved", &src).unwrap();
        let resumed = cli().args(["resume", id]).output().unwrap();
        assert_eq!(resumed.status.code(), Some(8), "{source}: {resumed:?}");
        assert!(server.state.lock().unwrap().accepted.is_empty());
        assert!(
            cli()
                .args(["cancel", id])
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
fn recover_index_from_a_legacy_versioned_stage_on_a_new_host() {
    let server = Server::start();
    let host = tempfile::tempdir().unwrap();
    let run = |root: &std::path::Path, args: &[&str], code: i32| {
        let result = Command::new(env!("CARGO_BIN_EXE_gaga"))
            .env_clear()
            .current_dir(root)
            .env("TMPDIR", root)
            .env("HOME", root)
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
        result.stdout
    };
    std::fs::write(host.path().join("file"), b"content").unwrap();
    server.state.lock().unwrap().conflict = Some("archive.2026.ggi".into());
    run(
        host.path(),
        &["pack", "file", "-o", "s3://photos/archive.2026.gga"],
        7,
    );
    drop(host);
    let uri = {
        let mut state = server.state.lock().unwrap();
        state.conflict = None;
        let (key, obj) = state
            .objects
            .iter_mut()
            .find(|(key, _)| key.ends_with("index.stage"))
            .unwrap();
        // Simulate a stage written before the archive composite was recorded.
        obj.headers = obj
            .headers
            .lines()
            .filter(|line| !line.starts_with("x-amz-meta-gagarchive-archive-composite-sha256:"))
            .map(|line| format!("{line}\r\n"))
            .collect();
        obj.headers.push_str("x-amz-version-id: pinned\r\n");
        format!("s3://photos/{key}")
    };
    let next = tempfile::tempdir().unwrap();
    run(
        next.path(),
        &["recover-index", &uri, "--max-entries", "0"],
        6,
    );
    let output = run(next.path(), &["recover-index", &uri, "--work-dir", "."], 0);
    let report: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(report["archive"], "s3://photos/archive.2026.gga");
    assert_eq!(report["index"], "s3://photos/archive.2026.ggi");
    assert_eq!(report["already_published"], false);
    assert_eq!(next.path().read_dir().unwrap().count(), 0);
    let state = server.state.lock().unwrap();
    assert_eq!(state.objects.len(), 2);
    assert!(
        state.objects["archive.2026.gga"]
            .data
            .ends_with(&state.objects["archive.2026.ggi"].data)
    );
}

#[test]
fn expired_session_resumes_with_rotated_container_role() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    let jobs = root.path().join("jobs");
    let run = |args: &[&str], code: i32| {
        let result = Command::new(env!("CARGO_BIN_EXE_gaga"))
            .env_clear()
            .current_dir(root.path())
            .env("TMPDIR", root.path())
            .env("GAGA_JOBS_DIR", &jobs)
            .env("AWS_REGION", "us-east-1")
            .env("AWS_EC2_METADATA_DISABLED", "true")
            .env(
                "AWS_CONTAINER_CREDENTIALS_FULL_URI",
                format!("{}/role", server.url()),
            )
            .env("AWS_MAX_ATTEMPTS", "1")
            .env("AWS_ENDPOINT_URL", server.url())
            .arg("--json")
            .args(args)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(code), "{args:?} {stderr}");
        assert!(!stderr.contains("fixtureOnly"));
        if code == 0 {
            serde_json::from_slice(&result.stdout).unwrap()
        } else {
            assert!(stderr.contains("AWS session expired"), "{stderr}");
            Value::Null
        }
    };
    {
        let mut state = server.state.lock().unwrap();
        state.role_key = Some("FIRSTROLE");
        state.expire_part = Some(1);
    }
    let source = root.path().join("note");
    std::fs::write(&source, "hello").unwrap();
    run(
        &[
            "pack",
            "note",
            "-o",
            "s3://photos/session.gga",
            "--resumable",
        ],
        10,
    );
    let job = run(&["jobs"], 0);
    let id = job["id"].as_str().unwrap();
    assert_eq!(job["confirmed_bytes"], 0);
    assert_eq!(job["phase"], "staging");
    let dir = jobs.join(format!(".gaga-upload-{id}"));
    let pending = std::fs::read(dir.join("part")).unwrap();
    let index = std::fs::read(dir.join("index.stage")).unwrap();
    let journal = std::fs::read(dir.join("job.sqlite")).unwrap();
    for secret in ["FIRSTROLE", "fixtureOnlyToken", "fixtureOnlySecret"] {
        assert!(
            !journal
                .windows(secret.len())
                .any(|s| s == secret.as_bytes())
        );
    }
    {
        let mut state = server.state.lock().unwrap();
        assert!(state.accepted.is_empty());
        assert!(!state.signing_keys.is_empty());
        assert!(state.signing_keys.iter().all(|s| s == "FIRSTROLE"));
        state.signing_keys.clear();
        state.role_key = Some("RENEWED");
    }
    std::fs::remove_file(source).unwrap();
    assert_eq!(run(&["resume", id], 0)["source_bytes_read"], 0);
    let state = server.state.lock().unwrap();
    assert!(!state.signing_keys.is_empty());
    assert!(state.signing_keys.iter().all(|s| s == "RENEWED"));
    assert_eq!(state.objects["session.gga"].data, pending);
    assert_eq!(state.objects["session.ggi"].data, index);
}
