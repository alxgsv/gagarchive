#![cfg(feature = "s3")]
#[path = "../../../tests/support/upload.rs"]
mod fixture;
use fixture::Server;
use gaga_app::{s3::*, *};
use gaga_core::Reader;
use sha2::{Digest, Sha256};

fn client(server: &Server) -> S3Client {
    client_with_attempts(server, 1)
}
fn client_with_attempts(server: &Server, attempts: u32) -> S3Client {
    let conf = aws_sdk_s3::Config::builder()
        .behavior_version_latest()
        .region(aws_config::Region::new("us-west-2"))
        .force_path_style(true)
        .endpoint_url(server.url())
        .credentials_provider(aws_credential_types::Credentials::new(
            "TEST", "fixture", None, None, "test",
        ))
        .retry_config(aws_config::retry::RetryConfig::standard().with_max_attempts(attempts))
        .build();
    S3Client::from_client(aws_sdk_s3::Client::from_conf(conf))
}
fn settings(root: &tempfile::TempDir) -> TransferOptions {
    TransferOptions {
        work_dir: Some(root.path().into()),
        part_bytes: Some(5 << 20),
        ..Default::default()
    }
}

#[test]
fn tiny_upload_preserves_bytes_and_checks_both_names() -> Result<()> {
    let server = Server::start();
    let client = client(&server);
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("a.gga");
    let bytes = include_bytes!("../../../tests/vectors/single.gga");
    std::fs::write(&path, bytes).unwrap();
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    let upload = || {
        client.upload(
            &path,
            "s3://photos/albums/".parse()?,
            settings(&root),
            Limits::default(),
            &OperationContext::new(&mut |_| {}),
        )
    };
    let job = upload()?;
    assert_eq!(job.plan().index.key(), "albums/a.ggi");
    assert!(server.state.lock().unwrap().events.is_empty());
    let dir = job.plan().job_dir.clone();
    server.state.lock().unwrap().check_closed = Some(dir.clone());
    let report = job.execute(&mut ctx)?;
    assert!(!dir.exists());
    assert_eq!(report.parts.len(), 1);
    assert_eq!(report.spool.peak_bytes, bytes.len() as u64);
    assert!(matches!(upload()?.execute(&mut ctx),Err(e) if e.kind()==ErrorKind::AlreadyExists));
    let state = server.state.lock().unwrap();
    let a = &state.objects["albums/a.gga"];
    let i = &state.objects["albums/a.ggi"];
    assert_eq!(state.objects.len(), 2);
    assert_eq!(a.data, bytes);
    assert_eq!(i.data, include_bytes!("../../../tests/vectors/single.ggi"));
    assert!(a.headers.contains("DEEP_ARCHIVE"));
    assert!(i.headers.contains("STANDARD"));
    assert!(i.headers.contains(&hex::encode(Sha256::digest(&i.data))));
    Reader::open_pair(&a.data[..], &i.data[..], Default::default())?.verify()
}

#[test]
fn pack_splits_a_frame_and_preserves_pair() -> Result<()> {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("data");
    let data: Vec<u8> = (0u32..180000)
        .flat_map(|n| Sha256::digest(n.to_le_bytes()))
        .collect();
    std::fs::write(&source, data).unwrap();
    let mut options = PackOptions::s3(&source, "s3://photos/test.gga".parse()?);
    options.compression = Compression::Zstandard;
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    let transfer = client(&server).pack(&options, settings(&root), &ctx)?;
    let bound = transfer.plan().max_archive_bytes;
    let id = transfer.plan().archive_id.clone();
    let report = transfer.execute(&mut ctx)?;
    assert_eq!(report.parts.len(), 2);
    assert_eq!(report.parts[0].range, 0..5 << 20);
    assert_eq!(report.parts[1].range, 5 << 20..report.archive.archive_size);
    assert!(report.archive.archive_size <= bound);
    assert_eq!(report.spool.peak_parts, 1);
    let state = server.state.lock().unwrap();
    let a = &state.objects["test.gga"];
    let i = &state.objects["test.ggi"];
    assert!(a.headers.contains(&id) && i.headers.contains(&id));
    assert!(a.data.ends_with(&i.data));
    let r = Reader::open_pair(&a.data[..], &i.data[..], Default::default())?;
    assert_eq!(r.lookup("data")?.codec, Codec::Zstandard);
    r.verify()
}

