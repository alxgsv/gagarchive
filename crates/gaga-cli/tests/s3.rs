#![cfg(feature = "s3")]
#[path = "../../../tests/support/s3.rs"]
mod fixture;

use fixture::Server;
use std::path::Path;
use std::process::{Command, Stdio};

fn command(server: &Server, root: &Path) -> Command {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_gaga"));
    cli.env_clear()
        .current_dir(root)
        .stdin(Stdio::null())
        .env("TMPDIR", root)
        .env("HOME", root)
        .env("AWS_SHARED_CREDENTIALS_FILE", root.join("credentials"))
        .env("AWS_CONFIG_FILE", root.join("config"))
        .env("AWS_LOGIN_CACHE_DIRECTORY", root.join("login"))
        .env("AWS_EC2_METADATA_DISABLED", "true")
        .env("AWS_REGION", "us-west-2")
        .env("AWS_MAX_ATTEMPTS", "1")
        .env("AWS_ENDPOINT_URL", server.url());
    cli
}

fn env_keys(command: &mut Command) -> &mut Command {
    command
        .env("AWS_ACCESS_KEY_ID", "ENVKEY")
        .env("AWS_SECRET_ACCESS_KEY", "fixtureOnlySecret")
}

fn run(command: &mut Command, args: &[&str], expected: i32) -> String {
    let output = command.args(args).output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    for s in [&stdout, &stderr] {
        assert!(
            !s.contains("fixtureOnly") && !s.contains("Authorization") && !s.contains("ENVKEY")
        );
    }
    assert_eq!(output.status.code(), Some(expected), "{args:?} {stderr}");
    if expected == 0 { stdout } else { stderr }
}

#[test]
fn automatic_role_works_without_home_or_aws_cli() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    let out = run(
        command(&server, root.path()).env_remove("HOME").env(
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
            format!("{}/role", server.url()),
        ),
        &["ls", "s3://photos/album.ggi"],
        0,
    );
    assert_eq!(out, "a\n");
    let trace = server.trace();
    assert_eq!(trace[0].path, "/role");
    assert_eq!(trace.len(), 4);
    for request in &trace[1..] {
        assert_eq!(request.principal, "ROLEKEY");
        assert_eq!(request.method, "GET");
        assert!(request.path.contains("album.ggi"));
    }
}

#[test]
fn explicit_profile_never_falls_through_to_environment_and_region_can_be_overridden() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("credentials"),
        "[backup]\naws_access_key_id=PROFILEKEY\naws_secret_access_key=fixtureOnlySecret\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("config"),
        "[profile backup]\nregion=us-east-2\n",
    )
    .unwrap();
    let mut explicit = command(&server, root.path());
    let args = [
        "ls",
        "s3://photos/album.ggi",
        "--profile",
        "backup",
        "--region",
        "eu-west-1",
    ];
    run(env_keys(&mut explicit), &args, 0);
    let trace = server.trace();
    assert_eq!(trace[0].principal, "PROFILEKEY");
    assert_eq!(trace[0].region, "eu-west-1");
    let mut automatic = command(&server, root.path());
    run(
        env_keys(&mut automatic).env("AWS_PROFILE", "backup"),
        &args[..2],
        0,
    );
    let requests = server.trace();
    assert_eq!(requests[trace.len()].principal, "ENVKEY");
    assert_eq!(requests[trace.len()].region, "us-west-2");
    let missing = run(
        env_keys(&mut command(&server, root.path())),
        &["ls", "s3://photos/album.ggi", "--profile", "absent"],
        9,
    );
    assert!(missing.contains("profile"));
    assert_eq!(server.trace().len(), requests.len());
}

#[test]
fn missing_identity_and_region_are_actionable_without_prompting() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    let args = ["ls", "s3://photos/album.ggi"];
    assert!(run(&mut command(&server, root.path()), &args, 9).contains("aws login"));
    assert!(
        run(
            command(&server, root.path()).env_remove("AWS_REGION"),
            &args,
            12
        )
        .contains("--region")
    );
    std::fs::write(root.path().join("config"),"[profile console]\nlogin_session = arn:aws:iam::123456789012:user/test\n[profile corp]\nsso_start_url = https://example.invalid/start\nsso_region=us-east-1\nsso_account_id=123456789012\nsso_role_name=Test\n").unwrap();
    for profile in ["console", "corp"] {
        let message = run(
            env_keys(&mut command(&server, root.path())),
            &["ls", "s3://photos/album.ggi", "--profile", profile],
            9,
        );
        assert!(message.contains("aws login") && message.contains("aws sso login"));
    }
    assert!(server.trace().is_empty());
}

