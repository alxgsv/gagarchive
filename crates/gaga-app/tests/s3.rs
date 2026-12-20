#![cfg(feature = "s3")]
#[path = "../../../tests/support/s3.rs"]
mod fixture;

use aws_credential_types::{
    Credentials,
    provider::{ProvideCredentials, future},
};
use gaga_app::{s3::*, *};
use gaga_core::{ByteSource, Reader};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

#[derive(Debug, Default)]
struct Role(AtomicUsize);
impl ProvideCredentials for Role {
    fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        let n = self.0.fetch_add(1, Ordering::SeqCst);
        let expiry = SystemTime::now() + Duration::from_secs(if n == 0 { 1 } else { 3600 });
        future::ProvideCredentials::ready(Ok(Credentials::new(
            format!("ROLE{n}"),
            "fixtureOnlySecret",
            Some("fixtureOnlyToken".into()),
            Some(expiry),
            "test",
        )))
    }
}

fn client(origin: &fixture::Server) -> S3Client {
    let config = aws_sdk_s3::Config::builder()
        .behavior_version_latest()
        .region(aws_config::Region::new("eu-west-1"))
        .endpoint_url(origin.url())
        .force_path_style(true)
        .credentials_provider(Role::default())
        .build();
    S3Client::from_client(aws_sdk_s3::Client::from_conf(config))
}

#[test]
fn keys_are_literal_and_buckets_are_validated() {
    let uri = "s3://my-bucket//a/../字 %2F".parse::<S3Uri>().unwrap();
    assert_eq!(uri.bucket(), "my-bucket");
    assert_eq!(uri.key(), "/a/../字 %2F");
    for text in [
        "s3:///key",
        "s3://user@bucket/key",
        "http://bucket/key",
        "s3://127.0.0.1",
        "s3://photos/invalid\0.gga",
        "s3://a..b/file",
    ] {
        assert!(text.parse::<S3Uri>().is_err());
    }
}

#[test]
fn signed_detached_index_uses_only_the_selected_key_and_pinned_version() -> Result<()> {
    let origin = fixture::Server::start();
    let client = client(&origin);
    let index = client.open(&"s3://photos/album.ggi".parse()?)?;
    let options = ArchiveOptions::s3(index, None);
    let mut paths = Vec::new();
    list(
        &options,
        None,
        &mut OperationContext::new(&mut |_| {}),
        |entry| {
            paths.push(entry.path.clone());
            Ok(())
        },
    )?;
    assert_eq!(paths, ["a"]);
    let trace = origin.trace();
    assert_eq!(trace.len(), 3);
    for (i, request) in trace.iter().enumerate() {
        assert_eq!(request.method, "GET");
        assert!(request.path.starts_with("/photos/album.ggi"));
        assert_eq!(request.region, "eu-west-1");
        assert_eq!(request.condition.as_deref(), (i > 0).then_some("\"v1\""));
        assert_eq!(request.path.contains("versionId=original"), i > 0);
    }
    assert_eq!(trace[0].principal, "ROLE0");
    assert_eq!(trace.last().unwrap().principal, "ROLE1");
    Ok(())
}

#[test]
fn matched_pair_extracts_only_the_payload_after_open() -> Result<()> {
    let origin = fixture::Server::start();
    let client = client(&origin);
    let data = client.open(&"s3://photos/unversioned.gga".parse()?)?;
    let index = client.open(&"s3://photos/album.ggi".parse()?)?;
    let reader = Reader::open_pair(&data, &index, Default::default())?;
    let mut bytes = Vec::new();
    reader.read_to("a", &mut bytes)?;
    assert_eq!(bytes, b"abc");
    let before = origin.trace().len();
    let job = tempfile::tempdir().unwrap();
    let mut req = ExtractOptions::from_archive(ArchiveOptions::s3(data, Some(index)));
    req.path = Some("a".into());
    req.destination = job.path().into();
    extract(&req, &mut OperationContext::new(&mut |_| {}))?;
    assert_eq!(std::fs::read(job.path().join("a")).unwrap(), b"abc");
    let trace = origin.trace();
    assert_eq!(trace.len(), before + 1);
    assert_eq!(trace[before].range.as_deref(), Some("bytes=32-34"));
    assert_eq!(trace[before].condition.as_deref(), Some("\"v1\""));
    assert!(!trace[before].path.contains("versionId="));
    Ok(())
}

