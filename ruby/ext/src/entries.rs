//! Archive entries. Properties become Ruby objects only when asked for.

use gaga_core::{Codec, EntryKind};
use magnus::{RString, Ruby, StaticSymbol, TryConvert, Value};
use std::hash::{DefaultHasher, Hash, Hasher};

#[magnus::wrap(class = "Gagarchive::Entry", free_immediately, size)]
pub struct Entry(pub gaga_core::Entry);

impl Entry {
    pub fn path(&self) -> &str {
        &self.0.path
    }
    pub fn kind(ruby: &Ruby, this: &Self) -> StaticSymbol {
        ruby.sym_new(match this.0.kind {
            EntryKind::File => "file",
            EntryKind::Directory => "directory",
        })
    }
    pub fn codec(ruby: &Ruby, this: &Self) -> StaticSymbol {
        ruby.sym_new(match this.0.codec {
            Codec::Store => "store",
            Codec::Zstandard => "zstd",
        })
    }
    pub fn mode(&self) -> Option<u16> {
        self.0.mode
    }
    pub fn mtime_ns(&self) -> Option<i64> {
        self.0.mtime_ns
    }
    pub fn data_offset(&self) -> u64 {
        self.0.data_offset
    }
    pub fn stored_size(&self) -> u64 {
        self.0.stored_size
    }
    pub fn original_size(&self) -> u64 {
        self.0.original_size
    }
    pub fn content_digest(ruby: &Ruby, this: &Self) -> RString {
        ruby.str_from_slice(&this.0.content_digest)
    }
    pub fn is_file(&self) -> bool {
        self.0.kind == EntryKind::File
    }
    pub fn is_directory(&self) -> bool {
        self.0.kind == EntryKind::Directory
    }
    pub fn equals(&self, other: Value) -> bool {
        <&Self>::try_convert(other).is_ok_and(|other| other.0 == self.0)
    }
    /// Ruby expects an Integer that fits its hash tables.
    pub fn hash(&self) -> u64 {
        let mut hash = DefaultHasher::new();
        self.0.path.hash(&mut hash);
        self.0.content_digest.hash(&mut hash);
        hash.finish() >> 2
    }
}
