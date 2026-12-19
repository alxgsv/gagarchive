use crate::local::{io_errno, io_error, limit, parent, publish, require_free, sidecar_path};
use crate::{
    ArchiveOptions, ArchiveSource, CancellationToken, Entry, EntryKind, Error, ErrorKind,
    IndexReport, OperationContext, Progress, ReadReport, Result,
};
use gaga_core::{ByteSource, FileSource, ReadEntry, Reader};

use std::io::Write;
use std::path::Path;
use tempfile::NamedTempFile;

pub(crate) struct Source {
    file: Box<dyn ByteSource>,
    token: CancellationToken,
}
impl Source {
    #[cfg(any(feature = "http", feature = "s3"))]
    fn remote(file: &(impl ByteSource + Clone + 'static), token: &CancellationToken) -> Self {
        Self {
            file: Box::new(file.clone()),
            token: token.clone(),
        }
    }

    fn primary(source: &ArchiveSource, token: &CancellationToken) -> Result<(Self, bool)> {
        token.check()?;
        match source {
            ArchiveSource::Local(path) => {
                let source = Self::open(path, token)?;
                let mut magic = [0; 8];
                if source.byte_len() >= 8 {
                    source.read_exact_at(0, &mut magic)?;
                }
                Ok((source, &magic == b"GAGINDEX"))
            }
            #[cfg(feature = "http")]
            ArchiveSource::Http { object, .. } => {
                Ok((Self::remote(object, token), object.is_index()))
            }
            #[cfg(feature = "s3")]
            ArchiveSource::S3 { object, .. } => {
                Ok((Self::remote(object, token), object.is_index()))
            }
        }
    }

    fn sibling(source: &ArchiveSource, token: &CancellationToken) -> Result<Option<Self>> {
        match source {
            ArchiveSource::Local(path) => match Self::open(&sidecar_path(path), token) {
                Ok(index) => Ok(Some(index)),
                Err(error) if io_errno(&error) == Some(rustix::io::Errno::NOENT) => Ok(None),
                Err(error) => Err(error),
            },
            #[cfg(feature = "http")]
            ArchiveSource::Http { index, .. } => Ok(index.as_ref().map(|s| Self::remote(s, token))),
            #[cfg(feature = "s3")]
            ArchiveSource::S3 { index, .. } => Ok(index.as_ref().map(|s| Self::remote(s, token))),
        }
    }

    fn open(path: &Path, token: &CancellationToken) -> Result<Self> {
        token.check()?;
        Self::from_file(crate::local::open_input(path)?, token)
    }

    pub(crate) fn from_file(file: std::fs::File, token: &CancellationToken) -> Result<Self> {
        if !file
            .metadata()
            .map_err(io_error("inspect archive or index"))?
            .is_file()
        {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "expected a regular archive or index file",
            ));
        }
        Ok(Self {
            file: Box::new(FileSource::new(file)?),
            token: token.clone(),
        })
    }
}
impl ByteSource for Source {
    fn byte_len(&self) -> u64 {
        self.file.byte_len()
    }
    fn read_exact_at(&self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        self.token.check()?;
        self.file.read_exact_at(offset, buffer)
    }
    fn open_payload(
        &self,
        range: std::ops::Range<u64>,
    ) -> Result<Option<gaga_core::PayloadStream>> {
        self.token.check()?;
        let Some(mut read) = self.file.open_payload(range)? else {
            return Ok(None);
        };
        let token = self.token.clone();
        Ok(Some(Box::new(move |buffer| {
            token.check()?;
            read(buffer)
        })))
    }
}

fn check_count(reader: &Reader<'_, Source>, options: &ArchiveOptions) -> Result<()> {
    if reader.info().entry_count > options.limits.max_entries {
        return Err(limit("bound archive entries"));
    }
    Ok(())
}

