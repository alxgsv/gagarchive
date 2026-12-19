use crate::index::{Index, archive_id, check_path, malformed};
use crate::source::immediate;
use crate::{
    ArchiveInfo, AsyncByteSource, ByteSource, Entry, EntryKind, Error, ErrorKind, Footer,
    ObjectKind, ReadOptions, Result, footer, payload,
};
use std::collections::BTreeSet;
use std::io::Write;

/// Matching the two objects does not verify the payloads or compare every page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Pairing {
    Embedded,
    Unchecked,
    Matched,
}

/// Borrows immutable byte sources. Only the root descriptors stay resident.
/// I supplies the index bytes and A supplies file data when available.
pub struct Reader<'a, I: ?Sized, A: ?Sized = I> {
    source: &'a I,
    archive: Option<&'a A>,
    base: u64,
    index: Index,
    root_digest: [u8; 32],
    pairing: Pairing,
    options: ReadOptions,
}

async fn read_array<const N: usize>(
    source: &(impl AsyncByteSource + ?Sized),
    offset: u64,
) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    source.read_range(offset, &mut bytes).await?;
    Ok(bytes)
}

async fn read_region(
    source: &(impl AsyncByteSource + ?Sized),
    offset: u64,
    size: u64,
) -> Result<Vec<u8>> {
    let limit = || Error::new(ErrorKind::ResourceLimit, "allocate index region");
    let size = usize::try_from(size).map_err(|_| limit())?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).map_err(|_| limit())?;
    bytes.resize(size, 0);
    source.read_range(offset, &mut bytes).await?;
    Ok(bytes)
}

impl<'a, I: AsyncByteSource + ?Sized> Reader<'a, I> {
    pub async fn open_async(archive: &'a I, options: ReadOptions) -> Result<Self> {
        Self::load(archive, Some(archive), Pairing::Embedded, options).await
    }

    pub async fn open_index_async(index: &'a I, options: ReadOptions) -> Result<Self> {
        Self::load(index, None, Pairing::Unchecked, options).await
    }
}

impl<'a, I: AsyncByteSource + ?Sized, A: AsyncByteSource + ?Sized> Reader<'a, I, A> {
    pub async fn open_pair_async(
        archive: &'a A,
        index: &'a I,
        options: ReadOptions,
    ) -> Result<Self> {
        Self::load(index, Some(archive), Pairing::Matched, options).await
    }

    async fn load(
        source: &'a I,
        archive: Option<&'a A>,
        pairing: Pairing,
        options: ReadOptions,
    ) -> Result<Self> {
        let kind = if pairing == Pairing::Embedded {
            ObjectKind::Archive
        } else {
            ObjectKind::ExternalIndex
        };
        let len = source.size();
        footer::check_object_len(len)?;
        let footer_offset = len - Footer::SIZE as u64;
        let bytes = read_array(source, footer_offset).await?;
        let footer = Footer::parse(&bytes, len, kind, options)?;
        let base = len - footer.index_size;
        let root = read_region(source, footer_offset - footer.root_size, footer.root_size).await?;
        let index = Index::parse(&root, &footer)?;
        if let Some(archive) = archive {
            if archive.size() != index.info.archive_size {
                return Err(malformed("match archive length"));
            }
            let header = read_array(archive, 0).await?;
            if archive_id(&header)? != index.info.archive_id {
                return Err(Error::new(ErrorKind::Integrity, "match archive UUID"));
            }
            if pairing == Pairing::Matched
                && read_array::<64>(archive, archive.size() - 64).await? != bytes
            {
                return Err(Error::new(ErrorKind::Integrity, "match archive footer"));
            }
        }
        if &read_array::<8>(source, base).await? != b"GAGINDEX" {
            return Err(malformed("check index magic"));
        }
        Ok(Self {
            source,
            archive,
            base,
            index,
            root_digest: footer.root_digest,
            pairing,
            options,
        })
    }

    pub fn info(&self) -> &ArchiveInfo {
        &self.index.info
    }
    /// Digest of the validated root, including its page descriptors.
    pub fn root_digest(&self) -> [u8; 32] {
        self.root_digest
    }

    pub fn pairing(&self) -> Pairing {
        self.pairing
    }

