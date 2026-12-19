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
