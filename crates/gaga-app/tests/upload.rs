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
fn upload_source_check_distinguishes_direct_pack_from_replaced_file() -> Result<()> {
    let server = Server::start();
    let client = client(&server);
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("source.gga");
    let other = root.path().join("other.gga");
    let bytes = include_bytes!("../../../tests/vectors/single.gga");
    std::fs::write(&path, bytes).unwrap();
    std::fs::write(&other, bytes).unwrap();
    let mut ignore = |_| {};
    let ctx = OperationContext::new(&mut ignore);
    let dest: S3Uri = "s3://photos/out.gga".parse()?;
    let upload = |source| {
        client.upload(
            source,
            dest.clone(),
            settings(&root),
            Limits::default(),
            &ctx,
        )
    };
    let expected = upload(&path)?.upload_source().unwrap();
    upload(&path)?.check_upload_source(&expected)?;
    let changed = upload(&other)?.check_upload_source(&expected).unwrap_err();
    assert_eq!(changed.kind(), ErrorKind::SourceChanged);

    let pack = client.pack(&PackOptions::s3(&path, dest), settings(&root), &ctx)?;
    let error = pack.check_upload_source(&expected).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unsupported);
    assert_eq!(error.operation(), "expected a local archive");
    assert!(server.state.lock().unwrap().events.is_empty());
    Ok(())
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
    large_sidecar(false)
}

#[test]
fn recovery_handles_a_multipart_index_after_one_shot_upload() -> Result<()> {
    large_sidecar(true)
}

fn large_sidecar(interrupt: bool) -> Result<()> {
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
    if interrupt {
        server.state.lock().unwrap().lose_response = Some("large.gga".into());
        assert!(transfer.execute(&mut ctx).is_err());
        drop(root);
        let stage = format!("s3://photos/{key}").parse()?;
        let report = client(&server).recover_index(
            &stage,
            RecoveryOptions {
                part_bytes: Some(5 << 20),
                ..Default::default()
            },
            &mut ctx,
        )?;
        assert_eq!(report.index_size, info.index_size);
    } else {
        transfer.execute(&mut ctx)?;
    }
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

fn resumable(
    root: &tempfile::TempDir,
    server: &Server,
    bytes: usize,
) -> Result<(UploadJobs, String)> {
    let file = root.path().join("input.gga");
    let mut writer =
        gaga_core::Writer::new(std::fs::File::create(&file).unwrap(), Default::default())?;
    writer.add_file("a", Default::default(), Codec::Store, &vec![5; bytes][..])?;
    writer.finish()?;
    let store = UploadJobs::new(root.path())?;
    let id = store.create_upload(
        &client(server),
        file,
        "s3://photos/job.gga".parse()?,
        UploadJobOptions {
            part_bytes: Some(5 << 20),
            aws: AwsOptions {
                profile: Some("corp".into()),
                region: None,
            },
            ..Default::default()
        },
        &OperationContext::new(&mut |_| {}),
    )?;
    Ok((store, id))
}

#[test]
fn journal_reopens_after_lost_part_and_reconciles_every_page() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let (store, id) = resumable(&root, &server, 10 << 20)?;
    server.state.lock().unwrap().lose_part = Some(2);
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    assert!(store.resume(&id, &client(&server), &mut ctx).is_err());
    let jobs = UploadJobs::new(root.path())?;
    let status = jobs.list()?.pop().unwrap();
    assert_eq!(status.id, id);
    assert_eq!(status.aws.profile.as_deref(), Some("corp"));
    assert_eq!(status.confirmed_bytes, 5 << 20);
    let stats = jobs.resume(&id, &client(&server), &mut ctx)?;
    assert_eq!(stats.reused_bytes, 5 << 20);
    assert_eq!(stats.source_bytes_read, status.archive_bytes - (10 << 20));
    assert_eq!(jobs.status(&id)?.phase, JobPhase::Completed);
    assert_eq!(jobs.resume(&id, &client(&server), &mut ctx)?.sent_bytes, 0);
    let state = server.state.lock().unwrap();
    assert_eq!(
        state
            .accepted
            .iter()
            .filter(|(key, _)| key == "job.gga")
            .map(|(_, n)| *n)
            .collect::<Vec<_>>(),
        [1, 2, 2, 3]
    );
    assert_eq!(
        state.events.iter().filter(|s| *s == "GET job.gga").count(),
        2
    );
    Reader::open_pair(
        &state.objects["job.gga"].data[..],
        &state.objects["job.ggi"].data[..],
        Default::default(),
    )?
    .verify()
}

#[test]
fn job_lock_pause_source_change_and_explicit_cancel() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let (store, id) = resumable(&root, &server, 6 << 20)?;
    let client = client(&server);
    let mut stop = |_: Progress| {
        assert!(store.status(&id).unwrap().running);
        let err = store
            .resume(&id, &client, &mut OperationContext::new(&mut |_| {}))
            .unwrap_err();
        assert_eq!(JobFailure::from_error(&err), Some(JobFailure::Busy));
        store.pause(&id).unwrap();
    };
    let err = store
        .resume(&id, &client, &mut OperationContext::new(&mut stop))
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Cancelled);
    assert!(store.status(&id)?.pause_requested);
    std::fs::write(root.path().join("input.gga"), b"changed").unwrap();
    let err = store
        .resume(&id, &client, &mut OperationContext::new(&mut |_| {}))
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::SourceChanged);
    store.cancel(&id, &client)?;
    store.cancel(&id, &client)?;
    assert_eq!(store.status(&id)?.phase, JobPhase::Cancelled);
    let state = server.state.lock().unwrap();
    assert!(state.objects.is_empty());
    assert!(state.events.contains(&"DELETE job.gga".into()));
    Ok(())
}