#[test]
fn late_index_conflict_retains_stage_and_pending_job() -> Result<()> {
    let server = Server::start();
    server.state.lock().unwrap().conflict = Some("a.ggi".into());
    let root = tempfile::tempdir().unwrap();
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    let transfer = client(&server).pack(
        &PackOptions::s3(root.path(), "s3://photos/a.gga".parse()?),
        settings(&root),
        &ctx,
    )?;
    let job = transfer.plan().job_dir.clone();
    let key = transfer.plan().stage.key().to_owned();
    let id = transfer.plan().archive_id.clone();
    assert!(matches!(transfer.execute(&mut ctx),Err(e) if e.kind()==ErrorKind::AlreadyExists));
    assert!(job.join("pending").exists());
    let state = server.state.lock().unwrap();
    let stage = &state.objects[&key];
    assert!(
        stage.headers.contains("STANDARD")
            && stage.headers.contains(&id)
            && stage.headers.contains("YS5nZ2k=")
    );
    assert_eq!(std::fs::read(job.join("index.stage")).unwrap(), stage.data);
    assert!(state.objects["a.gga"].data.ends_with(&stage.data));
    assert!(!state.objects.contains_key("a.ggi"));
    Ok(())
}

#[test]
fn large_sidecar_uses_multiple_parts_for_both_copies() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let path = root.path().join("large.gga");
    let mut writer =
        gaga_core::Writer::new(std::fs::File::create(&path).unwrap(), Default::default())?;
    let tail = "x".repeat(980);
    for n in 0..5100 {
        writer.add_file(
            &format!("{n:05}{tail}"),
            Default::default(),
            Codec::Store,
            std::io::empty(),
        )?;
    }
    let info = writer.finish()?;
    assert!(info.index_size > 5 << 20);
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    let transfer = client(&server).upload(
        &path,
        "s3://photos/".parse()?,
        settings(&root),
        Limits::default(),
        &ctx,
    )?;
    let key = transfer.plan().stage.key().to_owned();
    transfer.execute(&mut ctx)?;
    let state = server.state.lock().unwrap();
    for name in [&key, "large.ggi"] {
        assert_eq!(
            state
                .events
                .iter()
                .filter(|e| **e == format!("PUT {name}"))
                .count(),
            2
        );
    }
    assert!(
        state.objects["large.gga"]
            .data
            .ends_with(&state.objects["large.ggi"].data)
    );
    Ok(())
}

#[test]
fn corrupt_input_or_changed_file_is_never_sent() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let path = root.path().join("a.gga");
    let mut bytes = *include_bytes!("../../../tests/vectors/single.gga");
    bytes[32] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    for changed in [false, true] {
        let transfer = client(&server).upload(
            &path,
            "s3://photos/".parse()?,
            settings(&root),
            Limits::default(),
            &ctx,
        )?;
        if changed {
            std::fs::write(&path, b"changed").unwrap();
        }
        let err = transfer.execute(&mut ctx).err().unwrap();
        assert_eq!(
            err.kind(),
            if changed {
                ErrorKind::SourceChanged
            } else {
                ErrorKind::Integrity
            }
        );
    }
    assert!(
        server
            .state
            .lock()
            .unwrap()
            .events
            .iter()
            .all(|s| s.starts_with("HEAD "))
    );
    Ok(())
}

