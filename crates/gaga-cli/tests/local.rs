#[path = "../../../tests/support/local.rs"]
mod fixture;

use gaga_app::{ArchiveOptions, ErrorKind, OperationContext};
use std::fs;
use std::path::Path;
use std::process::Command;

fn gaga(root: &Path, args: &[&str], code: i32) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_gaga"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(code), "{args:?} {stderr}");
    if args.contains(&"--progress") && code == 0 {
        assert!(stderr.contains("entries"), "{stderr}");
    }
    if code != 0 {
        assert!(!stderr.is_empty());
    }
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn cli_and_library_agree_offline() {
    let job = fixture::photos();
    let root = job.path();
    gaga(root, &["pack", "./photos", "-o", "photos.gga"], 0);
    gaga(root, &["index", "photos.gga"], 0);
    fs::rename(root.join("photos.gga"), root.join("disconnected")).unwrap();
    let listing = gaga(root, &["ls", "photos.ggi", "--json", "--progress"], 0);
    let rows = listing
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    let offline = ArchiveOptions::new(root.join("photos.ggi"));
    let mut names = Vec::new();
    gaga_app::list(
        &offline,
        None,
        &mut OperationContext::new(&mut |_| {}),
        |entry| {
            names.push(entry.path.clone());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        names,
        rows.iter()
            .map(|e| e["path"].as_str().unwrap())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        gaga(root, &["ls", "photos.ggi", "2024"], 0),
        "2024/\n2024/birthday.jpg\n2024/empty/\n"
    );
    let error = gaga_app::list(
        &offline,
        Some("absent"),
        &mut OperationContext::new(&mut |_| {}),
        |_| Ok(()),
    )
    .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::NotFound);
    gaga(root, &["ls", "photos.ggi", "absent"], 3);
    fs::rename(root.join("disconnected"), root.join("photos.gga")).unwrap();
    gaga(root, &["verify", "photos.gga"], 0);
    let args = [
        "extract",
        "photos.gga",
        "2024/birthday.jpg",
        "-o",
        "./restored",
    ];
    gaga(root, &args, 0);
    assert_eq!(
        fs::read(root.join("restored/2024/birthday.jpg")).unwrap(),
        fs::read(root.join("photos/2024/birthday.jpg")).unwrap()
    );
    gaga(root, &args, 7);
    gaga(root, &["verify", "photos.gga", "--max-bytes", "20"], 6);
    gaga(root, &["index", "photos.gga"], 7);
}

#[test]
fn paired_pack_single_file_and_mismatch_handling() {
    let job = fixture::photos();
    let root = job.path();
    gaga(
        root,
        &[
            "pack",
            "photos/2024-",
            "-o",
            "one.gga",
            "--index",
            "--compression",
            "store",
        ],
        0,
    );
    assert_eq!(gaga(root, &["ls", "one.ggi"], 0), "2024-\n");
    gaga(root, &["extract", "one.gga"], 0);
    assert_eq!(fs::read(root.join("2024-")).unwrap(), b"abc");
    fs::write(
        root.join("one.ggi"),
        include_bytes!("../../../tests/vectors/empty.ggi"),
    )
    .unwrap();
    gaga(root, &["verify", "one.gga"], 4);
    gaga(root, &["verify", "one.gga", "--embedded-only"], 0);
    let mut bytes = fs::read(root.join("one.gga")).unwrap();
    bytes[32] ^= 1;
    fs::write(root.join("one.gga"), bytes).unwrap();
    gaga(
        root,
        &["extract", "one.gga", "-o", "bad", "--embedded-only"],
        4,
    );
    assert!(!root.join("bad/2024-").exists());
}

#[test]
fn local_cli_preserves_suffixes_and_reports_input_and_archive_errors_separately() {
    let job = fixture::photos();
    let root = job.path();
    gaga(root, &["pack", "photos", "-o", "photos.2024", "--index"], 0);
    assert!(root.join("photos.2024.ggi").exists());
    gaga(root, &["verify", "photos.2024"], 0);
    gaga(root, &["extract", "photos.2024", "-o", ""], 2);
    assert!(!root.join("2024").exists());
    fs::write(root.join("C:drive"), b"x").unwrap();
    gaga(root, &["pack", "C:drive", "-o", "out.gga"], 5);
    fs::write(
        root.join("broken.gga"),
        include_bytes!("../../../tests/vectors/invalid/missing-parent.gga"),
    )
    .unwrap();
    gaga(root, &["extract", "broken.gga", "p/x"], 4);
    gaga(root, &["extract", "broken.gga", "p/y"], 3);
}

#[cfg(not(feature = "http"))]
#[test]
fn remote_index_requires_http_before_an_output_path() {
    for extra in [vec![], vec!["-o", "out.ggi"]] {
        let job = fixture::workspace();
        let output = Command::new(env!("CARGO_BIN_EXE_gaga"))
            .current_dir(job.path())
            .args(["index", "https://example.invalid/a.gga"])
            .args(extra)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(5));
        let diagnostic = String::from_utf8(output.stderr).unwrap();
        assert!(diagnostic.contains("HTTP support disabled"), "{diagnostic}");
        assert_eq!(fs::read_dir(job.path()).unwrap().count(), 0);
    }
}

#[test]
fn glob_preview_and_extraction_agree_and_literal_names_are_addressable() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for path in [
        "2024/1.jpg",
        "2024/sub/🪿.jpg",
        "2024/[1].jpg",
        "2024/*.txt",
        "2024/note.txt",
        "2025/1.jpg",
    ] {
        let file = root.join("src").join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, path).unwrap();
    }
    gaga(root, &["pack", "src", "-o", "photos.gga", "--index"], 0);
    let listing = gaga(
        root,
        &["ls", "photos.ggi", "2024/**/*.jpg", "2024/1.jpg"],
        0,
    );
    assert_eq!(listing, "2024/1.jpg\n2024/[1].jpg\n2024/sub/🪿.jpg\n");
    assert_eq!(
        gaga(root, &["ls", "photos.ggi", "202[4-5]/[1].jpg"], 0),
        "2024/1.jpg\n2025/1.jpg\n"
    );
    assert_eq!(
        gaga(root, &["ls", "photos.ggi", r"2024/\[1\].jpg"], 0),
        "2024/[1].jpg\n"
    );
    assert_eq!(
        gaga(root, &["ls", "photos.ggi", "--literal", "2024/*.txt"], 0),
        "2024/*.txt\n"
    );
    assert!(gaga(root, &["ls", "photos.ggi", "*.png"], 3).is_empty());
    gaga(
        root,
        &[
            "extract",
            "photos.gga",
            "2024/**/*.jpg",
            "2024/1.jpg",
            "-o",
            "out",
        ],
        0,
    );
    for name in listing.lines() {
        assert_eq!(
            fs::read_to_string(root.join("out").join(name)).unwrap(),
            name
        );
    }
    assert!(!root.join("out/2024/note.txt").exists());
    gaga(
        root,
        &[
            "extract",
            "photos.gga",
            "2024/*.txt",
            "--literal",
            "-o",
            "out",
        ],
        0,
    );
    assert!(root.join("out/2024/*.txt").exists());
    assert!(!root.join("out/2024/note.txt").exists());
}