#[test]
fn resume_after_ambiguous_commit_never_needs_original_archive() -> Result<()> {
    for lost in ["job.gga", "job.ggi"] {
        let root = tempfile::tempdir().unwrap();
        let server = Server::start();
        let (jobs, id) = resumable(&root, &server, 10)?;
        server.state.lock().unwrap().lose_response = Some(lost.into());
        let mut ignore = |_| {};
        let mut ctx = OperationContext::new(&mut ignore);
        assert!(jobs.resume(&id, &client(&server), &mut ctx).is_err());
        let err = jobs.cancel(&id, &client(&server)).unwrap_err();
        assert_eq!(JobFailure::from_error(&err), Some(JobFailure::Published));
        std::fs::remove_file(root.path().join("input.gga")).unwrap();
        let stats = jobs.resume(&id, &client(&server), &mut ctx)?;
        assert_eq!(stats.source_bytes_read, 0);
        assert_eq!(jobs.status(&id)?.phase, JobPhase::Completed);
        let state = server.state.lock().unwrap();
        assert_eq!(state.objects.len(), 2);
        assert_eq!(
            state
                .accepted
                .iter()
                .filter(|(k, _)| k == "job.gga")
                .count(),
            1
        );
        assert_eq!(
            state
                .accepted
                .iter()
                .filter(|(k, _)| k == "job.ggi")
                .count(),
            1
        );
    }
    Ok(())
}

#[test]
fn missing_multipart_or_truncated_spool_fails_closed() -> Result<()> {
    for expired in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let server = Server::start();
        let (store, id) = resumable(&root, &server, 10)?;
        server.state.lock().unwrap().lose_part = Some(1);
        let mut ignore = |_| {};
        let mut ctx = OperationContext::new(&mut ignore);
        assert!(store.resume(&id, &client(&server), &mut ctx).is_err());
        if expired {
            server.state.lock().unwrap().expired = true;
        } else {
            std::fs::write(
                root.path().join(format!(".gaga-upload-{id}/part")),
                b"short",
            )
            .unwrap();
        }
        let err = store.resume(&id, &client(&server), &mut ctx).unwrap_err();
        if expired {
            assert_eq!(
                JobFailure::from_error(&err),
                Some(JobFailure::MissingUpload)
            );
        } else {
            assert_eq!(err.kind(), ErrorKind::Integrity);
        }
        assert!(server.state.lock().unwrap().objects.is_empty());
    }
    Ok(())
}

#[test]
fn status_readers_do_not_look_like_workers() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let (jobs, id) = resumable(&root, &server, 32)?;
    let reader =
        std::fs::File::open(root.path().join(format!(".gaga-upload-{id}/worker.lock"))).unwrap();
    reader.lock_shared().unwrap();
    assert!(!jobs.status(&id)?.running);
    assert!(!jobs.list()?[0].running);
    Ok(())
}

#[test]
fn only_a_confirmed_foreign_412_allows_discard_after_completion_started() -> Result<()> {
    for (race, matching) in [(false, false), (true, false), (false, true)] {
        let root = tempfile::tempdir().unwrap();
        let server = Server::start();
        let (jobs, id) = resumable(&root, &server, 32)?;
        {
            let mut state = server.state.lock().unwrap();
            state.conflict = Some("job.gga".into());
            state.race = race;
            state.matching_conflict = matching;
        }
        let client = client(&server);
        assert!(
            jobs.resume(&id, &client, &mut OperationContext::new(&mut |_| {}))
                .is_err()
        );
        if race || matching {
            assert_eq!(jobs.status(&id)?.phase, JobPhase::Completing);
            assert_eq!(
                JobFailure::from_error(&jobs.cancel(&id, &client).unwrap_err()),
                Some(JobFailure::Published)
            );
        } else {
            jobs.cancel(&id, &client)?;
            assert_eq!(jobs.status(&id)?.phase, JobPhase::Cancelled);
            let state = server.state.lock().unwrap();
            assert!(state.events.contains(&"DELETE job.gga".into()));
            assert_eq!(state.objects.len(), 1);
            assert!(state.objects["job.gga"].headers.contains("different"));
        }
    }
    Ok(())
}