    fn archive(&self) -> Result<&'a A> {
        self.archive
            .ok_or_else(|| Error::new(ErrorKind::Unavailable, "access detached archive"))
    }

    async fn page(&self, number: usize) -> Result<Vec<Entry>> {
        let page = &self.index.pages[number];
        // Descriptor intervals are bounded by the index size at open time.
        let bytes = read_region(self.source, self.base + page.offset, page.size).await?;
        self.index.page(number, &bytes)
    }

    fn candidate(&self, path: &str) -> Option<usize> {
        self.index
            .pages
            .partition_point(|page| page.key.as_str() <= path)
            .checked_sub(1)
    }

    pub async fn lookup_async(&self, path: &str) -> Result<Entry> {
        check_path(path)?;
        let absent = || Error::new(ErrorKind::NotFound, "look up entry");
        let number = self.candidate(path).ok_or_else(absent)?;
        self.page(number)
            .await?
            .into_iter()
            .find(|e| e.path == path)
            .ok_or_else(absent)
    }

    /// Enumerate descendants in byte order. Use "" for a complete listing.
    /// Async callers can advance with Entries::next_async.
    pub fn entries(&self, directory: &str) -> Result<Entries<'_, 'a, I, A>> {
        let prefix = if directory.is_empty() {
            String::new()
        } else {
            check_path(directory)?;
            format!("{directory}/")
        };
        Ok(Entries {
            reader: self,
            number: self.candidate(&prefix).unwrap_or(0),
            prefix,
            pending: Vec::new().into_iter(),
            done: false,
        })
    }

    /// Stream to a synchronous sink. Bytes remain provisional until success.
    pub async fn read_to_async(&self, path: &str, sink: &mut (impl Write + ?Sized)) -> Result<()> {
        let archive = self.archive()?;
        let entry = self.lookup_async(path).await?;
        if entry.kind != EntryKind::File {
            return Err(Error::new(ErrorKind::Unsupported, "read directory as file"));
        }
        let mut budget = self.options.max_output_bytes;
        payload::copy(archive, &entry, sink, &mut budget).await
    }

    async fn compare_index(&self, archive: &A) -> Result<()> {
        let info = self.info();
        let base = info.archive_size - info.index_size;
        let mut embedded = vec![0; payload::CHUNK];
        let mut external = vec![0; payload::CHUNK];
        let mut offset = 0;
        while offset < info.index_size {
            let n = (info.index_size - offset).min(payload::CHUNK as u64) as usize;
            archive
                .read_range(base + offset, &mut embedded[..n])
                .await?;
            self.source.read_range(offset, &mut external[..n]).await?;
            if embedded[..n] != external[..n] {
                return Err(Error::new(
                    ErrorKind::Integrity,
                    "compare external index with archive suffix",
                ));
            }
            offset += n as u64;
        }
        Ok(())
    }

    pub async fn verify_async(&self) -> Result<()> {
        let archive = self.archive()?;
        if self.pairing == Pairing::Matched {
            self.compare_index(archive).await?;
        }
        self.validate(Some(archive), |_| Ok(())).await
    }

    async fn validate(
        &self,
        archive: Option<&A>,
        mut on_entry: impl FnMut(&Entry) -> Result<()>,
    ) -> Result<()> {
        let mut cursor = 32;
        let mut directories = BTreeSet::new();
        let mut metadata = self.options.max_directory_bytes;
        let mut output = self.options.max_output_bytes;
        for number in 0..self.index.pages.len() {
            for entry in self.page(number).await? {
                if entry.data_offset != cursor {
                    return Err(malformed("check payload continuity across pages"));
                }
                cursor += entry.stored_size;
                if let Some((parent, _)) = entry.path.rsplit_once('/')
                    && !directories.contains(parent)
                {
                    return Err(malformed("check parent directory"));
                }
                if entry.kind == EntryKind::Directory {
                    metadata = metadata
                        .checked_sub(entry.path.len() as u64)
                        .ok_or_else(|| {
                            Error::new(ErrorKind::ResourceLimit, "retain directory paths")
                        })?;
                    directories.insert(entry.path.clone());
                } else if let Some(archive) = archive {
                    payload::copy(archive, &entry, &mut std::io::sink(), &mut output).await?;
                }
                on_entry(&entry)?;
            }
        }
        Ok(())
    }
}

/// Fallible, page-at-a-time listing. An error terminates the listing.
pub struct Entries<'r, 'a, I: ?Sized, A: ?Sized> {
    reader: &'r Reader<'a, I, A>,
    prefix: String,
    number: usize,
    pending: std::vec::IntoIter<Entry>,
    done: bool,
}