#[test]
fn checksum_failure_and_cancellation_abort_without_publication() -> Result<()> {
    for cancel in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let server = Server::start();
        server.state.lock().unwrap().bad_checksum = !cancel;
        std::fs::write(root.path().join("note"), "abc").unwrap();
        let token = CancellationToken::default();
        let mut on_progress = |p: Progress| {
            if cancel && p.completed_entries == 1 {
                token.cancel()
            }
        };
        let mut ctx = OperationContext {
            cancellation: token.clone(),
            on_progress: &mut on_progress,
        };
        let transfer = client(&server).pack(
            &PackOptions::s3(root.path(), "s3://photos/a.gga".parse()?),
            settings(&root),
            &ctx,
        )?;
        let job = transfer.plan().job_dir.clone();
        let err = transfer.execute(&mut ctx).err().unwrap();
        assert_eq!(
            err.kind(),
            if cancel {
                ErrorKind::Cancelled
            } else {
                ErrorKind::Integrity
            }
        );
        assert!(!job.exists());
        let state = server.state.lock().unwrap();
        assert!(state.objects.is_empty());
        assert_eq!(state.events.last().unwrap(), "DELETE a.gga");
    }
    Ok(())
}

#[test]
fn conditional_archive_conflict_discards_only_own_stage() -> Result<()> {
    let server = Server::start();
    server.state.lock().unwrap().conflict = Some("taken.gga".into());
    let root = tempfile::tempdir().unwrap();
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    let transfer = client(&server).pack(
        &PackOptions::s3(root.path(), "s3://photos/taken.gga".parse()?),
        settings(&root),
        &ctx,
    )?;
    let key = transfer.plan().stage.key().to_owned();
    assert!(matches!(transfer.execute(&mut ctx),Err(e) if e.kind()==ErrorKind::AlreadyExists));
    let state = server.state.lock().unwrap();
    assert_eq!(state.objects.len(), 1);
    assert!(state.objects.contains_key("taken.gga"));
    assert!(state.events.contains(&format!("DELETE {key}")));
    assert!(!state.events.iter().any(|s| s == "POST taken.ggi"));
    Ok(())
}

#[test]
#[ignore = "writes billable Deep Archive and Standard objects to an explicit private test bucket"]
fn live_s3_storage_classes_and_collision() -> Result<()> {
    let bucket = std::env::var("GAGA_TEST_BUCKET")
        .expect("set GAGA_TEST_BUCKET to a disposable private bucket");
    assert!(!bucket.contains('/'));
    let prefix = hex::encode(gaga_core::new_archive_id()?);
    let destination = format!("s3://{bucket}/gaga-tests/{prefix}.gga");
    eprintln!("Creating {destination} and its sibling .ggi. Both remain for inspection.");
    let client = S3Client::new(AwsOptions::default())?;
    let root = tempfile::tempdir().unwrap();
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    let options = PackOptions::s3(root.path(), destination.parse()?);
    let job = client.pack(&options, settings(&root), &ctx)?;
    let index = job.plan().index.clone();
    job.execute(&mut ctx)?;
    assert_eq!(
        client.head(&options.destination)?.storage_class,
        "DEEP_ARCHIVE"
    );
    assert_eq!(client.head(&index)?.storage_class, "STANDARD");
    let second = client.pack(&options, settings(&root), &ctx)?;
    assert!(matches!(second.execute(&mut ctx),Err(e) if e.kind()==ErrorKind::AlreadyExists));
    Ok(())
}

#[test]
fn lost_completion_does_not_retry_or_discard_recovery_files() -> Result<()> {
    for lost in ["a.gga", "a.ggi"] {
        let root = tempfile::tempdir().unwrap();
        let server = Server::start();
        server.state.lock().unwrap().lose_response = Some(lost.into());
        let mut ignore = |_| {};
        let mut ctx = OperationContext::new(&mut ignore);
        let task = client_with_attempts(&server, 3).pack(
            &PackOptions::s3(root.path(), "s3://photos/a.gga".parse()?),
            settings(&root),
            &ctx,
        )?;
        let dir = task.plan().job_dir.clone();
        let stage = task.plan().stage.key().to_owned();
        let err = task.execute(&mut ctx).err().unwrap();
        let state = server.state.lock().unwrap();
        assert_eq!(
            state
                .events
                .iter()
                .filter(|event| **event == format!("POST {lost}"))
                .count(),
            2,
            "one initiation and one completion"
        );
        assert_eq!(err.kind(), ErrorKind::Unavailable);
        assert!(state.objects.contains_key(lost));
        assert!(dir.join("pending").is_file());
        assert_eq!(
            std::fs::read(dir.join("index.stage")).unwrap(),
            state.objects[&stage].data
        );
    }
    Ok(())
}

