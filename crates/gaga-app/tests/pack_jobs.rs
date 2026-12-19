use gaga_app::{
    Compression, ErrorKind, JobFailure, JobPhase, OperationContext, PackJobs, PackOptions, Result,
};
use gaga_core::Reader;
use std::{
    fs,
    io::Write,
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
};

fn partial(root: &Path) -> PathBuf {
    fs::read_dir(root)
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_str().unwrap().starts_with(".gaga-output-"))
        .unwrap()
        .path()
        .join("archive.partial")
}

#[test]
fn frozen_tree_reopens_after_pause_and_reuses_completed_input() -> Result<()> {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let src = root.join("src");
    fs::create_dir_all(src.join("β")).unwrap();
    fs::write(src.join("a"), b"first").unwrap();
    fs::write(src.join("β/b"), b"second").unwrap();
    let mut options = PackOptions::new(&src, root.join("test.gga"));
    options.create_external_index = true;
    let jobs = PackJobs::new(root.join("jobs"))?;
    let id = jobs.create_pack(&options, &OperationContext::new(&mut |_| {}))?;
    let err = jobs
        .resume(
            &id,
            &mut OperationContext::new(&mut |p| {
                if p.completed_entries == 1 {
                    assert!(jobs.status(&id).unwrap().running);
                    let busy = jobs
                        .resume(&id, &mut OperationContext::new(&mut |_| {}))
                        .unwrap_err();
                    assert_eq!(JobFailure::from_error(&busy), Some(JobFailure::Busy));
                    assert_eq!(
                        JobFailure::from_error(&jobs.cancel(&id).unwrap_err()),
                        Some(JobFailure::Busy)
                    );
                    jobs.pause(&id).unwrap();
                }
            }),
        )
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Cancelled);
    assert!(!options.destination.exists());
    fs::remove_file(src.join("a")).unwrap();
    fs::write(src.join("β/new"), b"ignored").unwrap();
    let jobs = PackJobs::new(root.join("jobs"))?;
    let status = jobs.list()?.pop().unwrap();
    assert_eq!((status.completed_entries, status.total_entries), (1, 3));
    assert!(!status.running && status.pause_requested);
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    let report = jobs.resume(&id, &mut ctx)?;
    assert_eq!(jobs.resume(&id, &mut ctx)?, report);
    jobs.cancel(&id)?;
    assert_eq!(jobs.status(&id)?.phase, JobPhase::Completed);
    let a = fs::read(&options.destination).unwrap();
    let i = fs::read(root.join("test.ggi")).unwrap();
    let reader = Reader::open_pair(&a[..], &i[..], Default::default())?;
    reader.verify()?;
    assert_eq!(reader.info().archive_id, report.archive_id);
    assert_eq!(reader.info().entry_count, 3);
    let mut data = Vec::new();
    reader.read_to("a", &mut data)?;
    reader.read_to("β/b", &mut data)?;
    assert_eq!(data, b"firstsecond");
    assert!(reader.lookup("β/new").is_err());
    Ok(())
}

#[test]
fn interrupted_file_replays_store_and_zstd_and_discards_uncommitted_tail() -> Result<()> {
    let mut data = vec![0; 5 << 20];
    let mut x = 123456789u64;
    for block in data.chunks_exact_mut(8) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        block.copy_from_slice(&x.to_le_bytes());
    }
    for compression in [Compression::Store, Compression::Zstandard] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("input"), &data).unwrap();
        let mut options = PackOptions::new(root.join("input"), root.join("test.gga"));
        options.compression = compression;
        let jobs = PackJobs::new(root.join("jobs"))?;
        let id = jobs.create_pack(&options, &OperationContext::new(&mut |_| {}))?;
        let err = jobs
            .resume(
                &id,
                &mut OperationContext::new(&mut |p| {
                    if p.output_bytes >= 4 << 20 && p.completed_entries == 0 {
                        jobs.pause(&id).unwrap();
                    }
                }),
            )
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Cancelled);
        let status = jobs.status(&id)?;
        assert_eq!(status.completed_entries, 0);
        assert!(status.durable_bytes >= 4 << 20);
        let path = partial(root);
        let bytes = fs::read(&path).unwrap();
        assert_eq!(bytes.len() as u64, status.durable_bytes);
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&vec![9; 2 << 20])
            .unwrap();
        let jobs = PackJobs::new(root.join("jobs"))?;
        jobs.resume(&id, &mut OperationContext::new(&mut |_| {}))?;
        let a = fs::read(options.destination).unwrap();
        assert!(a.starts_with(&bytes));
        let reader = Reader::open(&a[..], Default::default())?;
        reader.verify()?;
        let mut actual = Vec::new();
        reader.read_to("input", &mut actual)?;
        assert_eq!(actual, data);
        assert!(!path.exists());
    }
    Ok(())
}