#[test]
fn missing_bucket_is_not_a_missing_or_aborted_upload() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let (jobs, id) = resumable(&root, &server, 32)?;
    let client = client(&server);
    server.state.lock().unwrap().lose_part = Some(1);
    assert!(
        jobs.resume(&id, &client, &mut OperationContext::new(&mut |_| {}))
            .is_err()
    );
    server.state.lock().unwrap().missing_bucket = true;
    let err = jobs
        .resume(&id, &client, &mut OperationContext::new(&mut |_| {}))
        .unwrap_err();
    assert_ne!(
        JobFailure::from_error(&err),
        Some(JobFailure::MissingUpload)
    );
    jobs.pause(&id)?;
    assert!(jobs.cancel(&id, &client).is_err());
    let jobs = UploadJobs::new(root.path())?;
    jobs.pause(&id)?;
    let status = jobs.status(&id)?;
    assert_eq!(status.phase, JobPhase::Cancelling);
    assert!(!status.pause_requested);
    server.state.lock().unwrap().missing_bucket = false;
    let before = server.state.lock().unwrap().events.len();
    let err = jobs
        .resume(&id, &client, &mut OperationContext::new(&mut |_| {}))
        .unwrap_err();
    assert_eq!(JobFailure::from_error(&err), Some(JobFailure::Cancelling));
    assert_eq!(server.state.lock().unwrap().events.len(), before);
    jobs.cancel(&id, &client)?;
    let after = server.state.lock().unwrap().events.len();
    assert!(after > before);
    jobs.cancel(&id, &client)?;
    jobs.pause(&id)?;
    let status = jobs.status(&id)?;
    assert_eq!(status.phase, JobPhase::Cancelled);
    assert!(!status.pause_requested);
    assert_eq!(server.state.lock().unwrap().events.len(), after);
    Ok(())
}

#[test]
fn interrupted_cleanup_never_regresses_to_publishing() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let (jobs, id) = resumable(&root, &server, 32)?;
    let client = client(&server);
    server.state.lock().unwrap().deny_cleanup = true;
    assert!(
        jobs.resume(&id, &client, &mut OperationContext::new(&mut |_| {}))
            .is_err()
    );
    assert_eq!(jobs.status(&id)?.phase, JobPhase::Cleanup);
    jobs.pause(&id)?;
    assert!(!jobs.status(&id)?.pause_requested);
    server.state.lock().unwrap().deny_index_head = true;
    assert!(
        jobs.resume(&id, &client, &mut OperationContext::new(&mut |_| {}))
            .is_err()
    );
    assert_eq!(jobs.status(&id)?.phase, JobPhase::Cleanup);
    Ok(())
}

#[test]
fn journal_insert_failure_releases_untracked_part() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let (jobs, id) = resumable(&root, &server, 32)?;
    let dir = root.path().join(format!(".gaga-upload-{id}"));
    let db = rusqlite::Connection::open(dir.join("job.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_insert BEFORE INSERT ON parts BEGIN SELECT RAISE(ABORT, 'injected failure'); END;").unwrap();
    let client = client(&server);
    assert!(
        jobs.resume(&id, &client, &mut OperationContext::new(&mut |_| {}))
            .is_err()
    );
    assert!(!dir.join("part").exists());
    db.execute_batch("DROP TRIGGER fail_insert").unwrap();
    jobs.resume(&id, &client, &mut OperationContext::new(&mut |_| {}))?;
    Ok(())
}

#[test]
fn missing_earlier_part_and_pending_later_part_both_recover() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let (jobs, id) = resumable(&root, &server, 6 << 20)?;
    let client = client(&server);
    server.state.lock().unwrap().lose_part = Some(2);
    assert!(
        jobs.resume(&id, &client, &mut OperationContext::new(&mut |_| {}))
            .is_err()
    );
    server.state.lock().unwrap().forget_first = true;
    let report = jobs.resume(&id, &client, &mut OperationContext::new(&mut |_| {}))?;
    assert_eq!(report.source_bytes_read, 5 << 20);
    assert_eq!(report.reused_bytes, 0);
    let state = server.state.lock().unwrap();
    assert_eq!(
        state.objects["job.gga"].data,
        std::fs::read(root.path().join("input.gga")).unwrap()
    );
    assert_eq!(
        state
            .accepted
            .iter()
            .filter(|(key, _)| key == "job.gga")
            .map(|(_, n)| *n)
            .collect::<Vec<_>>(),
        [1, 2, 2, 1]
    );
    Ok(())
}

fn direct_job(
    root: &tempfile::TempDir,
    server: &Server,
    compression: Compression,
) -> Result<(UploadJobs, String)> {
    let store = UploadJobs::new(root.path().join("jobs"))?;
    let mut options = PackOptions::s3(root.path().join("src"), "s3://photos/direct.gga".parse()?);
    options.compression = compression;
    let id = store.create_pack(
        &client(server),
        &options,
        TransferOptions {
            part_bytes: Some(5 << 20),
            ..Default::default()
        },
        Default::default(),
        &OperationContext::new(&mut |_| {}),
    )?;
    assert!(server.state.lock().unwrap().events.is_empty());
    assert!(store.status(&id)?.direct_pack);
    Ok((store, id))
}

