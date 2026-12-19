#[path = "../../../tests/support/local.rs"]
mod fixture;
use gaga_app::*;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

fn vector(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/vectors")
        .join(name)
}

#[test]
fn local_cycle_without_executable() -> Result<()> {
    let job = fixture::photos();
    let root = job.path();
    let photos = root.join("photos");
    let target = root.join("photos.gga");
    let file = photos.join("2024/birthday.jpg");
    let time = UNIX_EPOCH + Duration::new(1700000000, 0);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
    fs::File::open(&file).unwrap().set_modified(time).unwrap();
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    let packed = pack(&PackOptions::new(&photos, &target), &mut ctx)?;
    assert_eq!(packed.entries, 5);
    let archive = ArchiveOptions::new(&target);
    let sidecar = index(&archive, None, &mut ctx)?.destination;
    assert!(
        fs::read(&target)
            .unwrap()
            .ends_with(&fs::read(&sidecar).unwrap())
    );
    let disconnected = root.join("offline");
    fs::rename(&target, &disconnected).unwrap();
    let mut listing = Vec::new();
    list(&ArchiveOptions::new(&sidecar), None, &mut ctx, |e| {
        listing.push(e.clone());
        Ok(())
    })?;
    assert_eq!(
        listing.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
        ["2024", "2024-", "2024/birthday.jpg", "2024/empty", "🐣"]
    );
    assert_eq!(listing[1].codec, Codec::Store);
    assert_eq!(listing[2].codec, Codec::Zstandard);
    fs::rename(&disconnected, &target).unwrap();
    assert_eq!(
        verify(&archive, &mut ctx)?.info.archive_id,
        packed.archive_id
    );
    for (folder, path) in [
        ("one", Some("2024/birthday.jpg")),
        ("tree", Some("2024")),
        ("all", None),
    ] {
        let mut request = ExtractOptions::new(&target);
        request.destination = root.join(folder);
        request.path = path.map(String::from);
        extract(&request, &mut ctx)?;
        let out = request.destination.join("2024/birthday.jpg");
        assert_eq!(fs::read(&out).unwrap(), fs::read(&file).unwrap());
        assert_eq!(out.metadata().unwrap().modified().unwrap(), time);
        assert_eq!(out.metadata().unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(
            request.destination.join("2024/empty").is_dir(),
            folder != "one"
        );
        assert_eq!(request.destination.join("2024-").is_file(), folder == "all");
    }
    Ok(())
}

#[test]
fn paired_output_inside_input_excludes_own_scratch_and_cannot_clobber() -> Result<()> {
    let job = fixture::photos();
    let photos = job.path().join("photos");
    let mut options = PackOptions::new(&photos, photos.join("copy.gga"));
    options.create_external_index = true;
    let report = pack(&options, &mut OperationContext::new(&mut |_| {}))?;
    assert_eq!(report.entries, 5);
    assert!(photos.join("copy.ggi").is_file());
    let archive = ArchiveOptions::new(&options.destination);
    assert_eq!(
        pack(&options, &mut OperationContext::new(&mut |_| {}))
            .unwrap_err()
            .kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(
        index(&archive, None, &mut OperationContext::new(&mut |_| {}))
            .unwrap_err()
            .kind(),
        ErrorKind::AlreadyExists
    );
    verify(&archive, &mut OperationContext::new(&mut |_| {}))?;
    Ok(())
}

#[test]
fn changes_cancellation_and_limits_never_publish_an_incomplete_archive() {
    let job = fixture::photos();
    let file = job.path().join("photos/2024/birthday.jpg");
    let mut options = PackOptions::new(&file, job.path().join("out.gga"));
    let mut ctx = OperationContext {
        cancellation: Default::default(),
        on_progress: &mut |_| fs::write(&file, b"short").unwrap(),
    };
    assert_eq!(
        pack(&options, &mut ctx).unwrap_err().kind(),
        ErrorKind::SourceChanged
    );
    let token = CancellationToken::default();
    let mut ctx = OperationContext {
        cancellation: token.clone(),
        on_progress: &mut |event| {
            if event.completed_entries > 0 {
                token.cancel();
            }
        },
    };
    assert_eq!(
        pack(&options, &mut ctx).unwrap_err().kind(),
        ErrorKind::Cancelled
    );
    options.limits.read.max_output_bytes = 3;
    assert_eq!(
        pack(&options, &mut OperationContext::new(&mut |_| {}))
            .unwrap_err()
            .kind(),
        ErrorKind::ResourceLimit
    );
    assert!(!options.destination.exists());
    assert_eq!(fs::read_dir(job.path()).unwrap().count(), 1);
}

#[test]
fn late_destination_conflict_cannot_replace_a_file() {
    let job = fixture::photos();
    let path = job.path().join("out.gga");
    let options = PackOptions::new(job.path().join("photos"), &path);
    let mut ctx = OperationContext {
        cancellation: Default::default(),
        on_progress: &mut |p| {
            if p.completed_entries == 0 {
                fs::write(&path, b"existing").unwrap();
            }
        },
    };
    assert_eq!(
        pack(&options, &mut ctx).unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(&path).unwrap(), b"existing");
}

#[test]
fn packing_a_directory_symlink_with_a_trailing_slash_is_rejected() {
    let job = fixture::photos();
    let root = job.path();
    symlink("photos", root.join("link")).unwrap();
    for name in ["link", "link/", "link/."] {
        let options = PackOptions::new(root.join(name), root.join("out.gga"));
        assert_eq!(
            pack(&options, &mut OperationContext::new(&mut |_| {}))
                .unwrap_err()
                .kind(),
            ErrorKind::Unsupported
        );
        assert!(!options.destination.exists());
    }
}

#[test]
fn no_symlink_escape_or_overwrite() -> Result<()> {
    let job = fixture::photos();
    let root = job.path();
    let mut options = ExtractOptions::new(vector("directories.gga"));
    options.destination = root.to_path_buf();
    options.path = Some("d/sub/a".into());
    let outside = fixture::workspace();
    symlink(outside.path(), root.join("d")).unwrap();
    assert!(extract(&options, &mut OperationContext::new(&mut |_| {})).is_err());
    assert!(!outside.path().join("sub").exists());
    assert_eq!(
        pack(
            &PackOptions::new(root, outside.path().join("bad.gga")),
            &mut OperationContext::new(&mut |_| {})
        )
        .unwrap_err()
        .kind(),
        ErrorKind::Unsupported
    );
    fs::remove_file(root.join("d")).unwrap();
    fs::create_dir_all(root.join("d/sub")).unwrap();
    fs::write(root.join("d/sub/a"), b"existing").unwrap();
    assert_eq!(
        extract(&options, &mut OperationContext::new(&mut |_| {}))
            .unwrap_err()
            .kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(root.join("d/sub/a")).unwrap(), b"existing");
    Ok(())
}

#[test]
fn corrupt_data_is_never_published_and_index_needs_no_payload_decode() -> Result<()> {
    let job = fixture::workspace();
    let mut options = ExtractOptions::new(vector("invalid/content.gga"));
    options.destination = job.path().to_path_buf();
    assert_eq!(
        extract(&options, &mut OperationContext::new(&mut |_| {}))
            .unwrap_err()
            .kind(),
        ErrorKind::Integrity
    );
    assert_eq!(fs::read_dir(job.path()).unwrap().count(), 0);
    let out = job.path().join("out.ggi");
    index(
        &options.archive,
        Some(&out),
        &mut OperationContext::new(&mut |_| {}),
    )?;
    assert_eq!(
        fs::read(&out).unwrap(),
        fs::read(vector("single.ggi")).unwrap()
    );
    let bad = ArchiveOptions::new(vector("invalid/cross-page.gga"));
    let other = job.path().join("other.ggi");
    assert_eq!(
        index(&bad, Some(&other), &mut OperationContext::new(&mut |_| {}))
            .unwrap_err()
            .kind(),
        ErrorKind::Malformed
    );
    assert!(!other.exists());
    Ok(())
}

#[test]
fn full_inventory_disk_fails_before_publication() {
    use std::error::Error as _;
    let job = fixture::photos();
    let mut options = PackOptions::new(job.path().join("photos"), job.path().join("out.gga"));
    // The schema needs more than two pages. Exercise SQLite's real SQLITE_FULL
    // error path without exhausting the host filesystem.
    options.max_inventory_bytes = Some(8192);
    options.create_external_index = true;
    let error = pack(&options, &mut OperationContext::new(&mut |_| {})).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ResourceLimit);
    let db = error
        .source()
        .unwrap()
        .downcast_ref::<rusqlite::Error>()
        .unwrap();
    assert_eq!(db.sqlite_error_code(), Some(rusqlite::ErrorCode::DiskFull));
    assert_eq!(fs::read_dir(job.path()).unwrap().count(), 1);
}

#[test]
fn a_directory_swapped_for_a_link_mid_extraction_is_rejected() {
    let job = fixture::workspace();
    let outside = fixture::workspace();
    let mut options = ExtractOptions::new(vector("directories.gga"));
    options.destination = job.path().to_owned();
    let mut swap = |p: Progress| {
        if p.completed_entries == 1 {
            fs::rename(job.path().join("d"), job.path().join("old")).unwrap();
            symlink(outside.path(), job.path().join("d")).unwrap();
        }
    };
    assert!(extract(&options, &mut OperationContext::new(&mut swap)).is_err());
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[test]
fn caller_can_select_a_root_through_a_symlink_but_not_an_empty_path() -> Result<()> {
    let job = fixture::workspace();
    let root = job.path();
    fs::create_dir(root.join("real")).unwrap();
    symlink("real", root.join("alias")).unwrap();
    let mut options = ExtractOptions::new(vector("empty.gga"));
    options.destination.clear();
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    assert_eq!(
        extract(&options, &mut ctx).unwrap_err().kind(),
        ErrorKind::Unsupported
    );
    options = ExtractOptions::new(vector("single.gga"));
    options.destination = root.join("alias/sub");
    extract(&options, &mut ctx)?;
    assert_eq!(fs::read(root.join("real/sub/a")).unwrap(), b"abc");
    Ok(())
}

#[test]
fn sibling_names_preserve_non_gga_suffixes() -> Result<()> {
    let job = fixture::photos();
    let root = job.path();
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    let mut options = PackOptions::new(root.join("photos"), root.join("backup.2024.12"));
    options.create_external_index = true;
    pack(&options, &mut ctx)?;
    assert!(root.join("backup.2024.12.ggi").is_file());
    let other = root.join("backup.2024.11");
    fs::copy(vector("single.gga"), &other).unwrap();
    fs::copy(vector("empty.ggi"), root.join("backup.2024.ggi")).unwrap();
    let archive = ArchiveOptions::new(other);
    verify(&archive, &mut ctx)?;
    assert_eq!(
        index(&archive, None, &mut ctx)?.destination,
        root.join("backup.2024.11.ggi")
    );
    options.destination = root.join("bad.ggi");
    assert_eq!(
        pack(&options, &mut ctx).unwrap_err().kind(),
        ErrorKind::Unsupported
    );
    Ok(())
}

#[test]
fn missing_required_parent_is_malformed_but_missing_selection_is_not() {
    let job = fixture::workspace();
    let mut options = ExtractOptions::new(vector("invalid/missing-parent.gga"));
    options.destination = job.path().to_owned();
    for (path, kind) in [("p/x", ErrorKind::Malformed), ("p/y", ErrorKind::NotFound)] {
        options.path = Some(path.into());
        assert_eq!(
            extract(&options, &mut OperationContext::new(&mut |_| {}))
                .unwrap_err()
                .kind(),
            kind
        );
    }
}

#[test]
fn fixture_uses_configured_temp_directory_without_home() {
    const CHILD: &str = "GAGA_TEST_NO_HOME";
    if std::env::var_os(CHILD).is_some() {
        let child = fixture::workspace();
        assert!(child.path().starts_with(std::env::temp_dir()));
        return;
    }
    let job = fixture::workspace();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .env_remove("HOME")
        .env("TMPDIR", job.path())
        .env(CHILD, "1")
        .args([
            "--exact",
            "fixture_uses_configured_temp_directory_without_home",
        ])
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn unrepresentable_names_fail_during_scan_before_encoding() {
    for name in ["a\\b", "C:drive"] {
        let job = fixture::photos();
        fs::write(job.path().join("photos").join(name), b"").unwrap();
        let options = PackOptions::new(job.path().join("photos"), job.path().join("out.gga"));
        let mut started = false;
        let error = pack(
            &options,
            &mut OperationContext::new(&mut |_| started = true),
        )
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Unsupported);
        assert!(!started);
        assert!(!options.destination.exists());
    }
}

#[test]
fn both_dangling_and_live_sibling_links_are_rejected() -> Result<()> {
    let job = fixture::workspace();
    let root = job.path();
    let mut options = ArchiveOptions::new(root.join("a.gga"));
    fs::copy(vector("single.gga"), root.join("a.gga")).unwrap();
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    verify(&options, &mut ctx)?;
    symlink("other", root.join("a.ggi")).unwrap();
    assert_eq!(
        verify(&options, &mut ctx).unwrap_err().kind(),
        ErrorKind::Unavailable
    );
    fs::copy(vector("single.ggi"), root.join("other")).unwrap();
    assert_eq!(
        verify(&options, &mut ctx).unwrap_err().kind(),
        ErrorKind::Unavailable
    );
    options.embedded_only = true;
    verify(&options, &mut ctx)?;
    Ok(())
}

#[test]
fn missing_or_replaced_inventory_entry_is_a_source_change() {
    for action in ["delete", "link", "replace-directory"] {
        let job = fixture::photos();
        let photos = job.path().join("photos");
        let options = PackOptions::new(&photos, job.path().join("out.gga"));
        let mut change = |event: Progress| {
            if event.completed_entries != 0 {
                return;
            }
            let file = photos.join("2024-");
            if action == "replace-directory" {
                fs::rename(photos.join("2024"), photos.join("old")).unwrap();
                fs::write(photos.join("2024"), b"x").unwrap();
            } else {
                fs::remove_file(&file).unwrap();
                if action == "link" {
                    symlink("🐣", file).unwrap();
                }
            }
        };
        let error = pack(&options, &mut OperationContext::new(&mut change)).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::SourceChanged, "{action}");
        assert!(!options.destination.exists());
    }
}