#[test]
fn changed_or_missing_pending_input_never_publishes() -> Result<()> {
    for removed in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let options = PackOptions::new(root.join("input"), root.join("out.gga"));
        fs::write(&options.source, b"one").unwrap();
        let jobs = PackJobs::new(root.join("jobs"))?;
        let mut ignore = |_| {};
        let mut ctx = OperationContext::new(&mut ignore);
        let id = jobs.create_pack(&options, &ctx)?;
        if removed {
            fs::remove_file(&options.source).unwrap();
        } else {
            fs::write(&options.source, b"changed").unwrap();
        }
        assert_eq!(
            jobs.resume(&id, &mut ctx).unwrap_err().kind(),
            ErrorKind::SourceChanged
        );
        assert!(!options.destination.exists());
        let path = partial(root);
        jobs.cancel(&id)?;
        jobs.cancel(&id)?;
        assert!(!path.exists());
        assert_eq!(
            JobFailure::from_error(&jobs.resume(&id, &mut ctx).unwrap_err()),
            Some(JobFailure::Cancelled)
        );
    }
    Ok(())
}

#[test]
fn corrupt_or_short_checkpoint_is_rejected_before_append() -> Result<()> {
    for shortened in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let options = PackOptions::new(root.join("input"), root.join("out.gga"));
        fs::write(&options.source, b"abcdef").unwrap();
        let jobs = PackJobs::new(root.join("jobs"))?;
        let id = jobs.create_pack(&options, &OperationContext::new(&mut |_| {}))?;
        let err = jobs
            .resume(
                &id,
                &mut OperationContext::new(&mut |p| {
                    if p.completed_entries == 1 {
                        jobs.pause(&id).unwrap();
                    }
                }),
            )
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Cancelled);
        let path = partial(root);
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        if shortened {
            file.set_len(10).unwrap();
        } else {
            file.write_all_at(&[0], 32).unwrap();
        }
        assert_eq!(
            jobs.resume(&id, &mut OperationContext::new(&mut |_| {}))
                .unwrap_err()
                .kind(),
            ErrorKind::Integrity
        );
        assert!(!options.destination.exists());
        jobs.cancel(&id)?;
    }
    Ok(())
}

#[test]
fn late_index_collision_can_only_finish_our_own_pair() -> Result<()> {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut options = PackOptions::new(root.join("input"), root.join("out.gga"));
    fs::write(&options.source, b"abcdef").unwrap();
    options.create_external_index = true;
    let index = root.join("out.ggi");
    let jobs = PackJobs::new(root.join("jobs"))?;
    let id = jobs.create_pack(&options, &OperationContext::new(&mut |_| {}))?;
    let err = jobs
        .resume(
            &id,
            &mut OperationContext::new(&mut |p| {
                if p.completed_entries == 1 && !index.exists() {
                    fs::write(&index, b"foreign").unwrap();
                }
            }),
        )
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);
    assert_eq!(jobs.status(&id)?.phase, JobPhase::Publishing);
    assert_eq!(fs::read(&index).unwrap(), b"foreign");
    assert_eq!(
        JobFailure::from_error(&jobs.cancel(&id).unwrap_err()),
        Some(JobFailure::Published)
    );
    let ino = options.destination.metadata().unwrap().ino();
    fs::remove_file(&index).unwrap();
    fs::remove_file(&options.source).unwrap();
    let jobs = PackJobs::new(root.join("jobs"))?;
    jobs.resume(&id, &mut OperationContext::new(&mut |_| {}))?;
    assert_eq!(options.destination.metadata().unwrap().ino(), ino);
    let a = fs::read(&options.destination).unwrap();
    let i = fs::read(index).unwrap();
    Reader::open_pair(&a[..], &i[..], Default::default())?.verify()
}