#[test]
fn direct_pack_recovers_unacknowledged_part_inside_first_file() -> Result<()> {
    let mut bytes = vec![0; 11 << 20];
    let mut x = 123456789u64;
    for chunk in bytes.chunks_exact_mut(8) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        chunk.copy_from_slice(&x.to_le_bytes());
    }
    for compression in [Compression::Store, Compression::Zstandard] {
        let root = tempfile::tempdir().unwrap();
        let server = Server::start();
        std::fs::write(root.path().join("src"), &bytes).unwrap();
        let (jobs, id) = direct_job(&root, &server, compression)?;
        server.state.lock().unwrap().lose_part = Some(2);
        let mut ignore = |_| {};
        let mut ctx = OperationContext::new(&mut ignore);
        assert!(jobs.resume(&id, &client(&server), &mut ctx).is_err());
        let status = jobs.status(&id)?;
        assert_eq!(status.confirmed_bytes, 5 << 20);
        let dir = root.path().join(format!("jobs/.gaga-upload-{id}"));
        assert_eq!(dir.join("part").metadata().unwrap().len(), 5 << 20);
        let jobs = UploadJobs::new(root.path().join("jobs"))?;
        let report = jobs.resume(&id, &client(&server), &mut ctx)?;
        assert_eq!(report.reused_bytes, 5 << 20);
        assert_eq!(report.source_bytes_read, bytes.len() as u64);
        assert!(!dir.join("part").exists());
        assert!(!dir.join("inventory.sqlite").exists());
        let status = jobs.status(&id)?;
        assert_eq!(status.phase, JobPhase::Completed);
        let state = server.state.lock().unwrap();
        assert_eq!(
            state
                .accepted
                .iter()
                .filter(|(key, _)| key == "direct.gga")
                .map(|(_, n)| *n)
                .collect::<Vec<_>>(),
            [1, 2, 2, 3]
        );
        let a = &state.objects["direct.gga"].data;
        assert_eq!(status.archive_bytes, a.len() as u64);
        let r = Reader::open_pair(
            &a[..],
            &state.objects["direct.ggi"].data[..],
            Default::default(),
        )?;
        let mut actual = Vec::new();
        r.read_to("src", &mut actual)?;
        assert_eq!(actual, bytes);
        r.verify()?;
    }
    Ok(())
}

#[test]
fn direct_pack_reuses_partial_part_and_frozen_entries() -> Result<()> {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let src = root.path().join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("a"), b"saved").unwrap();
    std::fs::write(src.join("b"), b"pending").unwrap();
    let (jobs, id) = direct_job(&root, &server, Compression::Auto)?;
    let err = jobs
        .resume(
            &id,
            &client(&server),
            &mut OperationContext::new(&mut |p| {
                if p.completed_entries == 1 {
                    jobs.pause(&id).unwrap();
                }
            }),
        )
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Cancelled);
    let part = root.path().join(format!("jobs/.gaga-upload-{id}/part"));
    let original = std::fs::read(&part).unwrap();
    assert_eq!(original.len(), 37);
    std::fs::remove_file(src.join("a")).unwrap();
    std::fs::write(src.join("c"), b"ignored").unwrap();
    std::fs::write(&part, vec![0; 37]).unwrap();
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    assert_eq!(
        jobs.resume(&id, &client(&server), &mut ctx)
            .unwrap_err()
            .kind(),
        ErrorKind::Integrity
    );
    std::fs::write(&part, original).unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(&part)
        .unwrap()
        .write_all(b"uncommitted")
        .unwrap();
    let report = jobs.resume(&id, &client(&server), &mut ctx)?;
    assert_eq!(report.source_bytes_read, 7);
    let state = server.state.lock().unwrap();
    let r = Reader::open_pair(
        &state.objects["direct.gga"].data[..],
        &state.objects["direct.ggi"].data[..],
        Default::default(),
    )?;
    r.verify()?;
    assert_eq!(r.info().entry_count, 2);
    let mut bytes = Vec::new();
    r.read_to("a", &mut bytes)?;
    r.read_to("b", &mut bytes)?;
    assert_eq!(bytes, b"savedpending");
    Ok(())
}

#[test]
fn direct_pack_replays_an_interrupted_embedded_index_without_originals() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let src = root.path().join("src");
    // Leave just 32 bytes of the first part for the beginning of the index.
    std::fs::write(&src, vec![7; (5 << 20) - 64]).unwrap();
    let (jobs, id) = direct_job(&root, &server, Compression::Store)?;
    server.state.lock().unwrap().lose_part = Some(1);
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    assert!(jobs.resume(&id, &client(&server), &mut ctx).is_err());
    assert_eq!(jobs.status(&id)?.phase, JobPhase::Writing);
    std::fs::remove_file(&src).unwrap();
    let result = jobs.resume(&id, &client(&server), &mut ctx)?;
    assert_eq!(result.source_bytes_read, 0);
    let state = server.state.lock().unwrap();
    let a = &state.objects["direct.gga"].data;
    let i = &state.objects["direct.ggi"].data;
    assert!(a.ends_with(i));
    Reader::open_pair(&a[..], &i[..], Default::default())?.verify()
}

#[test]
fn direct_pack_stops_on_changed_input_or_divergent_replay_and_can_cancel() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let src = root.path().join("src");
    std::fs::write(&src, vec![7; 6 << 20]).unwrap();
    let (jobs, id) = direct_job(&root, &server, Compression::Store)?;
    let client = client(&server);
    let err = jobs
        .resume(
            &id,
            &client,
            &mut OperationContext::new(&mut |p| {
                if p.output_bytes >= 5 << 20 {
                    jobs.pause(&id).unwrap();
                }
            }),
        )
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Cancelled);
    let dir = root.path().join(format!("jobs/.gaga-upload-{id}"));
    assert!(!dir.join("part").exists());
    let db = rusqlite::Connection::open(dir.join("job.sqlite")).unwrap();
    db.execute("UPDATE packing SET replay=zeroblob(32)", [])
        .unwrap();
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    assert_eq!(
        jobs.resume(&id, &client, &mut ctx).unwrap_err().kind(),
        ErrorKind::SourceChanged
    );
    std::fs::write(src, b"changed").unwrap();
    assert_eq!(
        jobs.resume(&id, &client, &mut ctx).unwrap_err().kind(),
        ErrorKind::SourceChanged
    );
    assert_eq!(jobs.status(&id)?.confirmed_bytes, 5 << 20);
    server.state.lock().unwrap().forget_first = true;
    assert_eq!(
        jobs.resume(&id, &client, &mut ctx).unwrap_err().kind(),
        ErrorKind::Integrity
    );
    jobs.cancel(&id, &client)?;
    assert_eq!(jobs.status(&id)?.phase, JobPhase::Cancelled);
    assert!(!dir.join("inventory.sqlite").exists());
    let state = server.state.lock().unwrap();
    assert!(state.objects.is_empty());
    assert_eq!(state.accepted.len(), 1);
    assert!(state.events.iter().any(|e| e == "DELETE direct.gga"));
    Ok(())
}

