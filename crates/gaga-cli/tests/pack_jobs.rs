use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

fn cli(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_gaga"));
    cmd.current_dir(root)
        .env_clear()
        .env("TMPDIR", root)
        .args(["--jobs-dir", "jobs", "--json"]);
    cmd
}

fn run(root: &Path, args: &[&str]) -> Value {
    let result = cli(root).args(args).output().unwrap();
    assert!(
        result.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&result.stderr)
    );
    serde_json::from_slice(&result.stdout).unwrap()
}

#[test]
fn killed_worker_resumes_in_another_process_without_aws() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/a"), b"saved").unwrap();
    fs::File::create(root.join("src/b"))
        .unwrap()
        .set_len(12 << 20)
        .unwrap();
    let mut child = cli(root)
        .args([
            "--progress",
            "pack",
            "src",
            "-o",
            "test.gga",
            "--resumable",
            "--index",
            "--compression",
            "store",
        ])
        .stderr(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let log = BufReader::new(child.stderr.take().unwrap());
    let mut stopped = false;
    for line in log.lines() {
        if line.unwrap().starts_with("1 entries,") {
            child.kill().unwrap();
            stopped = true;
            break;
        }
    }
    let status = child.wait().unwrap();
    assert!(stopped && !status.success());
    assert!(!root.join("test.gga").exists());
    let job = run(root, &["jobs"]);
    assert_eq!(job["kind"], "pack");
    assert_eq!(job["running"], false);
    assert_eq!(job["completed_entries"], 1);
    let id = job["id"].as_str().unwrap();
    fs::remove_file(root.join("src/a")).unwrap();
    let result = run(root, &["resume", id]);
    assert_eq!(result["entries"], 2);
    assert_eq!(result["id"], id);
    assert!(root.join("test.ggi").is_file());
    run(root, &["verify", "test.gga"]);
    assert_eq!(run(root, &["jobs"])["phase"], "completed");
}

#[test]
fn job_control_works_with_a_library_job_and_no_profile() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("input"), b"data").unwrap();
    let jobs = gaga_app::PackJobs::new(root.join("jobs")).unwrap();
    let id = jobs
        .create_pack(
            &gaga_app::PackOptions::new(root.join("input"), root.join("out.gga")),
            &gaga_app::OperationContext::new(&mut |_| {}),
        )
        .unwrap();
    run(root, &["pause", &id]);
    assert_eq!(run(root, &["jobs"])["pause_requested"], true);
    assert_eq!(run(root, &["cancel", &id])["phase"], "cancelled");
    assert!(!root.join("out.gga").exists());
    let result = run(root, &["pack", "input", "-o", "out.gga", "--resumable"]);
    assert_eq!(result["entries"], 1);
    assert_eq!(result["phase"], "completed");
    assert!(!root.join("out.ggi").exists());
}

#[cfg(not(feature = "s3"))]
#[test]
fn resumable_pack_rejects_s3_before_accessing_aws() {
    let tmp = tempfile::tempdir().unwrap();
    let result = cli(tmp.path())
        .args([
            "pack",
            "input",
            "-o",
            "s3://example/test.gga",
            "--resumable",
        ])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("local destination"));
    assert!(!tmp.path().join("jobs").exists());
}