#[test]
fn metadata_and_paginated_listing_do_not_restore_objects() -> Result<()> {
    let origin = fixture::Server::start();
    let client = client(&origin);
    let meta = client.head(&"s3://photos/cold.gga".parse()?)?;
    assert_eq!(meta.storage_class, "DEEP_ARCHIVE");
    assert_eq!(meta.archive_id.as_deref(), Some("abc"));
    assert_eq!(meta.size, 301);
    let mut keys = Vec::new();
    client.list_objects(
        &"s3://photos/photos/".parse()?,
        &CancellationToken::default(),
        |obj| {
            keys.push(obj.key);
            Ok(())
        },
    )?;
    assert_eq!(keys, ["photos/one.gga", "photos/nested/two.ggi"]);
    assert_eq!(origin.trace().len(), 3);
    Ok(())
}

#[test]
fn failures_are_typed_and_exclude_server_details() -> Result<()> {
    let origin = fixture::Server::start();
    let client = client(&origin);
    for (key, cause) in [
        ("expired", AwsError::ExpiredSession),
        ("denied", AwsError::AccessDenied),
        ("cold", AwsError::RestoreRequired),
    ] {
        let e = client
            .open(&format!("s3://photos/{key}.ggi").parse()?)
            .unwrap_err();
        assert_eq!(AwsError::from_error(&e), Some(cause), "{e:?}");
        assert!(!format!("{e:?} {e}").contains("fixtureOnly"));
    }
    assert_eq!(
        client
            .open(&"s3://photos/whole.ggi".parse()?)
            .unwrap_err()
            .kind(),
        ErrorKind::Unavailable
    );
    for key in ["changed", "swap"] {
        let source = client.open(&format!("s3://photos/{key}.ggi").parse()?)?;
        assert_eq!(
            source.read_exact_at(81, &mut [0; 121]).unwrap_err().kind(),
            ErrorKind::SourceChanged
        );
        assert_eq!(
            source.read_exact_at(202, &mut [0; 64]).unwrap_err().kind(),
            ErrorKind::SourceChanged
        );
    }
    Ok(())
}

#[test]
fn selected_profiles_and_injected_provider_stay_isolated_in_one_process() -> Result<()> {
    // Only the child receives the test environment. Clients coexist in that
    // process without mutating AWS_PROFILE or process-wide credentials.
    if std::env::var_os("GAGA_TEST_AWS_CHILD").is_some() {
        let named = |name: &str| {
            S3Client::new(AwsOptions {
                profile: Some(name.into()),
                region: None,
            })
        };
        let a = named("a")?;
        let b = named("b")?;
        let injected = S3Client::with_provider("eu-north-1", Role::default())?;
        let key = "s3://photos/album.ggi".parse()?;
        a.head(&key)?;
        b.head(&key)?;
        injected.head(&key)?;
        a.head(&key)?;
        assert_eq!(std::env::var("AWS_PROFILE").unwrap(), "b");
        return Ok(());
    }
    let origin = fixture::Server::start();
    let job = tempfile::tempdir().unwrap();
    let root = job.path();
    std::fs::write(
        root.join("config"),
        "[profile a]\nregion=eu-west-1\n[profile b]\nregion=us-east-2\n",
    )
    .unwrap();
    std::fs::write(root.join("credentials"),"[a]\naws_access_key_id=FIRST\naws_secret_access_key=fixtureOnlySecret\n[b]\naws_access_key_id=SECOND\naws_secret_access_key=fixtureOnlySecret\n").unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .current_dir(root)
        .env("TMPDIR", root)
        .env("HOME", root)
        .env("AWS_EC2_METADATA_DISABLED", "true")
        .env("AWS_CONFIG_FILE", root.join("config"))
        .env("AWS_SHARED_CREDENTIALS_FILE", root.join("credentials"))
        .env("AWS_PROFILE", "b")
        .env("AWS_ENDPOINT_URL", origin.url())
        .env("GAGA_TEST_AWS_CHILD", "yes")
        .args([
            "--exact",
            "selected_profiles_and_injected_provider_stay_isolated_in_one_process",
        ])
        .status()
        .unwrap();
    assert!(status.success());
    let trace = origin.trace();
    assert_eq!(
        trace
            .iter()
            .map(|r| (r.principal.as_str(), r.region.as_str()))
            .collect::<Vec<_>>(),
        [
            ("FIRST", "eu-west-1"),
            ("SECOND", "us-east-2"),
            ("ROLE0", "eu-north-1"),
            ("FIRST", "eu-west-1")
        ]
    );
    Ok(())
}