#[test]
fn failed_part_journal_commit_preserves_prior_entry_boundary() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let src = root.path().join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("a"), b"first").unwrap();
    std::fs::write(src.join("b"), vec![9; 5 << 20]).unwrap();
    let (jobs, id) = direct_job(&root, &server, Compression::Store)?;
    let dir = root.path().join(format!("jobs/.gaga-upload-{id}"));
    let db = rusqlite::Connection::open(dir.join("job.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_insert BEFORE INSERT ON parts BEGIN SELECT RAISE(ABORT, 'injected failure'); END;").unwrap();
    let client = client(&server);
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    assert!(jobs.resume(&id, &client, &mut ctx).is_err());
    assert!(server.state.lock().unwrap().accepted.is_empty());
    assert_eq!(dir.join("part").metadata().unwrap().len(), 5 << 20);
    assert_eq!(
        db.query_row("SELECT durable FROM packing", [], |r| r.get::<_, u64>(0))
            .unwrap(),
        37
    );
    db.execute_batch("DROP TRIGGER fail_insert").unwrap();
    std::fs::remove_file(src.join("a")).unwrap();
    let stats = jobs.resume(&id, &client, &mut ctx)?;
    assert_eq!(stats.source_bytes_read, 5 << 20);
    let state = server.state.lock().unwrap();
    let a = &state.objects["direct.gga"].data;
    let i = &state.objects["direct.ggi"].data;
    Reader::open_pair(&a[..], &i[..], Default::default())?.verify()
}

#[test]
fn legacy_direct_job_normalizes_trailing_dot_before_reopening_source() -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let src = root.path().join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("input"), b"saved").unwrap();
    let (jobs, id) = direct_job(&root, &server, Compression::Store)?;
    let db = rusqlite::Connection::open(
        root.path()
            .join(format!("jobs/.gaga-upload-{id}/job.sqlite")),
    )
    .unwrap();
    db.execute(
        "UPDATE job SET source=?",
        [src.join(".").as_os_str().as_bytes()],
    )
    .unwrap();
    std::fs::rename(&src, root.path().join("original")).unwrap();
    std::os::unix::fs::symlink("original", &src).unwrap();
    let client = client(&server);
    let err = jobs
        .resume(&id, &client, &mut OperationContext::new(&mut |_| {}))
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::SourceChanged);
    assert!(server.state.lock().unwrap().accepted.is_empty());
    jobs.cancel(&id, &client)
}

// Return only the staging address. The original job store and input have
// both been removed before any recovery attempt.
fn orphan_stage(server: &Server) -> Result<S3Uri> {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("src"), b"from the original host").unwrap();
    let (jobs, id) = direct_job(&root, server, Compression::Store)?;
    server.state.lock().unwrap().conflict = Some("direct.ggi".into());
    let err = jobs
        .resume(
            &id,
            &client(server),
            &mut OperationContext::new(&mut |_| {}),
        )
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);
    let mut state = server.state.lock().unwrap();
    state.conflict = None;
    state.events.clear();
    let key = state
        .objects
        .keys()
        .find(|s| s.ends_with("/index.stage"))
        .unwrap();
    assert!(
        state.objects[key]
            .headers
            .contains("gagarchive-archive-composite-sha256")
    );
    format!("s3://photos/{key}").parse()
}

fn recover(server: &Server, stage: &S3Uri) -> Result<RecoveryReport> {
    client(server).recover_index(
        stage,
        Default::default(),
        &mut OperationContext::new(&mut |_| {}),
    )
}

#[test]
fn recovery_without_journal_publishes_only_the_detached_index() -> Result<()> {
    let server = Server::start();
    let stage = orphan_stage(&server)?;
    let report = recover(&server, &stage)?;
    assert_eq!(report.archive.key(), "direct.gga");
    assert_eq!(report.index.key(), "direct.ggi");
    assert!(!report.already_published);
    let state = server.state.lock().unwrap();
    assert_eq!(state.objects.len(), 2);
    assert!(!state.objects.contains_key(stage.key()));
    assert!(
        state
            .events
            .iter()
            .filter(|e| e.ends_with("direct.gga"))
            .all(|e| e == "HEAD direct.gga")
    );
    assert!(state.events.contains(&format!("GET {}", stage.key())));
    let a = &state.objects["direct.gga"];
    assert!(a.headers.contains("DEEP_ARCHIVE"));
    let i = &state.objects["direct.ggi"];
    assert!(i.headers.contains("STANDARD"));
    assert_eq!(report.index_size, i.data.len() as u64);
    Reader::open_pair(&a.data[..], &i.data[..], Default::default())?.verify()
}