#[test]
fn indeterminate_archive_conflicts_preserve_stage() -> Result<()> {
    for race in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let server = Server::start();
        {
            let mut state = server.state.lock().unwrap();
            state.race = race;
            state.conflict = Some("a.gga".into());
            state.matching_conflict = true;
        }
        let mut ignore = |_| {};
        let mut ctx = OperationContext::new(&mut ignore);
        let task = client(&server).pack(
            &PackOptions::s3(root.path(), "s3://photos/a.gga".parse()?),
            settings(&root),
            &ctx,
        )?;
        let dir = task.plan().job_dir.clone();
        let stage = task.plan().stage.key().to_owned();
        assert!(task.execute(&mut ctx).is_err());
        assert!(dir.join("pending").is_file());
        let state = server.state.lock().unwrap();
        assert!(state.objects.contains_key(&stage));
        if !race {
            assert_eq!(
                state.events.iter().filter(|s| *s == "HEAD a.gga").count(),
                2
            );
        }
    }
    Ok(())
}

#[test]
fn stage_verification_failure_preserves_manifest() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    server.state.lock().unwrap().fail_stage_head = true;
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    let task = client(&server).pack(
        &PackOptions::s3(root.path(), "s3://photos/a.gga".parse()?),
        settings(&root),
        &ctx,
    )?;
    let dir = task.plan().job_dir.clone();
    let stage = task.plan().stage.key().to_owned();
    assert!(task.execute(&mut ctx).is_err());
    let state = server.state.lock().unwrap();
    assert!(state.objects.contains_key(&stage));
    assert!(!state.objects.contains_key("a.gga"));
    assert!(
        std::fs::read_to_string(dir.join("pending"))
            .unwrap()
            .contains(&stage)
    );
    assert_eq!(
        std::fs::read(dir.join("index.stage")).unwrap(),
        state.objects[&stage].data
    );
    Ok(())
}

#[test]
fn local_truncation_during_copy_is_source_changed() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let path = root.path().join("test.gga");
    let mut writer =
        gaga_core::Writer::new(std::fs::File::create(&path).unwrap(), Default::default())?;
    writer.add_file(
        "file",
        Default::default(),
        Codec::Store,
        &vec![1; 512 << 10][..],
    )?;
    writer.finish()?;
    let mut truncate = |p: Progress| {
        if p.output_bytes > 0 {
            std::fs::File::create(&path).unwrap();
        }
    };
    let mut ctx = OperationContext::new(&mut truncate);
    let task = client(&server).upload(
        &path,
        "s3://photos/".parse()?,
        settings(&root),
        Limits::default(),
        &ctx,
    )?;
    let err = task.execute(&mut ctx).err().unwrap();
    assert_eq!(err.kind(), ErrorKind::SourceChanged);
    assert!(server.state.lock().unwrap().objects.is_empty());
    Ok(())
}

#[test]
fn destination_and_part_limits_precede_source_access() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let input = root.path().join("absent.gga");
    let client = client(&server);
    let mut ignore = |_| {};
    let ctx = OperationContext::new(&mut ignore);
    for (key, part, kind) in [
        ("bad.ggi", None, ErrorKind::Unsupported),
        ("ok.gga", Some(12), ErrorKind::ResourceLimit),
    ] {
        let mut opts = settings(&root);
        opts.part_bytes = part;
        let dest: S3Uri = format!("s3://photos/{key}").parse()?;
        let err = client
            .pack(&PackOptions::s3(&input, dest.clone()), opts.clone(), &ctx)
            .err()
            .unwrap();
        assert_eq!(err.kind(), kind);
        let err = client
            .upload(&input, dest, opts, Limits::default(), &ctx)
            .err()
            .unwrap();
        assert_eq!(err.kind(), kind);
    }
    Ok(())
}