#[test]
fn incomplete_sdk_config_fails_before_sdk_client_construction() {
    let config = aws_config::SdkConfig::builder()
        .region(aws_config::Region::new("us-east-1"))
        .credentials_provider(
            aws_credential_types::provider::SharedCredentialsProvider::new(Role::default()),
        )
        .build();
    assert!(matches!(S3Client::from_config(&config),Err(e) if e.kind()==ErrorKind::Unsupported));
}

#[test]
fn cancellation_stops_before_requesting_the_next_page() -> Result<()> {
    let origin = fixture::Server::start();
    let client = client(&origin);
    let token = CancellationToken::default();
    let error = client
        .list_objects(&"s3://photos/photos/".parse()?, &token, |_| {
            token.cancel();
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Cancelled);
    assert_eq!(origin.trace().len(), 1);
    Ok(())
}

#[test]
fn whitespace_region_rejected_in_shared_config() {
    for name in ["", "  "] {
        let config = aws_config::SdkConfig::builder()
            .behavior_version(aws_config::BehaviorVersion::latest())
            .region(aws_config::Region::new(name))
            .credentials_provider(
                aws_credential_types::provider::SharedCredentialsProvider::new(Role::default()),
            )
            .build();
        let err = S3Client::from_config(&config).err().unwrap();
        assert_eq!(AwsError::from_error(&err), Some(AwsError::MissingRegion));
    }
}

#[test]
fn unpinned_preconditions_are_unavailable() -> Result<()> {
    let origin = fixture::Server::start();
    let client = client(&origin);
    let object = "s3://photos/precondition".parse()?;
    for e in [
        client.head(&object).unwrap_err(),
        client.open(&object).unwrap_err(),
        client
            .list_objects(&object, &CancellationToken::default(), |_| Ok(()))
            .unwrap_err(),
    ] {
        assert_eq!(e.kind(), ErrorKind::Unavailable);
    }
    Ok(())
}

#[test]
fn rejects_nonadjacent_continuation_token_cycles() -> Result<()> {
    let origin = fixture::Server::start();
    let token = CancellationToken::default();
    let mut count = 0;
    let error = client(&origin)
        .list_objects(&"s3://photos/cycle".parse()?, &token, |_| {
            count += 1;
            if count > 3 {
                token.cancel();
            }
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unavailable);
    assert_eq!(origin.trace().len(), 3);
    Ok(())
}

#[test]
fn restore_is_explicit_pinned_and_reconciled_from_s3() -> Result<()> {
    let server = fixture::Server::start();
    let client = client(&server);
    let archive: S3Uri = "s3://photos/lifecycle.gga".parse()?;
    let options = RestoreOptions {
        tier: RestoreTier::Standard,
        days: 7,
    };
    let token = CancellationToken::default();
    let plan = client.plan_restore(&archive, None, options)?;
    assert_eq!(plan.action, RestoreAction::WouldRequest);
    assert_eq!(plan.before.state, RestoreState::Cold);
    assert_eq!(plan.restore_bytes(), 301);
    assert_eq!(server.trace().len(), 1);
    assert_eq!(server.trace()[0].method, "HEAD");
    let cancelled = CancellationToken::default();
    cancelled.cancel();
    assert_eq!(
        client
            .restore(&archive, None, options, &cancelled)
            .unwrap_err()
            .kind(),
        ErrorKind::Cancelled
    );
    assert_eq!(
        client.restore(&archive, None, options, &token)?.action,
        RestoreAction::Accepted
    );
    let version = Some("original");
    let pending = client.restore(&archive, version, options, &token)?;
    assert_eq!(pending.before.state, RestoreState::Restoring);
    assert_eq!(pending.action, RestoreAction::AlreadyInProgress);
    assert_eq!(pending.restore_bytes(), 0);
    server.restored.store(true, Ordering::SeqCst);
    let ready = client.restore(&archive, version, options, &token)?;
    assert_eq!(ready.before.state, RestoreState::Restored);
    assert!(ready.before.state.available());
    assert_eq!(ready.action, RestoreAction::AlreadyAvailable);
    assert_eq!(
        ready.before.expiration().as_deref(),
        Some("Thu, 01 Jan 2099 00:00:00 GMT")
    );
    let trace = server.trace();
    assert!(
        trace
            .iter()
            .all(|r| r.path.starts_with("/photos/lifecycle.gga") && r.method != "GET")
    );
    let posts: Vec<_> = trace.iter().filter(|r| r.method == "POST").collect();
    assert_eq!(posts.len(), 1);
    let xml = posts[0].restore_xml.as_ref().unwrap();
    assert!(
        xml.contains("<Days>7</Days>") && xml.contains("<Tier>Standard</Tier>"),
        "{xml}"
    );
    assert!(
        trace[2..]
            .iter()
            .all(|r| r.path.contains("versionId=original"))
    );
    Ok(())
}

#[test]
fn restore_distinguishes_invalid_unavailable_expired_online_and_racing_objects() -> Result<()> {
    let server = fixture::Server::start();
    let s3 = client(&server);
    let token = CancellationToken::default();
    let uri = |name: &str| S3Uri::parse_object(&format!("s3://photos/{name}")).unwrap();
    let restore = |name: &str| s3.restore(&uri(name), None, RestoreOptions::default(), &token);
    assert_eq!(
        restore("album.ggi").unwrap_err().kind(),
        ErrorKind::Unsupported
    );
    assert!(
        s3.plan_restore(
            &uri("lifecycle.gga"),
            None,
            RestoreOptions {
                days: 0,
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(server.trace().is_empty());
    assert_eq!(
        restore("online.gga")?.action,
        RestoreAction::AlreadyAvailable
    );
    assert_eq!(
        restore("missing.gga").unwrap_err().kind(),
        ErrorKind::Unavailable
    );
    assert_eq!(
        restore("bad.gga").unwrap_err().kind(),
        ErrorKind::Unavailable
    );
    let old = s3.plan_restore(&uri("past.gga"), None, Default::default())?;
    assert_eq!(old.before.state, RestoreState::Expired);
    assert_eq!(old.action, RestoreAction::WouldRequest);
    assert_eq!(
        s3.restore(
            &uri("lifecycle.gga"),
            Some("other"),
            Default::default(),
            &token
        )
        .unwrap_err()
        .kind(),
        ErrorKind::SourceChanged
    );
    assert!(server.trace().iter().all(|r| r.method == "HEAD"));
    assert_eq!(
        restore("race.gga")?.action,
        RestoreAction::AlreadyInProgress
    );
    assert_eq!(
        AwsError::from_error(&restore("denied.gga").unwrap_err()),
        Some(AwsError::AccessDenied)
    );
    assert!(restore("lost.gga").is_err());
    assert_eq!(
        server
            .trace()
            .iter()
            .filter(|r| r.method == "POST" && r.path.starts_with("/photos/lost.gga"))
            .count(),
        1
    );
    Ok(())
}

#[test]
fn unversioned_restore_does_not_fabricate_a_version() -> Result<()> {
    let server = fixture::Server::start();
    let s3 = client(&server);
    let archive = "s3://photos/cold.gga".parse()?;
    let report = s3.restore(
        &archive,
        None,
        RestoreOptions::default(),
        &CancellationToken::default(),
    )?;
    assert_eq!(report.action, RestoreAction::Accepted);
    assert_eq!(report.before.object.version_id, None);
    let trace = server.trace();
    assert_eq!(trace.len(), 2);
    assert_eq!(trace[0].method, "HEAD");
    assert_eq!(trace[1].method, "POST");
    assert!(trace.iter().all(|r| !r.path.contains("versionId=")));
    Ok(())
}

#[test]
fn requested_version_must_match_before_fetching_the_index() -> Result<()> {
    let server = fixture::Server::start();
    let s3 = client(&server);
    let archive = "s3://photos/album.gga".parse()?;
    let err = s3.open_version(&archive, Some("expected")).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::SourceChanged);
    let trace = server.trace();
    assert_eq!(trace.len(), 1);
    assert_eq!(trace[0].range.as_deref(), Some("bytes=-64"));
    assert!(trace[0].path.contains("versionId=expected"));
    Ok(())
}

#[test]
fn null_version_is_only_sent_when_explicitly_requested() -> Result<()> {
    for explicit in [false, true] {
        let server = fixture::Server::start();
        let s3 = client(&server);
        let object = "s3://photos/null-version.gga".parse()?;
        let source = if explicit {
            s3.open_version(&object, Some("null"))?
        } else {
            s3.open(&object)?
        };
        let mut bytes = Vec::new();
        Reader::open(&source, Default::default())?.read_to("a", &mut bytes)?;
        assert_eq!(bytes, b"abc");
        let requests = server.trace();
        assert!(requests.len() > 1);
        for (n, request) in requests.iter().enumerate() {
            assert_eq!(
                request.path.contains("versionId="),
                explicit,
                "{}",
                request.path
            );
            if explicit {
                assert!(request.path.contains("versionId=null"));
            }
            assert_eq!(request.condition.as_deref(), (n > 0).then_some("\"v1\""));
        }
    }
    // A changed response version must still fail even with an unchanged ETag.
    let server = fixture::Server::start();
    let object = "s3://photos/null-version-swap.gga".parse()?;
    let error = client(&server).open(&object).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::SourceChanged);
    assert!(
        server
            .trace()
            .iter()
            .all(|r| !r.path.contains("versionId="))
    );
    Ok(())
}

fn setup_client(origin: &fixture::Server, region: &'static str) -> S3Client {
    let config = aws_config::SdkConfig::builder()
        .behavior_version(aws_config::BehaviorVersion::latest())
        .region(aws_config::Region::new(region))
        .endpoint_url(origin.url())
        .retry_config(aws_config::retry::RetryConfig::standard().with_max_attempts(2))
        .credentials_provider(
            aws_credential_types::provider::SharedCredentialsProvider::new(Role::default()),
        )
        .build();
    S3Client::from_config(&config).unwrap()
}

#[test]
fn setup_existing_bucket_checks_only_identity_listing_and_region() -> Result<()> {
    let server = fixture::Server::start();
    let client = setup_client(&server, "us-east-1");
    let token = CancellationToken::default();
    let prefix = "s3://setup-existing/archives/".parse()?;
    let inspection = client.inspect_setup(&prefix, &token)?;
    let plan = inspection.plan(SetupAction::UseExisting)?;
    let target = plan.location();
    assert!(target.bucket_exists && target.prefix == prefix);
    assert_eq!(target.identity.account, "123456789012");
    assert_eq!(target.region, "us-east-1");
    assert_eq!(target.archive_class, ArchiveClass::DeepArchive);
    assert_eq!(target.index_class, ArchiveClass::Standard);
    assert_eq!(plan.required_permissions(), ["s3:ListBucket"]);
    plan.apply(&token)?;
    let trace = server.trace();
    assert_eq!(
        trace.iter().map(|r| r.method.as_str()).collect::<Vec<_>>(),
        ["POST", "GET", "HEAD"]
    );
    assert!(
        matches!(client.inspect_setup(&prefix, &token)?.plan(SetupAction::CreateBucket),
        Err(e) if e.kind() == ErrorKind::AlreadyExists)
    );
    assert!(server.trace().iter().all(|r| r.method != "PUT"));
    Ok(())
}

#[test]
fn setup_requires_explicit_creation_and_rechecks_before_one_write() -> Result<()> {
    let server = fixture::Server::start();
    let client = setup_client(&server, "eu-west-1");
    let token = CancellationToken::default();
    let prefix = "s3://setup-new/archives/".parse()?;
    assert!(
        matches!(client.inspect_setup(&prefix, &token)?.plan(SetupAction::UseExisting),
        Err(e) if e.kind() == ErrorKind::NotFound)
    );
    let inspection = client.inspect_setup(&prefix, &token)?;
    assert!(!inspection.location().bucket_exists);
    let before = server.trace().len();
    let plan = inspection.plan(SetupAction::CreateBucket)?;
    assert_eq!(plan.action(), SetupAction::CreateBucket);
    assert_eq!(
        plan.required_permissions(),
        ["s3:ListBucket", "s3:CreateBucket"]
    );
    assert_eq!(server.trace().len(), before);
    assert!(server.trace().iter().all(|r| r.method != "PUT"));
    plan.apply(&token)?;
    let trace = server.trace();
    let operations: Vec<_> = trace[before..].iter().map(|r| r.method.as_str()).collect();
    assert_eq!(operations, ["POST", "GET", "PUT"]);
    assert!(
        client
            .inspect_setup(&prefix, &token)?
            .location()
            .bucket_exists
    );
    Ok(())
}

#[test]
fn setup_never_treats_access_errors_or_ambiguous_responses_as_absence() -> Result<()> {
    for name in ["setup-forbidden", "setup-ambiguous", "setup-wrong-region"] {
        let server = fixture::Server::start();
        let client = setup_client(&server, "eu-west-1");
        let prefix = format!("s3://{name}/archives/").parse()?;
        let error = client
            .inspect_setup(&prefix, &CancellationToken::default())
            .err()
            .unwrap();
        assert_eq!(error.kind(), ErrorKind::Unavailable);
        if name == "setup-forbidden" {
            assert_eq!(AwsError::from_error(&error), Some(AwsError::AccessDenied));
        }
        assert!(server.trace().iter().all(|r| r.method != "PUT"));
    }
    Ok(())
}

#[test]
fn setup_refuses_stale_cancelled_and_unsafe_creation_plans() -> Result<()> {
    for name in [
        "setup-race",
        "setup-changed-role",
        "setup-cancel",
        "setup-east",
    ] {
        let server = fixture::Server::start();
        let region = if name == "setup-east" {
            "us-east-1"
        } else {
            "eu-west-1"
        };
        let client = setup_client(&server, region);
        let token = CancellationToken::default();
        let prefix = format!("s3://{name}/archives/").parse()?;
        let plan = client
            .inspect_setup(&prefix, &token)?
            .plan(SetupAction::CreateBucket);
        if name == "setup-east" {
            assert!(matches!(plan, Err(e) if e.kind() == ErrorKind::Unsupported));
        } else if name == "setup-cancel" {
            token.cancel();
            assert_eq!(
                plan?.apply(&token).unwrap_err().kind(),
                ErrorKind::Cancelled
            );
            assert_eq!(server.trace().len(), 2);
        } else {
            assert_eq!(
                plan?.apply(&token).unwrap_err().kind(),
                ErrorKind::SourceChanged
            );
        }
        assert!(server.trace().iter().all(|r| r.method != "PUT"));
    }
    Ok(())
}

#[test]
fn setup_does_not_retry_or_fall_back_after_a_failed_create() -> Result<()> {
    for name in ["setup-denied", "setup-collision", "setup-lost"] {
        let server = fixture::Server::start();
        let client = setup_client(&server, "eu-west-1");
        let token = CancellationToken::default();
        let prefix = format!("s3://{name}/archives/").parse()?;
        let plan = client
            .inspect_setup(&prefix, &token)?
            .plan(SetupAction::CreateBucket)?;
        let error = plan.apply(&token).unwrap_err();
        match name {
            "setup-denied" => {
                assert_eq!(AwsError::from_error(&error), Some(AwsError::AccessDenied))
            }
            "setup-collision" => assert_eq!(error.kind(), ErrorKind::AlreadyExists),
            _ => assert_eq!(error.kind(), ErrorKind::Unavailable),
        }
        assert_eq!(
            server.trace().iter().filter(|r| r.method == "PUT").count(),
            1
        );
    }
    Ok(())
}

#[test]
fn reviewed_restore_and_first_read_reject_a_different_object() -> Result<()> {
    let server = fixture::Server::start();
    let client = client(&server);
    let archive = S3Uri::parse_object("s3://photos/lifecycle.gga")?;
    let status = client.restore_status(&archive, None)?;
    let mut wrong = status.object.clone();
    wrong.etag = Some("\"different\"".into());
    let submit = |expected: &ObjectMetadata| {
        client.restore_checked(
            &archive,
            None,
            expected,
            RestoreOptions::default(),
            &CancellationToken::default(),
            || panic!("no bookmark without a POST"),
        )
    };
    assert_eq!(submit(&wrong).unwrap_err().kind(), ErrorKind::SourceChanged);
    wrong = status.object.clone();
    wrong.size += 1;
    assert_eq!(submit(&wrong).unwrap_err().kind(), ErrorKind::SourceChanged);
    assert!(server.trace().iter().all(|r| r.method == "HEAD"));

    server.restored.store(true, Ordering::SeqCst);
    assert_eq!(
        submit(&status.object)?.action,
        RestoreAction::AlreadyAvailable
    );
    assert_eq!(
        client
            .open_checked(&archive, None, &wrong)
            .unwrap_err()
            .kind(),
        ErrorKind::SourceChanged
    );
    assert_eq!(
        client
            .open_checked(&archive, None, &status.object)?
            .byte_len(),
        status.object.size
    );
    assert!(server.trace().iter().all(|r| r.method != "POST"));
    Ok(())
}

#[test]
fn checked_restore_and_reads_only_send_an_explicit_null_version() -> Result<()> {
    for version in [None, Some("null")] {
        let server = fixture::Server::start();
        let client = client(&server);
        let archive = S3Uri::parse_object("s3://photos/null-version.gga")?;
        let status = client.restore_status(&archive, version)?;
        assert_eq!(status.object.version_id.as_deref(), Some("null"));
        let mut saved = false;
        let token = CancellationToken::default();
        let result = client.restore_checked(
            &archive,
            version,
            &status.object,
            RestoreOptions::default(),
            &token,
            || {
                assert!(server.trace().iter().all(|r| r.method == "HEAD"));
                saved = true;
            },
        )?;
        assert!(saved);
        assert_eq!(result.action, RestoreAction::Accepted);
        let source = client.open_checked(&archive, version, &status.object)?;
        let mut bytes = Vec::new();
        Reader::open(&source, Default::default())?.read_to("a", &mut bytes)?;
        assert_eq!(bytes, b"abc");
        // The CLI uses the unchecked entry point with the same version rules.
        client.restore(&archive, version, RestoreOptions::default(), &token)?;
        let trace = server.trace();
        assert_eq!(trace.iter().filter(|r| r.method == "POST").count(), 2);
        for request in trace {
            assert_eq!(
                request.path.contains("versionId=null"),
                version.is_some(),
                "{}",
                request.path
            );
        }
    }
    Ok(())
}

#[test]
fn folder_pages_preserve_literal_names_and_reject_invalid_responses() -> Result<()> {
    let origin = fixture::Server::start();
    let client = client(&origin);
    let token = CancellationToken::default();
    let root = "s3://photos".parse()?;
    let first = client.list_folder_page(&root, None, &token)?;
    assert_eq!(first.folders, ["albums/", "denied/"]);
    assert_eq!(first.objects[0].storage_class, "DEEP_ARCHIVE");
    assert_eq!(first.objects[1].key, "notes.txt");
    assert_eq!(first.next.as_deref(), Some("next"));
    let second = client.list_folder_page(&root, first.next.as_deref(), &token)?;
    assert_eq!(second.objects[0].key, "online.gga");
    assert!(second.next.is_none());
    let nested = client.list_folder_page(&"s3://photos/albums/".parse()?, None, &token)?;
    assert_eq!(nested.objects.len(), 1);
    assert_eq!(nested.objects[0].key, "albums/Фото %2F.ggi");
    for uri in ["s3://photos/broken/", "s3://photos/invalid/"] {
        assert!(
            client
                .list_folder_page(&uri.parse()?, None, &token)
                .is_err()
        );
    }
    assert!(
        client
            .list_folder_page(&"s3://photos/object.gga".parse()?, None, &token)
            .is_err()
    );
    assert!(
        matches!(client.list_folder_page(&root, Some(""), &token), Err(e) if e.kind() == ErrorKind::Unsupported)
    );
    token.cancel();
    assert!(
        matches!(client.list_folder_page(&root, None, &token), Err(e) if e.kind() == ErrorKind::Cancelled)
    );
    let trace = origin.trace();
    assert_eq!(trace.len(), 5);
    assert!(trace.iter().all(|r| r.method == "GET"
        && r.path.contains("delimiter=%2F")
        && r.path.contains("max-keys=100")));
    Ok(())
}