#[test]
fn recovery_retries_uncertain_publication_and_cleanup_without_replacing_index() -> Result<()> {
    let server = Server::start();
    let stage = orphan_stage(&server)?;
    server.state.lock().unwrap().lose_response = Some("direct.ggi".into());
    assert!(recover(&server, &stage).is_err());
    {
        let mut state = server.state.lock().unwrap();
        assert!(state.objects.contains_key(stage.key()));
        state.objects.get_mut("direct.ggi").unwrap().data[0] ^= 1;
    }
    assert!(matches!(recover(&server,&stage),Err(e) if e.kind()==ErrorKind::AlreadyExists));
    {
        let mut state = server.state.lock().unwrap();
        assert!(state.objects.contains_key(stage.key()));
        state.objects.get_mut("direct.ggi").unwrap().data[0] ^= 1;
        state.deny_cleanup = true;
    }
    assert!(recover(&server, &stage).is_err());
    server.state.lock().unwrap().deny_cleanup = false;
    assert!(recover(&server, &stage)?.already_published);
    let state = server.state.lock().unwrap();
    assert_eq!(
        state
            .events
            .iter()
            .filter(|s| s.as_str() == "PUT direct.ggi")
            .count(),
        1
    );
    assert!(!state.objects.contains_key(stage.key()));
    Ok(())
}

#[test]
fn recovery_preserves_stage_on_invalid_data_metadata_or_missing_archive() -> Result<()> {
    let server = Server::start();
    let stage = orphan_stage(&server)?;
    let mut cold = server
        .state
        .lock()
        .unwrap()
        .objects
        .remove("direct.gga")
        .unwrap();
    assert!(matches!(recover(&server,&stage),Err(e) if e.kind()==ErrorKind::NotFound));
    let original = cold.headers.clone();
    cold.headers = cold
        .headers
        .replace("x-amz-checksum-sha256: ", "x-amz-checksum-sha256: changed");
    server
        .state
        .lock()
        .unwrap()
        .objects
        .insert("direct.gga".into(), cold);
    assert!(matches!(recover(&server,&stage),Err(e) if e.kind()==ErrorKind::Integrity));
    for key in ["gagarchive-job", "gagarchive-id"] {
        let altered = original.replace(&format!("{key}: "), &format!("{key}: incorrect"));
        server
            .state
            .lock()
            .unwrap()
            .objects
            .get_mut("direct.gga")
            .unwrap()
            .headers = altered;
        assert!(matches!(recover(&server,&stage),Err(e) if e.kind()==ErrorKind::Integrity));
    }
    {
        let mut state = server.state.lock().unwrap();
        state.objects.get_mut("direct.gga").unwrap().headers = original;
        let obj = state.objects.get_mut(stage.key()).unwrap();
        obj.data[0] ^= 1;
    }
    assert!(matches!(recover(&server,&stage),Err(e) if e.kind()==ErrorKind::Integrity));
    // Even a matching metadata digest cannot make a malformed index valid.
    {
        let mut state = server.state.lock().unwrap();
        let obj = state.objects.get_mut(stage.key()).unwrap();
        let incorrect = hex::encode(Sha256::digest(&obj.data));
        obj.data[0] ^= 1;
        let correct = hex::encode(Sha256::digest(&obj.data));
        obj.data[0] ^= 1;
        obj.headers = obj.headers.replace(&correct, &incorrect);
    }
    assert!(recover(&server, &stage).is_err());
    let state = server.state.lock().unwrap();
    assert!(state.objects.contains_key(stage.key()));
    assert!(!state.objects.contains_key("direct.ggi"));
    assert!(
        !state
            .events
            .iter()
            .any(|e| e.starts_with("POST ") || e.starts_with("DELETE "))
    );
    Ok(())
}

#[test]
fn recovery_stops_on_limits_cancellation_or_concurrent_destination() -> Result<()> {
    let server = Server::start();
    let stage = orphan_stage(&server)?;
    let mut options = RecoveryOptions::default();
    options.limits.read.max_output_bytes = 1;
    let client = client(&server);
    assert!(
        matches!(client.recover_index(&stage,options,&mut OperationContext::new(&mut |_|{})),Err(e) if e.kind()==ErrorKind::ResourceLimit)
    );
    assert!(
        !server
            .state
            .lock()
            .unwrap()
            .events
            .iter()
            .any(|s| s.starts_with("GET "))
    );
    let token = CancellationToken::default();
    assert!(
        matches!(client.recover_index(&stage,Default::default(),&mut OperationContext{cancellation:token.clone(),on_progress:&mut |_|token.cancel()}),Err(e) if e.kind()==ErrorKind::Cancelled)
    );
    server.state.lock().unwrap().conflict = Some("direct.ggi".into());
    assert!(matches!(recover(&server,&stage),Err(e) if e.kind()==ErrorKind::AlreadyExists));
    let state = server.state.lock().unwrap();
    assert!(state.objects.contains_key(stage.key()));
    assert!(!state.objects.contains_key("direct.ggi"));
    Ok(())
}