#[test]
fn identity_metadata_listing_and_extraction_are_distinct_operations() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    let invoke =
        |args: &[&str], code| run(env_keys(&mut command(&server, root.path())), args, code);
    assert!(invoke(&["whoami", "--json"], 0).contains("assumed-role/Backup/host"));
    assert!(invoke(&["head", "s3://photos/cold.gga", "--json"], 0).contains("DEEP_ARCHIVE"));
    assert_eq!(
        invoke(&["objects", "s3://photos/photos/", "--indexes-only"], 0),
        "s3://photos/photos/nested/two.ggi\n"
    );
    invoke(
        &[
            "extract",
            "s3://photos/album.gga",
            "a",
            "--index-url",
            "s3://photos/album.ggi",
        ],
        0,
    );
    assert_eq!(std::fs::read(root.path().join("a")).unwrap(), b"abc");
    for (name, code) in [
        ("expired", 10),
        ("denied", 11),
        ("cold", 13),
        ("changed", 8),
    ] {
        invoke(&["ls", &format!("s3://photos/{name}.gga")], code);
    }
    assert_eq!(
        server.trace().iter().filter(|r| r.method == "POST").count(),
        1
    );
}

#[test]
fn local_commands_ignore_aws_configuration_and_make_no_requests() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a"), "abc").unwrap();
    for args in [vec!["pack", "a", "-o", "a.gga"], vec!["verify", "a.gga"]] {
        run(
            command(&server, root.path())
                .env_remove("AWS_REGION")
                .env(
                    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
                    format!("{}/role", server.url()),
                )
                .arg("--profile")
                .arg("missing"),
            &args,
            0,
        );
    }
    assert!(server.trace().is_empty());
}

#[test]
fn automatic_ec2_role_uses_imdsv2_without_a_profile() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    run(
        command(&server, root.path())
            .env_remove("HOME")
            .env("AWS_EC2_METADATA_DISABLED", "false")
            .env("AWS_EC2_METADATA_SERVICE_ENDPOINT", server.url()),
        &["ls", "s3://photos/album.ggi"],
        0,
    );
    let trace = server.trace();
    assert_eq!(trace[0].path, "/latest/api/token");
    assert_eq!(trace.last().unwrap().principal, "ROLEKEY");
}

#[test]
fn web_identity_exchanges_projected_token_with_test_sts() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("web-token");
    std::fs::write(&file, "fixtureOnlyProjectedToken").unwrap();
    run(
        command(&server, root.path())
            .env_remove("HOME")
            .env("AWS_WEB_IDENTITY_TOKEN_FILE", &file)
            .env("AWS_ROLE_ARN", "arn:aws:iam::123456789012:role/backup")
            .env("AWS_ENDPOINT_URL_STS", server.url()),
        &["ls", "s3://photos/album.ggi"],
        0,
    );
    let trace = server.trace();
    assert_eq!(trace[0].principal, "web");
    assert_eq!(trace.last().unwrap().principal, "WEBKEY");
}

#[test]
fn sdk_reads_existing_login_and_identity_center_sessions() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("config"),"[profile console]\nlogin_session = arn:aws:iam::123456789012:user/test\n[profile corp]\nsso_start_url = https://example.invalid/start\nsso_region=us-east-1\nsso_account_id=123456789012\nsso_role_name=Test\n").unwrap();
    let login = root.path().join("login");
    std::fs::create_dir(&login).unwrap();
    // SDK cache names are hashes of the fixture login ARN and SSO start URL.
    std::fs::write(login.join("e966c749d7184c033661a9be5f6ffb76c392810e2c19e60c327801d171bd98b8.json"),
        br#"{"accessToken":{"accessKeyId":"LOGINKEY","secretAccessKey":"fixtureOnlySecret","sessionToken":"fixtureOnlyToken","accountId":"123456789012","expiresAt":"2099-01-01T00:00:00Z"},"clientId":"fixture","dpopKey":"fixtureOnly","refreshToken":"fixtureOnly"}"#).unwrap();
    sso_cache(root.path());
    for (profile, key) in [("console", "LOGINKEY"), ("corp", "SSOKEY")] {
        run(
            env_keys(&mut command(&server, root.path())).env("AWS_ENDPOINT_URL_SSO", server.url()),
            &["ls", "s3://photos/album.ggi", "--profile", profile],
            0,
        );
        assert_eq!(server.trace().last().unwrap().principal, key);
    }
}

