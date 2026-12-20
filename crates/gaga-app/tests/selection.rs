use gaga_app::*;
use std::{fs, path::Path};

fn vector(name: &str) -> ArchiveOptions {
    ArchiveOptions::new(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/vectors")
            .join(name),
    )
}

fn names(selection: &Selection, index: &ArchiveOptions) -> Result<Vec<String>> {
    let mut result = vec![];
    selection.list(index, &mut OperationContext::new(&mut |_| {}), |entry| {
        result.push(entry.path.clone());
        Ok(())
    })?;
    Ok(result)
}

#[test]
fn unicode_spelling_and_case_never_overwrite_an_existing_file() -> Result<()> {
    let archive = vector("unicode.gga");
    for (original, selected) in [("A", "a"), ("cafe\u{301}", "café")] {
        let root = tempfile::tempdir().unwrap();
        let existing = root.path().join(original);
        let target = root.path().join(selected);
        fs::write(&existing, b"keep").unwrap();
        let aliases = target.try_exists().unwrap();
        let result = Selection::literal([selected])?.extract(
            &archive,
            root.path(),
            &mut OperationContext::new(&mut |_| {}),
        );
        if aliases {
            assert_eq!(result.unwrap_err().kind(), ErrorKind::AlreadyExists);
        } else {
            result?;
            assert!(fs::read(target).unwrap().is_empty());
        }
        assert_eq!(fs::read(existing).unwrap(), b"keep");
    }
    Ok(())
}

#[test]
fn exact_trees_and_globs_are_a_single_ordered_union() -> Result<()> {
    let index = vector("directories.ggi");
    assert_eq!(
        names(&Selection::new(["d/*"])?, &index)?,
        ["d/c:x", "d/empty", "d/sub"]
    );
    assert_eq!(
        names(&Selection::new(["d/**"])?, &index)?,
        ["d/c:x", "d/empty", "d/sub", "d/sub/a"]
    );
    assert_eq!(
        names(&Selection::new(["d/sub/a", "d", "d/**", "d/sub"])?, &index)?,
        ["d", "d/c:x", "d/empty", "d/sub", "d/sub/a"]
    );
    assert_eq!(
        names(
            &Selection::new(["p/y", "p", "p-", "p/x"])?,
            &vector("multipage.ggi")
        )?,
        ["p", "p-", "p/x", "p/y"]
    );
    assert_eq!(
        names(
            &Selection::new(["p/[!x]", "p/?", "p/x"])?,
            &vector("multipage.ggi")
        )?,
        ["p/x", "p/y"]
    );
    assert_eq!(
        names(&Selection::new(["p/[!x]"])?, &vector("multipage.ggi"))?,
        ["p/y"]
    );
    assert_eq!(
        names(&Selection::new(["**/?", "**/a"])?, &index)?,
        ["d", "d/sub/a"]
    );
    assert_eq!(
        names(
            &Selection::new(["Фото/?", "[A-Z]", "caf?"])?,
            &vector("unicode.ggi")
        )?,
        ["A", "café", "Фото/🪿"]
    );
    assert_eq!(
        names(&Selection::new(["**"])?, &vector("empty.ggi"))
            .unwrap_err()
            .kind(),
        ErrorKind::NotFound
    );
    assert!(names(&Selection::default(), &vector("empty.ggi"))?.is_empty());
    Ok(())
}

#[test]
fn bad_globs_and_unmatched_paths_leave_the_destination_absent() -> Result<()> {
    for bad in ["a/**b", "***", "a/../b", "[", "[!]", "[z-a]", "a\\", "a//b"] {
        assert!(Selection::new([bad]).is_err(), "{bad}");
    }
    let temp = tempfile::tempdir().unwrap();
    let out = temp.path().join("out");
    for selection in [
        Selection::new(["d/*.png"])?,
        Selection::new(["d/sub/a", "missing"])?,
    ] {
        let err = selection
            .extract(
                &vector("directories.gga"),
                &out,
                &mut OperationContext::new(&mut |_| {}),
            )
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::NotFound);
        assert!(!out.exists());
    }
    Ok(())
}