#[test]
fn recovery_rechecks_the_cold_archive_before_completion() -> Result<()> {
    let server = Server::start();
    let stage = orphan_stage(&server)?;
    let result = client(&server).recover_index(
        &stage,
        Default::default(),
        &mut OperationContext::new(&mut |_| {
            let mut state = server.state.lock().unwrap();
            let archive = state.objects.get_mut("direct.gga").unwrap();
            archive.headers = archive
                .headers
                .replace("ETag: \"done\"", "ETag: \"replaced\"");
        }),
    );
    assert!(matches!(result,Err(e) if e.kind()==ErrorKind::SourceChanged));
    let state = server.state.lock().unwrap();
    assert!(state.objects.contains_key(stage.key()));
    assert!(!state.objects.contains_key("direct.ggi"));
    assert!(state.events.iter().any(|e| e == "DELETE direct.ggi"));
    Ok(())
}

#[test]
fn recovery_conditional_delete_reports_source_changed() -> Result<()> {
    let server = Server::start();
    let stage = orphan_stage(&server)?;
    server
        .state
        .lock()
        .unwrap()
        .objects
        .get_mut(stage.key())
        .unwrap()
        .headers
        .push_str("x-amz-version-id: pinned\r\n");
    for error in [(412, "PreconditionFailed"), (404, "NoSuchVersion")] {
        server.state.lock().unwrap().delete_error = Some(error);
        assert!(matches!(recover(&server,&stage), Err(e) if e.kind()==ErrorKind::SourceChanged));
        let state = server.state.lock().unwrap();
        assert!(state.objects.contains_key(stage.key()));
        assert!(state.objects.contains_key("direct.ggi"));
    }
    assert!(recover(&server, &stage)?.already_published);
    Ok(())
}

#[test]
fn recovery_workspace_is_private() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let server = Server::start();
    let stage = orphan_stage(&server)?;
    let mut mode = None;
    client(&server).recover_index(
        &stage,
        RecoveryOptions {
            work_dir: Some(tmp.path().into()),
            ..Default::default()
        },
        &mut OperationContext::new(&mut |_| {
            let entry = tmp.path().read_dir().unwrap().next().unwrap().unwrap();
            mode = Some(entry.metadata().unwrap().permissions().mode() & 0o777);
        }),
    )?;
    assert_eq!(mode, Some(0o700));
    assert_eq!(tmp.path().read_dir().unwrap().count(), 0);
    Ok(())
}

#[test]
fn recovery_rejects_invalid_decoded_keys_as_corrupt_metadata() -> Result<()> {
    use base64::prelude::*;
    let server = Server::start();
    let stage = orphan_stage(&server)?;
    let headers = server.state.lock().unwrap().objects[stage.key()]
        .headers
        .clone();
    for bad in [
        "bad\0name.ggi".to_owned(),
        format!("{}.ggi", "a".repeat(1021)),
    ] {
        let altered = headers.replace(
            &BASE64_STANDARD.encode("direct.ggi"),
            &BASE64_STANDARD.encode(bad),
        );
        server
            .state
            .lock()
            .unwrap()
            .objects
            .get_mut(stage.key())
            .unwrap()
            .headers = altered;
        assert!(matches!(recover(&server,&stage),Err(e) if e.kind()==ErrorKind::Integrity));
    }
    assert!(
        server
            .state
            .lock()
            .unwrap()
            .events
            .iter()
            .all(|e| e == &format!("HEAD {}", stage.key()))
    );
    Ok(())
}

#[test]
fn recovery_rejects_uppercase_digest_before_downloading() -> Result<()> {
    let server = Server::start();
    let stage = orphan_stage(&server)?;
    {
        let mut state = server.state.lock().unwrap();
        let obj = state.objects.get_mut(stage.key()).unwrap();
        let digest = hex::encode(Sha256::digest(&obj.data));
        obj.headers = obj.headers.replace(&digest, &"A".repeat(64));
    }
    assert!(matches!(recover(&server,&stage),Err(e) if e.kind()==ErrorKind::Integrity));
    assert_eq!(
        server.state.lock().unwrap().events,
        [format!("HEAD {}", stage.key())]
    );
    Ok(())
}

#[test]
fn recovery_checks_encoding_before_fetch_and_detects_a_later_change() -> Result<()> {
    let server = Server::start();
    let stage = orphan_stage(&server)?;
    let encoding = "Content-Encoding: gzip\r\n";
    {
        let mut state = server.state.lock().unwrap();
        state
            .objects
            .get_mut(stage.key())
            .unwrap()
            .headers
            .push_str(encoding);
    }
    assert!(matches!(recover(&server,&stage),Err(e) if e.kind()==ErrorKind::Integrity));
    {
        let mut state = server.state.lock().unwrap();
        assert!(!state.events.iter().any(|e| e.starts_with("GET ")));
        let obj = state.objects.get_mut(stage.key()).unwrap();
        obj.headers = obj.headers.replace(encoding, "");
        state.encoded_get = true;
    }
    assert!(matches!(recover(&server,&stage),Err(e) if e.kind()==ErrorKind::SourceChanged));
    {
        let mut state = server.state.lock().unwrap();
        state.encoded_get = false;
        let obj = state.objects.get_mut(stage.key()).unwrap();
        obj.headers.push_str("Content-Encoding: Identity\r\n");
        state.deny_cleanup = true;
    }
    assert!(recover(&server, &stage).is_err());
    {
        let mut state = server.state.lock().unwrap();
        state.deny_cleanup = false;
        state.events.clear();
        state
            .objects
            .get_mut("direct.ggi")
            .unwrap()
            .headers
            .push_str(encoding);
    }
    assert!(matches!(recover(&server,&stage),Err(e) if e.kind()==ErrorKind::AlreadyExists));
    let state = server.state.lock().unwrap();
    assert!(state.objects.contains_key(stage.key()));
    assert!(!state.events.iter().any(|e| e.starts_with("GET ")));
    Ok(())
}

