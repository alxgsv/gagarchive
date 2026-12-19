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