impl<I: AsyncByteSource + ?Sized, A: AsyncByteSource + ?Sized> Entries<'_, '_, I, A> {
    pub async fn next_async(&mut self) -> Option<Result<Entry>> {
        while !self.done {
            for entry in self.pending.by_ref() {
                if entry.path < self.prefix {
                    continue;
                }
                if entry.path.starts_with(&self.prefix) {
                    return Some(Ok(entry));
                }
                self.done = true;
                return None;
            }
            let page = self.reader.index.pages.get(self.number)?;
            if page.key > self.prefix && !page.key.starts_with(&self.prefix) {
                self.done = true;
                return None;
            }
            match self.reader.page(self.number).await {
                Ok(entries) => self.pending = entries.into_iter(),
                Err(error) => {
                    self.done = true;
                    return Some(Err(error));
                }
            }
            self.number += 1;
        }
        None
    }
}

impl<'a, I: ByteSource + ?Sized> Reader<'a, I> {
    /// Open a self-contained .gga archive.
    pub fn open(archive: &'a I, options: ReadOptions) -> Result<Self> {
        immediate(Self::open_async(archive, options))
    }

    /// Open a detached .ggi for offline listing and lookup.
    pub fn open_index(index: &'a I, options: ReadOptions) -> Result<Self> {
        immediate(Self::open_index_async(index, options))
    }
}

impl<'a, I: ByteSource + ?Sized, A: ByteSource + ?Sized> Reader<'a, I, A> {
    /// Require a matching pair. A mismatch never silently falls back to the archive.
    pub fn open_pair(archive: &'a A, index: &'a I, options: ReadOptions) -> Result<Self> {
        immediate(Self::open_pair_async(archive, index, options))
    }

    /// Read at most one complete index page, without fetching payloads.
    pub fn lookup(&self, path: &str) -> Result<Entry> {
        immediate(self.lookup_async(path))
    }

    /// Validate the entire index including cross-page and parent relationships.
    /// No payloads are decoded. A detached index remains unchecked against its archive.
    pub fn verify_index(&self) -> Result<()> {
        immediate(self.validate(None, |_| Ok(())))
    }

    /// Notify the caller after each verified entry. An error stops verification.
    pub fn verify_with(&self, on_entry: impl FnMut(&Entry) -> Result<()>) -> Result<()> {
        let archive = self.archive()?;
        if self.pairing == Pairing::Matched {
            immediate(self.compare_index(archive))?;
        }
        immediate(self.validate(Some(archive), on_entry))
    }

    /// Bind a validated entry to the source for subsequent streaming.
    pub fn item(&self, path: &str) -> Result<ReadEntry<'a, A>> {
        Ok(ReadEntry {
            entry: self.lookup(path)?,
            archive: self.archive,
            limit: self.options.max_output_bytes,
        })
    }

    /// Stream a file. Discard all output if any error occurs, including a final digest failure.
    pub fn read_to(&self, path: &str, sink: &mut (impl Write + ?Sized)) -> Result<()> {
        immediate(self.read_to_async(path, sink))
    }

    /// Validate all pages, parents, offsets and payloads, including byte-for-byte
    /// equality with the embedded index when an external index was supplied.
    pub fn verify(&self) -> Result<()> {
        immediate(self.verify_async())
    }
}

impl<I: ByteSource + ?Sized, A: ByteSource + ?Sized> Iterator for Entries<'_, '_, I, A> {
    type Item = Result<Entry>;
    fn next(&mut self) -> Option<Self::Item> {
        immediate(self.next_async())
    }
}

/// A validated entry tied to its original immutable archive, if available.
pub struct ReadEntry<'a, A: ?Sized> {
    entry: Entry,
    archive: Option<&'a A>,
    limit: u64,
}

impl<A: ByteSource + ?Sized> ReadEntry<'_, A> {
    pub fn metadata(&self) -> &Entry {
        &self.entry
    }

    /// Stream this file without fetching its index page again. Discard output on error.
    pub fn read_to(&self, sink: &mut (impl Write + ?Sized)) -> Result<()> {
        let source = self
            .archive
            .ok_or_else(|| Error::new(ErrorKind::Unavailable, "access detached archive"))?;
        if self.entry.kind != EntryKind::File {
            return Err(Error::new(ErrorKind::Unsupported, "read directory as file"));
        }
        let mut budget = self.limit;
        immediate(payload::copy(source, &self.entry, sink, &mut budget))
    }
}

impl<'a, I: ByteSource + ?Sized, A: ByteSource + ?Sized> Entries<'_, 'a, I, A> {
    /// Advance the same iterator and retain the ability to stream each file.
    pub fn next_item(&mut self) -> Option<Result<ReadEntry<'a, A>>> {
        self.next().map(|result| {
            result.map(|entry| ReadEntry {
                entry,
                archive: self.reader.archive,
                limit: self.reader.options.max_output_bytes,
            })
        })
    }
}