#[test]
fn extraction_reuses_parents_and_applies_one_budget_without_following_links() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let out = root.path().join("out");
    let mut options = vector("directories.gga");
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    let selection = Selection::new(["d/**/a", "d/sub/a", "d/c*"])?;
    options.limits.read.max_output_bytes = 4;
    let report = selection.extract(&options, &out, &mut ctx)?;
    assert_eq!(
        (
            report.progress.completed_entries,
            report.progress.output_bytes
        ),
        (2, 4)
    );
    assert!(out.join("d/sub/a").is_file());
    assert!(out.join("d/c:x").is_file());
    assert!(!out.join("d/empty").exists());
    assert_eq!(
        selection
            .extract(&options, &out, &mut ctx)
            .unwrap_err()
            .kind(),
        ErrorKind::AlreadyExists
    );
    options.limits.read.max_output_bytes = 3;
    let other = root.path().join("other");
    assert_eq!(
        selection
            .extract(&options, &other, &mut ctx)
            .unwrap_err()
            .kind(),
        ErrorKind::ResourceLimit
    );
    assert!(!other.join("d/sub/a").exists());
    let outside = root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let link = root.path().join("link");
    fs::create_dir(&link).unwrap();
    std::os::unix::fs::symlink(&outside, link.join("d")).unwrap();
    assert!(selection.extract(&options, &link, &mut ctx).is_err());
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    Ok(())
}

#[test]
fn glob_classes_cannot_inject_set_operators_or_match_separators() -> Result<()> {
    let index = vector("directories.ggi");
    for pattern in [
        "d[!.-0--.-0]empty",
        "d[!.-0--.-0]sub[!.-0--.-0]a",
        "[A-Z--A]",
        "[a--b]",
        "[a-b-c]",
        "[z-a]",
    ] {
        assert_eq!(
            Selection::new([pattern]).unwrap_err().kind(),
            ErrorKind::Unsupported,
            "{pattern}"
        );
    }
    for pattern in ["d[.-0]empty", "d[!a-z]empty"] {
        assert_eq!(
            names(&Selection::new([pattern])?, &index)
                .unwrap_err()
                .kind(),
            ErrorKind::NotFound,
            "{pattern}"
        );
    }
    for pattern in ["p[-a]", "p[a-]", r"p[a\-z]"] {
        assert_eq!(
            names(&Selection::new([pattern])?, &vector("multipage.ggi"))?,
            ["p-"]
        );
    }
    Ok(())
}

#[test]
fn impossible_glob_prefix_does_not_mark_the_archive_malformed() -> Result<()> {
    let index = vector("directories.ggi");
    let long = format!("{}/*", "x".repeat(65_536));
    for pattern in ["C:foo/*", &long] {
        assert_eq!(
            names(&Selection::new([pattern])?, &index)
                .unwrap_err()
                .kind(),
            ErrorKind::NotFound
        );
        assert_eq!(
            names(&Selection::new([pattern, "d/s*"])?, &index)?,
            ["d/sub"]
        );
    }
    Ok(())
}

#[test]
fn checked_extraction_pins_index_and_pairing_before_opening_output() -> Result<()> {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("view.gga");
    let index = file.with_extension("ggi");
    let out = temp.path().join("out");
    fs::write(&file, include_bytes!("../../../tests/vectors/single.gga")).unwrap();
    let options = ArchiveOptions::new(&file);
    let mut noop = |_| {};
    let mut ctx = OperationContext::new(&mut noop);
    let select = Selection::literal(["a"])?;
    let embedded = select.list(&options, &mut ctx, |_| Ok(()))?;
    assert_eq!(embedded.pairing, Pairing::Embedded);
    fs::write(&index, include_bytes!("../../../tests/vectors/single.ggi")).unwrap();
    let matched = select.list(&options, &mut ctx, |_| Ok(()))?;
    assert_eq!(matched.pairing, Pairing::Matched);
    let offline = select.list(&ArchiveOptions::new(index), &mut ctx, |_| Ok(()))?;
    assert_eq!(offline.pairing, Pairing::Unchecked);
    let mut changed = matched.clone();
    changed.root_digest[0] ^= 1;
    for prior in [embedded, offline, changed] {
        let error = select
            .extract_checked(&options, &prior, &out, &mut ctx)
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::SourceChanged);
        assert!(!out.exists());
    }
    select.extract_checked(&options, &matched, &out, &mut ctx)?;
    assert!(out.join("a").is_file());
    Ok(())
}
