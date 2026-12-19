use crate::archive::with_reader;
use crate::local::{io_error, limit, open_child, os_error};
use crate::{
    ArchiveOptions, Entry, EntryKind, Error, ErrorKind, ExtractOptions, OperationContext, Progress,
    ReadReport, Result, Selection,
};
use rustix::fs::{self, AtFlags, Mode, OFlags};
use std::collections::BTreeMap;
use std::fs::{File, Permissions};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

fn output_root(path: &Path) -> Result<File> {
    if path.as_os_str().is_empty() {
        return Err(Error::new(ErrorKind::Unsupported, "empty output directory"));
    }
    // Resolve the caller's path once, allowing system aliases such as /var.
    // Only paths derived from the archive must never follow links.
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(io_error("create output directory"))?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    fs::open(path, flags, Mode::empty())
        .map(File::from)
        .map_err(os_error("open output directory"))
}

fn restore(file: &File, mode: Option<u16>, mtime_ns: Option<i64>) -> Result<()> {
    if let Some(ns) = mtime_ns {
        let delta = Duration::from_nanos(ns.unsigned_abs());
        let time = if ns < 0 {
            UNIX_EPOCH.checked_sub(delta)
        } else {
            UNIX_EPOCH.checked_add(delta)
        }
        .ok_or_else(|| Error::new(ErrorKind::Unsupported, "represent file timestamp"))?;
        file.set_modified(time)
            .map_err(io_error("restore modification time"))?;
    }
    if let Some(mode) = mode {
        file.set_permissions(Permissions::from_mode(u32::from(mode)))
            .map_err(io_error("restore permission bits"))?;
    }
    Ok(())
}

struct Directory {
    id: (u64, u64),
    mode: Option<u16>,
    mtime_ns: Option<i64>,
}

fn identity(file: &File) -> Result<(u64, u64)> {
    let m = file
        .metadata()
        .map_err(io_error("inspect output directory"))?;
    Ok((m.dev(), m.ino()))
}

struct Target {
    root: File,
    directories: BTreeMap<String, Directory>,
    budget: u64,
}

impl Target {
    fn parent(&self, path: &str) -> Result<File> {
        let mut dir = self
            .root
            .try_clone()
            .map_err(io_error("duplicate output handle"))?;
        let mut start = 0;
        for (i, _) in path.match_indices('/') {
            let parent = self
                .directories
                .get(&path[..i])
                .ok_or_else(|| Error::new(ErrorKind::Malformed, "missing parent directory"))?;
            dir = open_child(&dir, &path[start..i], true)?;
            if identity(&dir)? != parent.id {
                return Err(Error::new(
                    ErrorKind::SourceChanged,
                    "output directory changed",
                ));
            }
            start = i + 1;
        }
        Ok(dir)
    }

    fn directory(&mut self, entry: &Entry, ancestor: bool) -> Result<()> {
        self.budget = self
            .budget
            .checked_sub(entry.path.len() as u64)
            .ok_or_else(|| limit("bound directory paths"))?;
        let parent = self.parent(&entry.path)?;
        let name = basename(&entry.path);
        let created = match fs::mkdirat(&parent, name, Mode::RWXU) {
            Ok(()) => true,
            Err(rustix::io::Errno::EXIST) if ancestor => false,
            Err(e) => {
                return Err(os_error(
                    "create directory without replacing existing entries",
                )(e));
            }
        };
        let dir = open_child(&parent, name, true)?;
        self.directories.insert(
            entry.path.clone(),
            Directory {
                id: identity(&dir)?,
                mode: entry.mode.filter(|_| created),
                mtime_ns: entry.mtime_ns.filter(|_| created),
            },
        );
        Ok(())
    }

    fn finish(&self, ctx: &OperationContext<'_>) -> Result<()> {
        // Apply restrictive modes and mtimes only after all descendants exist.
        for (path, metadata) in self.directories.iter().rev() {
            ctx.cancellation.check()?;
            if metadata.mode.is_none() && metadata.mtime_ns.is_none() {
                continue;
            }
            let directory = open_child(&self.parent(path)?, basename(path), true)?;
            if identity(&directory)? != metadata.id {
                return Err(Error::new(
                    ErrorKind::SourceChanged,
                    "output directory changed",
                ));
            }
            restore(&directory, metadata.mode, metadata.mtime_ns)?;
        }
        Ok(())
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap()
}

// Keep the same open parent for creation, no-clobber publication and cleanup.
struct Pending<'a> {
    parent: &'a File,
    name: String,
    file: File,
}
impl<'a> Pending<'a> {
    fn new(parent: &'a File) -> Result<Self> {
        let name = format!(
            ".gaga-{:032x}",
            u128::from_be_bytes(gaga_core::new_archive_id()?)
        );
        let file = File::from(
            fs::openat(
                parent,
                &name,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(os_error("stage extracted file"))?,
        );
        Ok(Self { parent, name, file })
    }
    fn publish(&self, name: &str) -> Result<()> {
        self.file
            .sync_all()
            .map_err(io_error("sync extracted file"))?;
        fs::linkat(self.parent, &self.name, self.parent, name, AtFlags::empty())
            .map_err(os_error("publish file without replacing existing entries"))
    }
}
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let _ = fs::unlinkat(self.parent, &self.name, AtFlags::empty());
    }
}

