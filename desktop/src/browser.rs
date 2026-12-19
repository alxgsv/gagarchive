//! Bounded, immutable listing shared by the window and extraction tasks.
use gaga_app::{
    ArchiveOptions, Codec, EntryKind, Error, ErrorKind, OperationContext, Pairing, ReadReport,
    Result, Selection,
};
use std::path::{Path, PathBuf};

const MAX_ENTRIES: u64 = 100_000;
const MAX_NAMES: usize = 16 << 20;
const PAGE: usize = 100;

pub struct Browser {
    options: ArchiveOptions,
    pub report: ReadReport,
    rows: Vec<Row>,
    pub name: String,
}

#[derive(Clone)]
pub struct Row {
    pub id: usize,
    pub path: String,
    pub directory: bool,
    pub original: u64,
    pub stored: u64,
    pub compressed: bool,
    search: String,
}

#[derive(Default)]
pub struct Page {
    pub total: usize,
    pub offset: usize,
    pub previous: usize,
    pub rows: Vec<Row>,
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

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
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

    pub fn extract_ids(
        &self,
        ids: impl IntoIterator<Item = usize>,
        destination: &Path,
        ctx: &mut OperationContext<'_>,
    ) -> Result<ReadReport> {
        if self.report.pairing == Pairing::Unchecked {
            return Err(Error::new(
                ErrorKind::Unavailable,
                "open the archive to extract files",
            ));
        }
        let mut paths = Vec::new();
        for id in ids {
            let row = self
                .rows
                .get(id)
                .ok_or_else(|| Error::new(ErrorKind::NotFound, "select a listed entry"))?;
            paths.push(row.path.as_str());
        }
        if paths.is_empty() {
            return Err(Error::new(ErrorKind::NotFound, "select a listed entry"));
        }
        Selection::literal(paths)?.extract_checked(&self.options, &self.report, destination, ctx)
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
        assert_eq!(browser.report.pairing, Pairing::Unchecked);
        let result = browser.page("фоТО/🪿", 0);
        assert_eq!(result.total, 1);
        assert_eq!(result.rows[0].path, "Фото/🪿");
        let out = temp.path().join("out");
        assert!(
            browser
                .extract_ids([result.rows[0].id], &out, &mut ctx)
                .is_err()
        );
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
        archive
            .extract_ids([last.rows[0].id], &out, &mut ctx)
            .unwrap();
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
        assert_eq!(browser.report.pairing, Pairing::Matched);
        let selected = browser.page("[a]*", 0).rows[0].id;
        let out = temp.path().join("out");
        browser.extract_ids([selected], &out, &mut ctx).unwrap();
        assert_eq!(fs::read_to_string(out.join("[a]*")).unwrap(), "[a]*");
        assert!(!out.join("another").exists());
        assert!(browser.extract_ids([selected], &out, &mut ctx).is_err());
        assert!(browser.extract_ids([usize::MAX], &out, &mut ctx).is_err());
        fs::remove_file(path.with_extension("ggi")).unwrap();
        let target = temp.path().join("changed");
        assert_eq!(
            browser
                .extract_ids([selected], &target, &mut ctx)
                .unwrap_err()
                .kind(),
            ErrorKind::SourceChanged
        );
        assert!(!target.exists());
        assert_eq!(
            Browser::open(path, &mut ctx).unwrap().report.pairing,
            Pairing::Embedded
        );
    }

    #[test]
    fn multiple_literal_ids_extract_together() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("source");
        fs::create_dir(&input).unwrap();
        for path in ["[a]*", "another", "<b>"] {
            fs::write(input.join(path), path).unwrap();
        }
        let path = temp.path().join("private.gga");
        let mut ignore = |_| {};
        let mut ctx = OperationContext::new(&mut ignore);
        gaga_app::pack(&gaga_app::PackOptions::new(input, &path), &mut ctx).unwrap();
        let browser = Browser::open(path, &mut ctx).unwrap();
        let rows = browser.page("", 0);
        let selected: Vec<usize> = rows
            .rows
            .iter()
            .filter(|row| matches!(row.path.as_str(), "[a]*" | "<b>"))
            .map(|row| row.id)
            .collect();
        assert_eq!(selected.len(), 2);
        let out = temp.path().join("out");
        browser
            .extract_ids(selected.iter().copied(), &out, &mut ctx)
            .unwrap();
        assert_eq!(fs::read_to_string(out.join("[a]*")).unwrap(), "[a]*");
        assert_eq!(fs::read_to_string(out.join("<b>")).unwrap(), "<b>");
        assert!(!out.join("another").exists());
        let empty = temp.path().join("empty");
        assert_eq!(
            browser
                .extract_ids([], &empty, &mut ctx)
                .unwrap_err()
                .kind(),
            ErrorKind::NotFound
        );
        assert!(!empty.exists());
        let invalid = temp.path().join("invalid");
        assert!(
            browser
                .extract_ids([selected[0], usize::MAX], &invalid, &mut ctx)
                .is_err()
        );
        assert!(!invalid.exists());
    }
}