#[test]
fn object_keys_checked_before_resolving_credentials_or_opening_archive() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    for args in [
        ["head", "s3://photos"],
        ["ls", "s3://photos/"],
        ["status", "s3://photos/album.ggi"],
        ["restore", "s3://photos/album.ggi"],
    ] {
        run(
            command(&server, root.path()).env_remove("AWS_REGION"),
            &args,
            5,
        );
    }
    run(
        env_keys(&mut command(&server, root.path())),
        &[
            "extract",
            "s3://photos/a.gga",
            "a",
            "--index-url",
            "s3://photos/",
        ],
        5,
    );
    assert!(server.trace().is_empty());
}

fn sso_cache(root: &Path) {
    let sso = root.join(".aws/sso/cache");
    std::fs::create_dir_all(&sso).unwrap();
    std::fs::write(sso.join("1a456e1a50f672d76dbb7e005eadd369d967380a.json"),
        br#"{"accessToken":"fixtureOnlyToken","expiresAt":"2099-01-01T00:00:00Z","region":"us-east-1","startUrl":"https://example.invalid/start"}"#).unwrap();
}

#[test]
fn setup_guide_switches_sso_roles_before_restore_submission() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    sso_cache(root.path());
    let config = [("backup", "GagaDaily"), ("backup-restore", "GagaRestore")]
        .map(|(name, role)| format!("[profile {name}]\nsso_start_url=https://example.invalid/start\nsso_region=us-east-1\nsso_account_id=123456789012\nsso_role_name={role}\n"))
        .concat();
    std::fs::write(root.path().join("config"), config).unwrap();

    // Follow the guide's profile assignments without executing Markdown as a script.
    let mut profile = "";
    let mut preview = false;
    for line in include_str!("../../../docs/aws-setup.md").lines() {
        if let Some(name) = line.strip_prefix("profile=") {
            profile = name;
        } else if line.starts_with("gaga_backup restore ") {
            let mut cli = command(&server, root.path());
            cli.env("AWS_ENDPOINT_URL_SSO", server.url()).args([
                "--profile",
                profile,
                "restore",
                "s3://photos/lifecycle.gga",
            ]);
            if line.contains("--dry-run") {
                run(&mut cli, &["--dry-run"], 0);
                assert_eq!(server.trace().last().unwrap().principal, "SSOKEY");
                assert!(server.trace().iter().all(|r| r.restore_xml.is_none()));
                preview = true;
            } else {
                assert!(preview);
                run(&mut cli, &[], 0);
                break;
            }
        }
    }
    let trace = server.trace();
    let posts: Vec<_> = trace.iter().filter(|r| r.restore_xml.is_some()).collect();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].principal, "RESTOREKEY");
}

#[test]
fn explicit_profile_respects_retry_limit_during_sso_lookup() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    sso_cache(root.path());
    std::fs::write(root.path().join("config"),"[profile corp]\nsso_start_url=https://example.invalid/start\nsso_region=us-east-1\nsso_account_id=123456789012\nsso_role_name=RetryRole\n").unwrap();
    run(
        command(&server, root.path()).env("AWS_ENDPOINT_URL_SSO", server.url()),
        &["ls", "s3://photos/a.ggi", "--profile", "corp"],
        9,
    );
    assert_eq!(server.trace().len(), 1);
}

