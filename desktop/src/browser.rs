//! Local browsing state stays in Rust. A webview can select rows by number
//! but cannot supply paths to read or a destination to write.
use gaga_app::{
    ArchiveOptions, Codec, EntryKind, Error, ErrorKind, OperationContext, Pairing, ReadReport,
    Result, Selection,
};
use serde::Serialize;
use std::path::{Path, PathBuf};

const MAX_ENTRIES: u64 = 100_000;
const MAX_NAMES: usize = 16 << 20;
const PAGE: usize = 100;

pub struct Browser {
    options: ArchiveOptions,
    report: ReadReport,
    rows: Vec<Row>,
    name: String,
}

#[derive(Serialize, Clone)]
pub struct Row {
    id: usize,
    path: String,
    directory: bool,
    original: u64,
    stored: u64,
    compressed: bool,
    #[serde(skip)]
    search: String,
}

#[derive(Serialize)]
pub struct Page {
    total: usize,
    offset: usize,
    previous: usize,
    rows: Vec<Row>,
}

#[derive(Serialize)]
pub struct Summary {
    session: u32,
    name: String,
    pairing: &'static str,
    size: u64,
    count: usize,
}

impl Browser {
    pub fn open(path: PathBuf, ctx: &mut OperationContext<'_>) -> Result<Self> {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let mut options = ArchiveOptions::new(path);
        options.limits.max_entries = MAX_ENTRIES;
        let mut remaining = MAX_NAMES;
        let mut rows = Vec::new();
        let report = Selection::default().list(&options, ctx, |entry| {
            remaining = remaining
                .checked_sub(entry.path.len())
                .ok_or_else(|| Error::new(ErrorKind::ResourceLimit, "bound desktop entry names"))?;
            rows.push(Row {
                id: rows.len(),
                path: entry.path.clone(),
                search: entry.path.to_lowercase(),
                directory: entry.kind == EntryKind::Directory,
                original: entry.original_size,
                stored: entry.stored_size,
                compressed: entry.codec == Codec::Zstandard,
            });
            Ok(())
        })?;
        Ok(Self {
            options,
            report,
            name,
            rows,
        })
    }

    pub fn summary(&self, session: u32) -> Summary {
        Summary {
            session,
            name: self.name.clone(),
            pairing: match self.report.pairing {
                Pairing::Embedded => "embedded",
                Pairing::Matched => "matched",
                Pairing::Unchecked => "detached",
            },
            size: self.report.info.archive_size,
            count: self.rows.len(),
        }
    }

    pub fn page(&self, filter: &str, offset: usize) -> Page {
        let needle = filter.to_lowercase();
        let mut rows = Vec::new();
        let mut total = 0;
        for row in &self.rows {
            if row.search.contains(&needle) {
                if total >= offset && rows.len() < PAGE {
                    rows.push(row.clone());
                }
                total += 1;
            }
        }
        Page {
            total,
            offset,
            previous: offset.saturating_sub(PAGE),
            rows,
        }
    }

    pub fn extract(
        &self,
        id: usize,
        destination: &Path,
        ctx: &mut OperationContext<'_>,
    ) -> Result<ReadReport> {
        let row = self
            .rows
            .get(id)
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "select a listed entry"))?;
        if self.report.pairing == Pairing::Unchecked {
            return Err(Error::new(
                ErrorKind::Unavailable,
                "open the archive to extract files",
            ));
        }
        Selection::literal([&row.path])?.extract_checked(
            &self.options,
            &self.report,
            destination,
            ctx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn vector(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/vectors")
            .join(name)
    }

    #[test]
    fn detached_unicode_index_is_searchable_without_its_archive() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("offline.ggi");
        fs::copy(vector("unicode.ggi"), &path).unwrap();
        let mut ignore = |_| {};
        let mut ctx = OperationContext::new(&mut ignore);
        let browser = Browser::open(path, &mut ctx).unwrap();
        assert_eq!(browser.summary(1).pairing, "detached");
        let result = browser.page("фоТО/🪿", 0);
        assert_eq!(result.total, 1);
        assert_eq!(result.rows[0].path, "Фото/🪿");
        let out = temp.path().join("out");
        assert!(browser.extract(result.rows[0].id, &out, &mut ctx).is_err());
        assert!(!out.exists());
    }

    #[test]
    fn filtering_across_pages_preserves_the_original_row_id() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("input");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("first"), "skip").unwrap();
        for n in 0..=PAGE {
            fs::write(source.join(format!("note-{n:03}")), n.to_string()).unwrap();
        }
        let path = root.path().join("notes.gga");
        let mut ignore = |_| {};
        let mut ctx = OperationContext::new(&mut ignore);
        gaga_app::pack(&gaga_app::PackOptions::new(source, &path), &mut ctx).unwrap();
        let archive = Browser::open(path, &mut ctx).unwrap();
        let first = archive.page("NOTE", 0);
        assert_eq!(first.rows.len(), PAGE);
        assert_eq!(first.total, PAGE + 1);
        let last = archive.page("NOTE", first.rows.len());
        assert_eq!(last.previous, 0);
        assert_eq!(last.rows.len(), 1);
        assert_eq!(last.rows[0].id, PAGE + 1);
        let out = root.path().join("out");
        archive.extract(last.rows[0].id, &out, &mut ctx).unwrap();
        assert_eq!(
            fs::read_to_string(out.join(format!("note-{PAGE:03}"))).unwrap(),
            PAGE.to_string()
        );
    }

    #[test]
    fn filtered_rows_keep_literal_paths_and_cannot_overwrite_files() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("source");
        fs::create_dir(&input).unwrap();
        for path in ["[a]*", "another", "<b>"] {
            fs::write(input.join(path), path).unwrap();
        }
        let path = temp.path().join("private.gga");
        let mut ignore = |_| {};
        let mut ctx = OperationContext::new(&mut ignore);
        let mut pack = gaga_app::PackOptions::new(input, &path);
        pack.create_external_index = true;
        gaga_app::pack(&pack, &mut ctx).unwrap();
        let browser = Browser::open(path.clone(), &mut ctx).unwrap();
        assert_eq!(browser.summary(1).pairing, "matched");
        let selected = browser.page("[a]*", 0).rows[0].id;
        let out = temp.path().join("out");
        browser.extract(selected, &out, &mut ctx).unwrap();
        assert_eq!(fs::read_to_string(out.join("[a]*")).unwrap(), "[a]*");
        assert!(!out.join("another").exists());
        assert!(browser.extract(selected, &out, &mut ctx).is_err());
        assert!(browser.extract(usize::MAX, &out, &mut ctx).is_err());
        fs::remove_file(path.with_extension("ggi")).unwrap();
        let target = temp.path().join("changed");
        assert_eq!(
            browser
                .extract(selected, &target, &mut ctx)
                .unwrap_err()
                .kind(),
            ErrorKind::SourceChanged
        );
        assert!(!target.exists());
        assert_eq!(
            Browser::open(path, &mut ctx).unwrap().summary(2).pairing,
            "embedded"
        );
    }
}