/// Extract verified files under a directory, preserving the full relative path.
/// Each file is published independently. Earlier files can remain after a failure.
pub fn extract(options: &ExtractOptions, ctx: &mut OperationContext<'_>) -> Result<ReadReport> {
    Selection::literal(options.path.as_deref())?.extract(
        &options.archive,
        &options.destination,
        ctx,
    )
}

impl Selection {
    /// Extract each selected entry once, preserving the full relative path.
    pub fn extract(
        &self,
        archive: &ArchiveOptions,
        destination: &Path,
        ctx: &mut OperationContext<'_>,
    ) -> Result<ReadReport> {
        self.extract_impl(archive, None, destination, ctx)
    }

    /// Require the same validated index and pairing seen during browsing.
    /// Check before creating the output directory, on the extraction reader.
    pub fn extract_checked(
        &self,
        archive: &ArchiveOptions,
        expected: &ReadReport,
        destination: &Path,
        ctx: &mut OperationContext<'_>,
    ) -> Result<ReadReport> {
        self.extract_impl(archive, Some(expected), destination, ctx)
    }

    fn extract_impl(
        &self,
        archive: &ArchiveOptions,
        expected: Option<&ReadReport>,
        destination: &Path,
        ctx: &mut OperationContext<'_>,
    ) -> Result<ReadReport> {
        let token = ctx.cancellation.clone();
        with_reader(archive, &token, false, |reader| {
            if expected.is_some_and(|r| {
                r.info != *reader.info()
                    || r.pairing != reader.pairing()
                    || r.root_digest != reader.root_digest()
            }) {
                return Err(Error::new(
                    ErrorKind::SourceChanged,
                    "archive or index changed since listing",
                ));
            }
            let limits = archive.limits.read;
            if self.all() {
                reader.verify_index()?;
            }
            let open = || -> Result<Target> {
                Ok(Target {
                    root: output_root(destination)?,
                    directories: BTreeMap::new(),
                    budget: limits.max_directory_bytes,
                })
            };
            let mut target = if self.all() { Some(open()?) } else { None };
            let mut progress = Progress::default();
            self.visit(reader, &token, |item| {
                token.check()?;
                let entry = item.metadata();
                let target = match &mut target {
                    Some(target) => target,
                    slot => slot.insert(open()?),
                };
                let path = &entry.path;
                // A glob can skip any number of parent directories. Only
                // materialize ancestors of matches, using verified metadata.
                if !self.all() {
                    for (i, _) in path.match_indices('/') {
                        if target.directories.contains_key(&path[..i]) {
                            continue;
                        }
                        let entry = reader.lookup(&path[..i]).map_err(|error| {
                            if error.kind() == ErrorKind::NotFound {
                                Error::new(ErrorKind::Malformed, "missing parent directory")
                            } else {
                                error
                            }
                        })?;
                        if entry.kind != EntryKind::Directory {
                            return Err(Error::new(
                                ErrorKind::Malformed,
                                "expected a parent directory",
                            ));
                        }
                        target.directory(&entry, true)?;
                    }
                }
                if entry.kind == EntryKind::Directory {
                    target.directory(entry, false)?;
                } else {
                    let total = progress
                        .output_bytes
                        .checked_add(entry.original_size)
                        .filter(|&n| n <= limits.max_output_bytes)
                        .ok_or_else(|| limit("bound extracted bytes"))?;
                    let dir = target.parent(&entry.path)?;
                    let mut pending = Pending::new(&dir)?;
                    item.read_to(&mut pending.file)?;
                    token.check()?;
                    restore(&pending.file, entry.mode, entry.mtime_ns)?;
                    pending.publish(basename(&entry.path))?;
                    progress.input_bytes += entry.stored_size;
                    progress.output_bytes = total;
                }
                progress.completed_entries += 1;
                ctx.report(progress)
            })?;
            if let Some(target) = target {
                target.finish(ctx)?;
            }
            Ok(ReadReport {
                pairing: reader.pairing(),
                root_digest: reader.root_digest(),
                info: reader.info().clone(),
                progress,
            })
        })
    }
}