#[test]
fn restore_and_extract_across_sessions_without_a_local_job_or_index() {
    let server = Server::start();
    let first = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let archive = "s3://photos/lifecycle.gga";
    let invoke = |root: &Path, key: &str, args: &[&str]| {
        let stdout = run(
            env_keys(&mut command(&server, root))
                .env("AWS_ACCESS_KEY_ID", key)
                .arg("--json"),
            args,
            0,
        );
        serde_json::from_str::<serde_json::Value>(&stdout).unwrap()
    };
    let plan = invoke(first.path(), "FIRST", &["restore", archive, "--dry-run"]);
    assert_eq!(plan["restore_bytes"], 301);
    assert_eq!(plan["state_before"], "cold");
    assert_eq!(plan["action"], "would_request");
    assert_eq!(plan["tier"], "bulk");
    assert_eq!(plan["days"], 1);
    assert_eq!(server.trace().len(), 1);
    assert_eq!(server.trace()[0].method, "HEAD");
    assert_eq!(
        invoke(first.path(), "FIRST", &["restore", archive, "--days", "7"])["action"],
        "accepted"
    );
    drop(first);
    let root = other.path();
    run(
        env_keys(&mut command(&server, root)).env("AWS_ACCESS_KEY_ID", "EXPIRED"),
        &["extract", archive, "a", "-o", "out"],
        10,
    );
    let pending = invoke(
        root,
        "RENEWED",
        &["status", archive, "--version-id", "original"],
    );
    assert_eq!(pending["state"], "restoring");
    assert_eq!(pending["available"], false);
    assert_eq!(
        invoke(root, "RENEWED", &["restore", archive])["action"],
        "already_in_progress"
    );
    assert!(
        server
            .trace()
            .iter()
            .filter(|r| r.method == "GET")
            .all(|r| r.principal == "EXPIRED")
    );
    run(
        env_keys(&mut command(&server, root)),
        &["extract", archive, "*", "-o", "out"],
        13,
    );
    assert!(!root.join("out").exists());
    server
        .restored
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let ready = invoke(root, "RENEWED", &["status", archive]);
    assert_eq!(ready["available"], true);
    assert_eq!(ready["state"], "restored");
    assert!(ready["expires_at"].as_str().unwrap().contains("2099"));
    let result = invoke(
        root,
        "RENEWED",
        &[
            "extract",
            archive,
            "**/a",
            "a",
            "--version-id",
            "original",
            "-o",
            "out",
        ],
    );
    assert_eq!(result["entries"], 1);
    assert_eq!(std::fs::read(root.join("out/a")).unwrap(), b"abc");
    assert!(!root.join(".local/state/gaga/jobs").exists());
    let trace = server.trace();
    assert!(
        trace
            .iter()
            .all(|r| r.path.starts_with("/photos/lifecycle.gga"))
    );
    let posts: Vec<_> = trace.iter().filter(|r| r.method == "POST").collect();
    assert_eq!(posts.len(), 1);
    let xml = posts[0].restore_xml.as_ref().unwrap();
    assert!(xml.contains("<Days>7</Days>") && xml.contains("<Tier>Bulk</Tier>"));
    let reads: Vec<_> = trace
        .iter()
        .filter(|r| r.method == "GET" && r.principal == "RENEWED")
        .collect();
    assert!(!reads.is_empty());
    assert!(
        reads
            .iter()
            .all(|r| r.range.is_some() && r.path.contains("versionId=original"))
    );
    assert_eq!(
        reads
            .iter()
            .filter(|r| r.range.as_deref() == Some("bytes=32-34"))
            .count(),
        1
    );
}

#[test]
fn invalid_restore_arguments_never_submit_requests() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    for args in [
        vec!["restore", "s3://photos/lifecycle.gga", "a"],
        vec!["restore", "s3://photos/lifecycle.gga", "--days", "0"],
        vec![
            "restore",
            "s3://photos/lifecycle.gga",
            "--tier",
            "expedited",
        ],
        vec!["restore-plan", "album.ggi", "a"],
    ] {
        run(env_keys(&mut command(&server, root.path())), &args, 2);
    }
    run(
        env_keys(&mut command(&server, root.path())),
        &["restore", "s3://photos/album.ggi"],
        5,
    );
    assert!(server.trace().is_empty());
}

#[test]
fn empty_version_is_rejected_before_loading_aws_settings() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    for operation in ["ls", "verify", "extract", "status", "restore"] {
        run(
            command(&server, root.path()).env_remove("AWS_REGION"),
            &[operation, "s3://photos/album.gga", "--version-id", ""],
            5,
        );
    }
    assert!(server.trace().is_empty());
}

