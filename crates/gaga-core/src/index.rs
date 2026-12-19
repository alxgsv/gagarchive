//! Parsing and validation of v1 structures. No transport or output policy.

use crate::{Error, ErrorKind, Footer, Result};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArchiveInfo {
    pub archive_id: [u8; 16],
    pub archive_size: u64,
    pub index_size: u64,
    pub entry_count: u64,
    pub page_count: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKind {
    File,
    Directory,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Codec {
    Store,
    Zstandard,
}

/// Path spelling and ordering are byte-exact. Unknown attributes are None.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    pub path: String,
    pub kind: EntryKind,
    pub codec: Codec,
    pub mode: Option<u16>,
    pub mtime_ns: Option<i64>,
    pub data_offset: u64,
    pub stored_size: u64,
    pub original_size: u64,
    pub content_digest: [u8; 32],
}

pub(crate) struct Page {
    pub key: String,
    pub offset: u64,
    pub size: u64,
    count: u32,
    digest: [u8; 32],
}

pub(crate) struct Index {
    pub info: ArchiveInfo,
    pub pages: Vec<Page>,
}

pub(crate) fn malformed(operation: &'static str) -> Error {
    Error::new(ErrorKind::Malformed, operation)
}

pub(crate) fn check_digest(
    bytes: &[u8],
    expected: &[u8; 32],
    operation: &'static str,
) -> Result<()> {
    if &<[u8; 32]>::from(Sha256::digest(bytes)) != expected {
        return Err(Error::new(ErrorKind::Integrity, operation));
    }
    Ok(())
}

pub(crate) fn check_id(id: &[u8; 16]) -> Result<()> {
    if id[6] >> 4 != 4 || id[8] >> 6 != 2 {
        return Err(malformed("check UUIDv4"));
    }
    Ok(())
}

/// Validate a complete archive entry path according to v1 section 4.3.
pub fn check_path(path: &str) -> Result<()> {
    if !(1..=65535).contains(&path.len())
        || path.contains(['\0', '\\'])
        || matches!(path.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic())
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(malformed("check entry path"));
    }
    Ok(())
}

struct Fields<'a>(&'a [u8]);
impl Fields<'_> {
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (bytes, rest) = self
            .0
            .split_first_chunk::<N>()
            .ok_or_else(|| malformed("read fixed-width field"))?;
        self.0 = rest;
        Ok(*bytes)
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes()?))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes()?))
    }

    fn path(&mut self, size: u32) -> Result<String> {
        let size = u16::try_from(size).map_err(|_| malformed("check path size"))?;
        let bytes = self
            .0
            .split_off(..usize::from(size))
            .ok_or_else(|| malformed("read path"))?;
        let path = std::str::from_utf8(bytes).map_err(|_| malformed("decode UTF-8 path"))?;
        check_path(path)?;
        Ok(path.to_owned())
    }

    fn header(&mut self, magic: &[u8; 8]) -> Result<[u8; 16]> {
        if &self.bytes::<8>()? != magic {
            return Err(malformed("check header magic"));
        }
        if self.u32()? != 1 {
            return Err(Error::new(ErrorKind::Unsupported, "check header version"));
        }
        if self.u32()? != 0 {
            return Err(malformed("check reserved field"));
        }
        let id = self.bytes::<16>()?;
        check_id(&id)?;
        Ok(id)
    }

    fn entry(&mut self, end: u64) -> Result<Entry> {
        let size = self.u32()?;
        let [kind, codec] = self.bytes()?;
        let kind = match kind {
            0 => EntryKind::File,
            1 => EntryKind::Directory,
            _ => return Err(Error::new(ErrorKind::Unsupported, "check entry kind")),
        };
        let codec = match codec {
            0 => Codec::Store,
            1 => Codec::Zstandard,
            _ => return Err(Error::new(ErrorKind::Unsupported, "check entry codec")),
        };
        let mode = match u16::from_le_bytes(self.bytes()?) {
            u16::MAX => None,
            n @ 0..=0o777 => Some(n),
            _ => return Err(malformed("check permission bits")),
        };
        let time = i64::from_le_bytes(self.bytes()?);
        let data_offset = self.u64()?;
        let stored_size = self.u64()?;
        let original_size = self.u64()?;
        let content_digest = self.bytes()?;
        let path = self.path(size)?;
        let entry = Entry {
            path,
            kind,
            codec,
            mode,
            mtime_ns: (time != i64::MIN).then_some(time),
            data_offset,
            stored_size,
            original_size,
            content_digest,
        };
        entry.check_payload(end)?;
        Ok(entry)
    }
}