#[test]
fn foreign_archive_blocks_publication_but_allows_discarding_staging() -> Result<()> {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let options = PackOptions::new(root.join("input"), root.join("out.gga"));
    fs::write(&options.source, b"abcdef").unwrap();
    let jobs = PackJobs::new(root.join("jobs"))?;
    let id = jobs.create_pack(&options, &OperationContext::new(&mut |_| {}))?;
    let path = partial(root);
    let err = jobs
        .resume(
            &id,
            &mut OperationContext::new(&mut |p| {
                if p.completed_entries == 1 && !options.destination.exists() {
                    fs::write(&options.destination, b"foreign").unwrap();
                }
            }),
        )
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);
    assert_eq!(jobs.status(&id)?.phase, JobPhase::Publishing);
    jobs.cancel(&id)?;
    assert!(!path.exists());
    assert_eq!(fs::read(options.destination).unwrap(), b"foreign");
    Ok(())
}

#[test]
fn job_store_cannot_become_part_of_the_inventory() -> Result<()> {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let options = PackOptions::new(root.join("src"), root.join("out.gga"));
    let jobs = PackJobs::new(options.source.join("jobs"))?;
    let err = jobs
        .create_pack(&options, &OperationContext::new(&mut |_| {}))
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Unsupported);
    assert!(jobs.list()?.is_empty());
    Ok(())
}

#[test]
fn interrupted_publication_rechecks_the_staged_archive() -> Result<()> {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let options = PackOptions::new(root.join("empty"), root.join("out.gga"));
    fs::create_dir(&options.source).unwrap();
    let jobs = PackJobs::new(root.join("jobs"))?;
    let id = jobs.create_pack(&options, &OperationContext::new(&mut |_| {}))?;
    let token = gaga_app::CancellationToken::default();
    let mut stop = |p: gaga_app::Progress| {
        if p.output_bytes > 0 {
            token.cancel();
        }
    };
    let err = jobs
        .resume(
            &id,
            &mut OperationContext {
                cancellation: token.clone(),
                on_progress: &mut stop,
            },
        )
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Cancelled);
    assert_eq!(jobs.status(&id)?.phase, JobPhase::Publishing);
    assert!(!options.destination.exists());
    let path = partial(root);
    let bytes = fs::read(&path).unwrap();
    fs::write(&path, vec![0; bytes.len()]).unwrap();
    assert_eq!(
        jobs.resume(&id, &mut OperationContext::new(&mut |_| {}))
            .unwrap_err()
            .kind(),
        ErrorKind::Integrity
    );
    assert!(!options.destination.exists());
    fs::write(path, &bytes).unwrap();
    let report = jobs.resume(&id, &mut OperationContext::new(&mut |_| {}))?;
    assert_eq!(report.entries, 0);
    assert_eq!(fs::read(&options.destination).unwrap(), bytes);
    Ok(())
}

fn small_job(root: &Path) -> Result<(PackJobs, String)> {
    let source = root.join("src");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("a"), b"payload").unwrap();
    let store = PackJobs::new(root.join("jobs"))?;
    let id = store.create_pack(
        &PackOptions::new(source, root.join("out.gga")),
        &OperationContext::new(&mut |_| {}),
    )?;
    Ok((store, id))
}