#[test]
fn init_existing_and_preview_do_not_prompt_or_write() {
    for (bucket, create) in [("setup-existing", false), ("setup-new", true)] {
        let server = Server::start();
        let root = tempfile::tempdir().unwrap();
        let mut cli = command(&server, root.path());
        env_keys(&mut cli).args(["init", &format!("s3://{bucket}/archives/"), "--json"]);
        if create {
            cli.args(["--create-bucket", "--dry-run"]);
        }
        let plan: serde_json::Value = serde_json::from_str(&run(&mut cli, &[], 0)).unwrap();
        assert_eq!(plan["event"], "setup_plan");
        assert_eq!(plan["account"], "123456789012");
        assert_eq!(plan["region"], "us-west-2");
        assert_eq!(plan["bucket"], bucket);
        assert_eq!(plan["prefix"], "archives/");
        assert_eq!(plan["bucket_exists"], !create);
        assert_eq!(plan["archive_class"], "DEEP_ARCHIVE");
        assert_eq!(plan["index_class"], "STANDARD");
        if create {
            assert_eq!(plan["changes"], serde_json::json!(["create_bucket"]));
            assert_eq!(
                plan["required_permissions"],
                serde_json::json!(["s3:ListBucket", "s3:CreateBucket"])
            );
        } else {
            assert_eq!(plan["changes"], serde_json::json!([]));
            assert_eq!(
                plan["required_permissions"],
                serde_json::json!(["s3:ListBucket"])
            );
        }
        let trace = server.trace();
        assert!(trace.iter().all(|r| r.method != "PUT"));
        assert_eq!(trace.len(), if create { 2 } else { 3 });
    }
}

#[test]
fn init_requires_the_exact_bucket_and_fresh_approval() {
    use std::io::Write;
    let longest = format!("setup-{}", "x".repeat(57));
    let truncated = format!("{longest}\r\r\rno\n");
    for (bucket, input, code) in [
        ("setup-new", "", 130),
        ("setup-new", "\n", 130),
        ("setup-new", "yes\n", 130),
        ("setup-new", "setup-other\n", 130),
        (longest.as_str(), truncated.as_str(), 130),
        ("setup-new", "setup-new\r\r\n", 130),
        ("setup-new", "setup-new\r\n", 0),
        ("setup-new", "setup-new\n", 0),
        ("setup-denied", "setup-denied\n", 11),
        ("setup-race", "setup-race\n", 8),
    ] {
        let server = Server::start();
        let root = tempfile::tempdir().unwrap();
        let mut child = env_keys(&mut command(&server, root.path()))
            .args([
                "init",
                &format!("s3://{bucket}/archives/"),
                "--create-bucket",
                "--json",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(code), "{stderr}");
        assert!(stderr.contains(&format!("Type {bucket}")));
        let rows = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str::<serde_json::Value>(s).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(rows[0]["event"], "setup_plan");
        assert_eq!(rows.len(), if code == 0 { 2 } else { 1 });
        if code == 0 {
            assert_eq!(
                rows[1],
                serde_json::json!({"event":"bucket_created","bucket":bucket})
            );
        }
        let writes = server.trace().iter().filter(|r| r.method == "PUT").count();
        assert_eq!(writes, usize::from(matches!(code, 0 | 11)));
    }
}

#[test]
fn init_rejects_bad_destinations_and_missing_buckets_without_creating() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    for uri in [
        "s3://setup-new/archives/a.gga",
        "s3://setup-new/.gaga/jobs/",
        "s3://setup-special--x-s3/archives/",
        "s3://setup-point-s3alias/archives/",
        "file.gga",
    ] {
        run(
            command(&server, root.path()).env_remove("AWS_REGION"),
            &["init", uri],
            5,
        );
    }
    assert!(server.trace().is_empty());
    run(
        env_keys(&mut command(&server, root.path())),
        &["init", "s3://setup-new/archives/"],
        3,
    );
    run(
        env_keys(&mut command(&server, root.path())),
        &["init", "s3://setup-forbidden/archives/", "--create-bucket"],
        11,
    );
    assert!(server.trace().iter().all(|r| r.method != "PUT"));
}

#[test]
fn init_checks_bucket_root_with_a_workload_role_and_closed_stdin() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    let output = run(
        command(&server, root.path()).env(
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
            format!("{}/role", server.url()),
        ),
        &["init", "s3://setup-root", "--dry-run"],
        0,
    );
    assert!(output.contains("s3://setup-root/"));
    assert!(output.contains("No changes"));
    let trace = server.trace();
    assert_eq!(trace[0].path, "/role");
    assert!(trace[1..].iter().all(|r| r.principal == "ROLEKEY"));
    assert_eq!(trace.last().unwrap().method, "HEAD");
}
