use super::{Cancel, WritePosition, add_size, check_cancel, io_error};
use crate::payload::CHUNK;
use crate::{ArchiveInfo, Codec, Entry, EntryKind, Error, ErrorKind, Result};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};

pub(super) struct Spool<S> {
    pages: S,
    descriptors: S,
    page: Vec<u8>,
    first_key: String,
    records: u32,
    target: usize,
    position: WritePosition,
}

impl<S: Write + Read + Seek> Spool<S> {
    pub fn new(mut pages: S, mut descriptors: S, target: usize) -> Result<Self> {
        for stream in [&mut pages, &mut descriptors] {
            if stream
                .seek(SeekFrom::End(0))
                .map_err(io_error("inspect index spool"))?
                != 0
            {
                return Err(Error::new(
                    ErrorKind::Malformed,
                    "require empty index spools",
                ));
            }
        }
        Ok(Self {
            pages,
            descriptors,
            page: Vec::with_capacity(target),
            first_key: String::new(),
            records: 0,
            target,
            position: WritePosition::default(),
        })
    }

    pub fn position(&self, archive_offset: u64) -> WritePosition {
        WritePosition {
            archive_offset,
            buffered_page_bytes: self.page.len(),
            ..self.position
        }
    }

    pub fn push(&mut self, entry: &Entry) -> Result<()> {
        let size = 72 + entry.path.len();
        if self.page.len() + size > self.target {
            self.close_page()?;
        }
        if self.records == 0 {
            self.first_key.clone_from(&entry.path);
        }
        let page = &mut self.page;
        page.extend_from_slice(&(entry.path.len() as u32).to_le_bytes());
        page.push(match entry.kind {
            EntryKind::File => 0,
            EntryKind::Directory => 1,
        });
        page.push(match entry.codec {
            Codec::Store => 0,
            Codec::Zstandard => 1,
        });
        page.extend_from_slice(&entry.mode.unwrap_or(u16::MAX).to_le_bytes());
        page.extend_from_slice(&entry.mtime_ns.unwrap_or(i64::MIN).to_le_bytes());
        page.extend_from_slice(&entry.data_offset.to_le_bytes());
        page.extend_from_slice(&entry.stored_size.to_le_bytes());
        page.extend_from_slice(&entry.original_size.to_le_bytes());
        page.extend_from_slice(&entry.content_digest);
        page.extend_from_slice(entry.path.as_bytes());
        self.records += 1;
        self.position.entry_count = add_size(self.position.entry_count, 1)?;
        if self.page.len() >= self.target {
            self.close_page()?;
        }
        Ok(())
    }

    fn close_page(&mut self) -> Result<()> {
        if self.records == 0 {
            return Ok(());
        }
        let pos = &mut self.position;
        let size = self.page.len() as u64;
        let offset = add_size(8, pos.page_bytes)?;
        let mut descriptor = Vec::with_capacity(56 + self.first_key.len());
        descriptor.extend_from_slice(&offset.to_le_bytes());
        descriptor.extend_from_slice(&size.to_le_bytes());
        descriptor.extend_from_slice(&self.records.to_le_bytes());
        descriptor.extend_from_slice(&(self.first_key.len() as u32).to_le_bytes());
        descriptor.extend_from_slice(&Sha256::digest(&self.page));
        descriptor.extend_from_slice(self.first_key.as_bytes());

        self.pages
            .write_all(&self.page)
            .map_err(io_error("spool index page"))?;
        self.descriptors
            .write_all(&descriptor)
            .map_err(io_error("spool page descriptor"))?;
        pos.page_count = add_size(pos.page_count, 1)?;
        pos.page_bytes = add_size(pos.page_bytes, size)?;
        pos.descriptor_bytes = add_size(pos.descriptor_bytes, descriptor.len() as u64)?;
        self.page.clear();
        self.records = 0;
        Ok(())
    }

    pub fn flush(&mut self) -> Result<()> {
        self.close_page()?;
        self.pages.flush().map_err(io_error("flush index pages"))?;
        self.descriptors
            .flush()
            .map_err(io_error("flush page descriptors"))
    }

    pub fn finish(
        mut self,
        id: [u8; 16],
        base: u64,
        archive: &mut impl Write,
        index: &mut impl Write,
        cancel: &Cancel,
    ) -> Result<ArchiveInfo> {
        self.flush()?;
        let pos = self.position;
        let root_size = add_size(64, pos.descriptor_bytes)?;
        if root_size >= 1 << 61 {
            return Err(Error::new(ErrorKind::ResourceLimit, "hash index root"));
        }
        let index_size = add_size(add_size(8 + 64, root_size)?, pos.page_bytes)?;
        let archive_size = add_size(base, index_size)?;
        let mut emit = |bytes: &[u8]| -> Result<()> {
            check_cancel(cancel)?;
            archive
                .write_all(bytes)
                .map_err(io_error("append embedded index"))?;
            index
                .write_all(bytes)
                .map_err(io_error("write external index"))
        };

        emit(b"GAGINDEX")?;
        replay(&mut self.pages, pos.page_bytes, &mut emit)?;
        let mut root = [0; 64];
        root[..8].copy_from_slice(b"GAGROOT\0");
        root[8] = 1;
        root[16..32].copy_from_slice(&id);
        root[32..40].copy_from_slice(&archive_size.to_le_bytes());
        root[40..48].copy_from_slice(&index_size.to_le_bytes());
        root[48..56].copy_from_slice(&pos.entry_count.to_le_bytes());
        root[56..].copy_from_slice(&pos.page_count.to_le_bytes());
        emit(&root)?;
        let mut digest = Sha256::new();
        digest.update(root);
        replay(&mut self.descriptors, pos.descriptor_bytes, |bytes| {
            digest.update(bytes);
            emit(bytes)
        })?;

        let mut footer = [0; 64];
        footer[..8].copy_from_slice(b"GAGFOOT\0");
        footer[8] = 1;
        footer[16..24].copy_from_slice(&index_size.to_le_bytes());
        footer[24..32].copy_from_slice(&root_size.to_le_bytes());
        footer[32..].copy_from_slice(&digest.finalize());
        emit(&footer)?;
        archive.flush().map_err(io_error("flush archive"))?;
        index.flush().map_err(io_error("flush external index"))?;
        Ok(ArchiveInfo {
            archive_id: id,
            archive_size,
            index_size,
            entry_count: pos.entry_count,
            page_count: pos.page_count,
        })
    }
}

fn replay(
    stream: &mut (impl Read + Seek),
    mut len: u64,
    mut emit: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    stream.rewind().map_err(io_error("rewind index spool"))?;
    let mut buffer = vec![0; len.min(CHUNK as u64) as usize];
    while len != 0 {
        let size = len.min(CHUNK as u64) as usize;
        stream
            .read_exact(&mut buffer[..size])
            .map_err(io_error("read index spool"))?;
        emit(&buffer[..size])?;
        len -= size as u64;
    }
    Ok(())
}