#[test]
fn publication_checks_staged_type_and_length() -> Result<()> {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let (store, id) = small_job(root)?;
    let token = gaga_app::CancellationToken::default();
    let err = store
        .resume(
            &id,
            &mut OperationContext {
                cancellation: token.clone(),
                on_progress: &mut |_| {
                    if store.status(&id).unwrap().phase == JobPhase::Publishing {
                        token.cancel();
                    }
                },
            },
        )
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Cancelled);
    let path = partial(root);
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(31)
        .unwrap();
    for directory in [false, true] {
        if directory {
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
        }
        let err = store
            .resume(&id, &mut OperationContext::new(&mut |_| {}))
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Integrity);
        assert!(!root.join("out.gga").exists());
    }
    Ok(())
}

#[test]
fn reopening_root_preserves_io_errors() -> Result<()> {
    // Produce ENAMETOOLONG even on test runners with elevated permissions.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let (store, id) = small_job(root)?;
    let db =
        rusqlite::Connection::open(root.join(format!("jobs/.gaga-pack-{id}/job.sqlite"))).unwrap();
    db.execute(
        "UPDATE job SET source=?",
        [format!("/{}", "a".repeat(8192)).into_bytes()],
    )
    .unwrap();
    let err = store
        .resume(&id, &mut OperationContext::new(&mut |_| {}))
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Unavailable);
    let cause = std::error::Error::source(&err)
        .unwrap()
        .downcast_ref::<std::io::Error>()
        .unwrap();
    assert_eq!(
        cause.raw_os_error(),
        Some(rustix::io::Errno::NAMETOOLONG.raw_os_error())
    );
    Ok(())
}

#[test]
fn dangling_source_links_are_unsupported_in_both_modes() -> Result<()> {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::os::unix::fs::symlink("missing", root.join("link")).unwrap();
    let store = PackJobs::new(root.join("jobs"))?;
    for name in ["link", "link/", "link/."] {
        let opts = PackOptions::new(root.join(name), root.join("out.gga"));
        let mut ignore = |_| {};
        let mut ctx = OperationContext::new(&mut ignore);
        assert_eq!(
            gaga_app::pack(&opts, &mut ctx).unwrap_err().kind(),
            ErrorKind::Unsupported
        );
        assert_eq!(
            store.create_pack(&opts, &ctx).unwrap_err().kind(),
            ErrorKind::Unsupported
        );
    }
    assert!(store.list()?.is_empty());
    Ok(())
}

#[test]
fn invalid_boundary_never_truncates_the_partial_header() -> Result<()> {
    use sha2::{Digest, Sha256};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let (store, id) = small_job(root)?;
    let db =
        rusqlite::Connection::open(root.join(format!("jobs/.gaga-pack-{id}/job.sqlite"))).unwrap();
    let path = partial(root);
    let original = [42; 64];
    fs::write(&path, original).unwrap();
    for n in [16, 48] {
        db.execute(
            "UPDATE job SET durable=?,boundary=16,digest=?",
            rusqlite::params![n, Sha256::digest(&original[..n]).to_vec()],
        )
        .unwrap();
        let err = store
            .resume(&id, &mut OperationContext::new(&mut |_| {}))
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Integrity);
        assert_eq!(fs::read(&path).unwrap(), original);
    }
    Ok(())
}

#[test]
fn cancelled_resume_keeps_pending_pause() -> Result<()> {
    let tmp = tempfile::tempdir().unwrap();
    let (store, id) = small_job(tmp.path())?;
    store.pause(&id)?;
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    ctx.cancellation.cancel();
    assert_eq!(
        store.resume(&id, &mut ctx).unwrap_err().kind(),
        ErrorKind::Cancelled
    );
    assert!(store.status(&id)?.pause_requested);
    Ok(())
}

#[test]
fn listing_ignores_symlinked_job_directories() -> Result<()> {
    let tmp = tempfile::tempdir().unwrap();
    let (store, id) = small_job(tmp.path())?;
    let jobs = tmp.path().join("jobs");
    std::os::unix::fs::symlink(
        jobs.join(format!(".gaga-pack-{id}")),
        jobs.join(".gaga-pack-p-01234567890123456789"),
    )
    .unwrap();
    let listed = store.list()?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, id);
    Ok(())
}