impl Entry {
    pub(crate) fn check_payload(&self, end: u64) -> Result<()> {
        let Self {
            kind,
            codec,
            original_size,
            stored_size,
            data_offset,
            content_digest,
            ..
        } = *self;
        if !(32..=end).contains(&data_offset)
            || stored_size > end - data_offset
            || original_size >= 1 << 61
        {
            return Err(malformed("check payload bounds"));
        }
        match codec {
            Codec::Store if stored_size != original_size => {
                return Err(malformed("check Store sizes"));
            }
            Codec::Zstandard if original_size == 0 || stored_size == 0 => {
                return Err(malformed("check compressed sizes"));
            }
            _ => {}
        }
        if kind == EntryKind::Directory {
            if original_size != 0 || content_digest != [0; 32] {
                return Err(malformed("check directory record"));
            }
        } else if original_size == 0 {
            check_digest(&[], &content_digest, "verify empty file digest")?;
        }
        Ok(())
    }
}

pub(crate) fn archive_id(header: &[u8; 32]) -> Result<[u8; 16]> {
    Fields(header).header(b"GAGARCH\0")
}

impl Index {
    pub fn parse(root: &[u8], footer: &Footer) -> Result<Self> {
        check_digest(root, &footer.root_digest, "verify root digest")?;
        let mut fields = Fields(root);
        let info = ArchiveInfo {
            archive_id: fields.header(b"GAGROOT\0")?,
            archive_size: fields.u64()?,
            index_size: fields.u64()?,
            entry_count: fields.u64()?,
            page_count: fields.u64()?,
        };
        if info.index_size != footer.index_size
            || info.archive_size < 168
            || info.index_size > info.archive_size - 32
            || (info.page_count == 0 && info.archive_size != 168)
            || info.page_count > (fields.0.len() / 57) as u64
        {
            return Err(malformed("check root sizes"));
        }

        // Footer bounds guarantee this subtraction fits. Never reserve from
        // a declared count until it fits the actual root bytes.
        let end = info.index_size - 64 - footer.root_size;
        let mut pages: Vec<Page> = Vec::new();
        pages
            .try_reserve_exact(info.page_count as usize)
            .map_err(|_| Error::new(ErrorKind::ResourceLimit, "allocate descriptors"))?;
        let mut cursor = 8;
        let mut remaining = info.entry_count;
        for _ in 0..info.page_count {
            let offset = fields.u64()?;
            let size = fields.u64()?;
            let count = fields.u32()?;
            let key_size = fields.u32()?;
            let digest = fields.bytes()?;
            let key = fields.path(key_size)?;
            // Each record has 72 fixed bytes and at least one path byte.
            // The exact first path length is already available in the key.
            let minimum_size = u64::from(count) * 73 + u64::from(key_size) - 1;
            if offset != cursor
                || size > end - cursor
                || size > 1 << 20
                || count == 0
                || minimum_size > size
                || pages.last().is_some_and(|prev| prev.key >= key)
            {
                return Err(malformed("check page descriptor"));
            }
            remaining = remaining
                .checked_sub(u64::from(count))
                .ok_or_else(|| malformed("check entry count"))?;
            cursor += size;
            pages.push(Page {
                key,
                offset,
                size,
                count,
                digest,
            });
        }
        if remaining != 0 || cursor != end || !fields.0.is_empty() {
            return Err(malformed("check index layout"));
        }
        Ok(Self { info, pages })
    }

    pub fn page(&self, number: usize, bytes: &[u8]) -> Result<Vec<Entry>> {
        let page = &self.pages[number];
        check_digest(bytes, &page.digest, "verify page digest")?;
        let mut fields = Fields(bytes);
        let end = self.info.archive_size - self.info.index_size;
        let mut entries: Vec<Entry> = Vec::with_capacity(page.count as usize);
        let mut cursor = (number == 0).then_some(32);
        for _ in 0..page.count {
            let entry = fields.entry(end)?;
            if entries
                .last()
                .map_or_else(|| entry.path != page.key, |prev| prev.path >= entry.path)
                || self
                    .pages
                    .get(number + 1)
                    .is_some_and(|next| entry.path >= next.key)
                || cursor.is_some_and(|expected| entry.data_offset != expected)
            {
                return Err(malformed("check page order and offsets"));
            }
            cursor = Some(entry.data_offset + entry.stored_size);
            entries.push(entry);
        }
        if !fields.0.is_empty() || (number + 1 == self.pages.len() && cursor != Some(end)) {
            return Err(malformed("check final page boundary"));
        }
        Ok(entries)
    }
}