#[cfg(target_os = "macos")]
#[path = "../../../tests/support/limited_volume.rs"]
mod limited_volume;

#[cfg(target_os = "macos")]
#[test]
#[ignore = "mounts a disposable 32 MiB disk image"]
fn real_disk_full_resumes_direct_pack_after_confirmed_part() -> Result<()> {
    let volume = limited_volume::Volume::new();
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("payload");
    let data = vec![63; 8 << 20];
    std::fs::write(&source, &data).unwrap();
    let mut options = PackOptions::s3(&source, "s3://photos/space.gga".parse()?);
    options.compression = Compression::Store;
    let store = UploadJobs::new(volume.path().join("jobs"))?;
    let id = store.create_pack(
        &client(&server),
        &options,
        TransferOptions {
            part_bytes: Some(5 << 20),
            ..Default::default()
        },
        Default::default(),
        &OperationContext::new(&mut |_| {}),
    )?;
    let mut reserve = None;
    let err = store
        .resume(
            &id,
            &client(&server),
            &mut OperationContext::new(&mut |p| {
                if p.output_bytes == 5 << 20 && reserve.is_none() {
                    reserve = Some(volume.reserve_space());
                }
            }),
        )
        .unwrap_err();
    limited_volume::assert_disk_full(&err);
    reserve.unwrap().close().unwrap();
    assert_eq!(store.status(&id)?.confirmed_bytes, 5 << 20);
    assert!(server.state.lock().unwrap().objects.is_empty());
    let reopened = UploadJobs::new(volume.path().join("jobs"))?;
    let stats = reopened.resume(
        &id,
        &client(&server),
        &mut OperationContext::new(&mut |_| {}),
    )?;
    assert_eq!(stats.reused_bytes, 5 << 20);
    let state = server.state.lock().unwrap();
    assert_eq!(
        state
            .accepted
            .iter()
            .filter(|(k, _)| k == "space.gga")
            .map(|(_, n)| *n)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    let r = Reader::open_pair(
        &state.objects["space.gga"].data[..],
        &state.objects["space.ggi"].data[..],
        Default::default(),
    )?;
    r.verify()?;
    let mut actual = Vec::new();
    r.read_to("payload", &mut actual)?;
    assert_eq!(actual, data);
    Ok(())
}

#[test]
fn expired_session_preserves_receipts_and_pending_part() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let (store, id) = resumable(&root, &server, 6 << 20)?;
    server.state.lock().unwrap().expire_part = Some(2);
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    let err = store.resume(&id, &client(&server), &mut ctx).unwrap_err();
    assert_eq!(AwsError::from_error(&err), Some(AwsError::ExpiredSession));
    assert_eq!(store.status(&id)?.confirmed_bytes, 5 << 20);
    let original = std::fs::read(root.path().join("input.gga")).unwrap();
    std::fs::remove_file(root.path().join("input.gga")).unwrap();
    let jobs = UploadJobs::new(root.path())?;
    let stats = jobs.resume(&id, &client(&server), &mut ctx)?;
    assert_eq!(stats.reused_bytes, 5 << 20);
    assert_eq!(stats.source_bytes_read, 0);
    let state = server.state.lock().unwrap();
    assert_eq!(state.objects["job.gga"].data, original);
    assert_eq!(
        state
            .accepted
            .iter()
            .filter(|(key, _)| key == "job.gga")
            .map(|(_, n)| *n)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    Ok(())
}

#[test]
fn bounded_retries_replay_the_pending_part() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start();
    let (store, id) = resumable(&root, &server, 32)?;
    let attempts = || {
        server
            .state
            .lock()
            .unwrap()
            .events
            .iter()
            .filter(|s| *s == "PUT job.gga")
            .count()
    };
    server.state.lock().unwrap().transient_part_failures = 2;
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    assert!(
        store
            .resume(&id, &client_with_attempts(&server, 2), &mut ctx)
            .is_err()
    );
    assert_eq!(attempts(), 2);
    assert_eq!(store.status(&id)?.confirmed_bytes, 0);
    assert!(server.state.lock().unwrap().accepted.is_empty());
    let original = std::fs::read(root.path().join("input.gga")).unwrap();
    std::fs::remove_file(root.path().join("input.gga")).unwrap();
    server.state.lock().unwrap().transient_part_failures = 1;
    let stats = store.resume(&id, &client_with_attempts(&server, 2), &mut ctx)?;
    assert_eq!(stats.source_bytes_read, 0);
    assert_eq!(attempts(), 4);
    let state = server.state.lock().unwrap();
    assert_eq!(state.objects["job.gga"].data, original);
    assert_eq!(
        state
            .accepted
            .iter()
            .filter(|(key, _)| key == "job.gga")
            .count(),
        1
    );
    Ok(())
}