#[cfg(target_os = "macos")]
#[path = "../../../tests/support/limited_volume.rs"]
mod limited_volume;

#[cfg(target_os = "macos")]
#[test]
#[ignore = "mounts a disposable 32 MiB disk image"]
fn real_disk_full_reopens_local_checkpoint() -> Result<()> {
    let volume = limited_volume::Volume::new();
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("payload");
    let data = vec![31; 8 << 20];
    fs::write(&source, &data).unwrap();
    let mut options = PackOptions::new(source, volume.path().join("out.gga"));
    options.compression = Compression::Store;
    options.create_external_index = true;
    let jobs = PackJobs::new(root.path().join("jobs"))?;
    let id = jobs.create_pack(&options, &OperationContext::new(&mut |_| {}))?;
    let mut reserve = None;
    let err = jobs
        .resume(
            &id,
            &mut OperationContext::new(&mut |p| {
                if p.output_bytes >= 4 << 20 && reserve.is_none() {
                    reserve = Some(volume.reserve_space());
                }
            }),
        )
        .unwrap_err();
    limited_volume::assert_disk_full(&err);
    assert!(!options.destination.exists());
    assert!(!volume.path().join("out.ggi").exists());
    let checkpoint = jobs.status(&id)?.durable_bytes;
    assert!((4 << 20..8 << 20).contains(&checkpoint));
    reserve.unwrap().close().unwrap();
    let jobs = PackJobs::new(root.path().join("jobs"))?;
    let mut first = None;
    jobs.resume(
        &id,
        &mut OperationContext::new(&mut |p| {
            first.get_or_insert(p.output_bytes);
        }),
    )?;
    assert_eq!(first, Some(checkpoint));
    let a = fs::read(&options.destination).unwrap();
    let i = fs::read(volume.path().join("out.ggi")).unwrap();
    let r = Reader::open_pair(&a[..], &i[..], Default::default())?;
    r.verify()?;
    let mut actual = Vec::new();
    r.read_to("payload", &mut actual)?;
    assert_eq!(actual, data);
    Ok(())
}

#[test]
fn interrupted_cancel_blocks_resume_until_cleanup_is_retried() -> Result<()> {
    let tmp = tempfile::tempdir().unwrap();
    let (store, id) = small_job(tmp.path())?;
    let work = partial(tmp.path()).parent().unwrap().to_owned();
    let blocker = work.join("unexpected");
    fs::write(&blocker, "keep").unwrap();
    store.pause(&id)?;
    assert!(store.cancel(&id).is_err());
    let store = PackJobs::new(tmp.path().join("jobs"))?;
    store.pause(&id)?;
    let status = store.status(&id)?;
    assert_eq!(status.phase, JobPhase::Cancelling);
    assert!(!status.pause_requested);
    let err = store
        .resume(&id, &mut OperationContext::new(&mut |_| {}))
        .unwrap_err();
    assert_eq!(JobFailure::from_error(&err), Some(JobFailure::Cancelling));
    assert!(!tmp.path().join("out.gga").exists());
    fs::remove_file(blocker).unwrap();
    store.cancel(&id)?;
    store.cancel(&id)?;
    assert!(!work.exists());
    assert_eq!(store.status(&id)?.phase, JobPhase::Cancelled);
    Ok(())
}

#[test]
fn legacy_cancelled_journal_can_finish_pending_cleanup() -> Result<()> {
    let tmp = tempfile::tempdir().unwrap();
    let (store, id) = small_job(tmp.path())?;
    let dir = tmp.path().join("jobs").join(format!(".gaga-pack-{id}"));
    let spool = partial(tmp.path());
    rusqlite::Connection::open(dir.join("job.sqlite"))
        .unwrap()
        .execute("UPDATE job SET phase='cancelled'", [])
        .unwrap();
    store.cancel(&id)?;
    assert!(!dir.join("inventory.sqlite").exists());
    assert!(!spool.exists());
    assert_eq!(store.status(&id)?.phase, JobPhase::Cancelled);
    Ok(())
}