pub(crate) fn with_reader<T>(
    options: &ArchiveOptions,
    token: &CancellationToken,
    offline_allowed: bool,
    operation: impl FnOnce(&Reader<'_, Source>) -> Result<T>,
) -> Result<T> {
    let (source, detached) = Source::primary(&options.source, token)?;
    let limits = options.limits.read;
    let sidecar = if detached || options.embedded_only {
        None
    } else {
        Source::sibling(&options.source, token)?
    };
    let reader = if detached {
        let explicit_index = match &options.source {
            ArchiveSource::Local(_) => false,
            #[cfg(feature = "http")]
            ArchiveSource::Http { index, .. } => index.is_some(),
            #[cfg(feature = "s3")]
            ArchiveSource::S3 { index, .. } => index.is_some(),
        };
        if explicit_index {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "unexpected second detached index",
            ));
        }
        if !offline_allowed {
            return Err(Error::new(
                ErrorKind::Unavailable,
                "operation requires a .gga archive",
            ));
        }
        Reader::open_index(&source, limits)?
    } else if let Some(index) = &sidecar {
        Reader::open_pair(&source, index, limits)?
    } else {
        Reader::open(&source, limits)?
    };
    check_count(&reader, options)?;
    operation(&reader)
}

/// Rebuild a standalone index after checking all metadata, without reading payloads.
pub fn index(
    options: &ArchiveOptions,
    destination: Option<&Path>,
    ctx: &mut OperationContext<'_>,
) -> Result<IndexReport> {
    let destination = match (destination, &options.source) {
        (Some(path), _) => path.to_owned(),
        (None, ArchiveSource::Local(path)) => sidecar_path(path),
        #[cfg(any(feature = "http", feature = "s3"))]
        (None, _) => {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "specify a local output for the remote index",
            ));
        }
    };
    ctx.cancellation.check()?;
    require_free(&destination)?;
    let (source, _) = Source::primary(&options.source, &ctx.cancellation)?;
    let reader = Reader::open(&source, options.limits.read)?;
    check_count(&reader, options)?;
    reader.verify_index()?;
    let info = reader.info();
    let mut output =
        NamedTempFile::new_in(parent(&destination)).map_err(io_error("stage external index"))?;
    let mut progress = Progress {
        completed_entries: info.entry_count,
        ..Default::default()
    };
    let mut buffer = vec![0; 64 * 1024];
    let base = info.archive_size - info.index_size;
    while progress.output_bytes < info.index_size {
        let size = (info.index_size - progress.output_bytes).min(buffer.len() as u64) as usize;
        source.read_exact_at(base + progress.output_bytes, &mut buffer[..size])?;
        output
            .write_all(&buffer[..size])
            .map_err(io_error("write external index"))?;
        progress.output_bytes += size as u64;
        progress.input_bytes += size as u64;
        ctx.report(progress)?;
    }
    publish(output, &destination)?;
    Ok(IndexReport {
        destination,
        info: info.clone(),
    })
}

pub(crate) fn selected<'a>(
    reader: &Reader<'a, Source>,
    first: Option<ReadEntry<'a, Source>>,
    mut visit: impl FnMut(ReadEntry<'a, Source>) -> Result<()>,
) -> Result<()> {
    let mut entries = if let Some(item) = first {
        if item.metadata().kind == EntryKind::File {
            return visit(item);
        }
        let descendants = reader.entries(&item.metadata().path)?;
        visit(item)?;
        descendants
    } else {
        reader.entries("")?
    };
    while let Some(item) = entries.next_item() {
        visit(item?)?;
    }
    Ok(())
}

/// Stream entries to the caller, including the selected directory itself.
/// A detached index never opens its corresponding archive.
pub fn list(
    options: &ArchiveOptions,
    path: Option<&str>,
    ctx: &mut OperationContext<'_>,
    mut visit: impl FnMut(&Entry) -> Result<()>,
) -> Result<ReadReport> {
    with_reader(options, &ctx.cancellation.clone(), true, |reader| {
        let mut progress = Progress::default();
        let first = path.map(|path| reader.item(path)).transpose()?;
        selected(reader, first, |item| {
            ctx.cancellation.check()?;
            visit(item.metadata())?;
            progress.completed_entries += 1;
            ctx.report(progress)
        })?;
        Ok(ReadReport {
            info: reader.info().clone(),
            progress,
        })
    })
}

/// Validate all file data and compare the complete sibling index when present.
pub fn verify(options: &ArchiveOptions, ctx: &mut OperationContext<'_>) -> Result<ReadReport> {
    with_reader(options, &ctx.cancellation.clone(), false, |reader| {
        let mut progress = Progress::default();
        reader.verify_with(|entry| {
            progress.input_bytes += entry.stored_size;
            progress.completed_entries += 1;
            ctx.report(progress)
        })?;
        Ok(ReadReport {
            info: reader.info().clone(),
            progress,
        })
    })
}
