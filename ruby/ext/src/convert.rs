//! Arguments from Ruby and plain values for lib/gagarchive/types.rb.

use crate::errors::OrRaise;
use gaga_core::{ArchiveInfo, ReadOptions, WritePosition};
use magnus::encoding::EncodingCapable;
use magnus::{Error, IntoValue, RString, Ruby, TryConvert, Value};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Copy the contents while holding the VM lock, so that nothing can change or
/// move them.
pub fn bytes(data: RString) -> Vec<u8> {
    data.to_bytes().into()
}

/// A path inside an archive. Its bytes are used as they are, whether Ruby
/// tags them as UTF-8 or as binary. Other encodings are never converted
/// silently, because the result would be another name.
pub struct ArchivePath(pub String);

impl TryConvert for ArchivePath {
    fn try_convert(value: Value) -> Result<Self, Error> {
        let ruby = Ruby::get_with(value);
        let text = RString::try_convert(value)?;
        let encoding = text.enc_get();
        let known = [
            ruby.utf8_encindex(),
            ruby.usascii_encindex(),
            ruby.ascii8bit_encindex(),
        ];
        if !known.contains(&encoding) {
            return Err(argument(&ruby, "archive path must be encoded in UTF-8"));
        }
        String::from_utf8(bytes(text))
            .map(Self)
            .map_err(|_| argument(&ruby, "archive path is not valid UTF-8"))
    }
}

pub fn argument(ruby: &Ruby, message: &'static str) -> Error {
    Error::new(ruby.exception_arg_error(), message)
}

/// The path of a local file as Ruby would pass it to the system.
pub struct LocalPath(PathBuf);

impl From<&Path> for LocalPath {
    fn from(path: &Path) -> Self {
        Self(path.into())
    }
}
impl IntoValue for LocalPath {
    fn into_value_with(self, ruby: &Ruby) -> Value {
        use std::os::unix::ffi::OsStrExt;
        let path = self.0.as_os_str().as_bytes();
        ruby.enc_str_new(path, ruby.filesystem_encoding())
            .into_value_with(ruby)
    }
}

/// Strings, Pathname and other objects with to_path.
pub type FilePath = PathBuf;

pub fn uuid(id: [u8; 16]) -> String {
    Uuid::from_bytes(id).to_string()
}

pub fn parse_uuid(ruby: &Ruby, id: &str) -> Result<[u8; 16], Error> {
    Uuid::parse_str(id)
        .map(Uuid::into_bytes)
        .map_err(|_| argument(ruby, "archive_id must be a UUID"))
}

pub fn options(
    max_root_bytes: Option<u64>,
    max_output_bytes: Option<u64>,
    max_directory_bytes: Option<u64>,
) -> ReadOptions {
    let default = ReadOptions::default();
    ReadOptions {
        max_root_bytes: max_root_bytes.unwrap_or(default.max_root_bytes),
        max_output_bytes: max_output_bytes.unwrap_or(default.max_output_bytes),
        max_directory_bytes: max_directory_bytes.unwrap_or(default.max_directory_bytes),
    }
}

pub type Info = (String, u64, u64, u64, u64);
pub fn info(info: &ArchiveInfo) -> Info {
    (
        uuid(info.archive_id),
        info.archive_size,
        info.index_size,
        info.entry_count,
        info.page_count,
    )
}

pub type Position = (u64, u64, u64, u64, u64);
pub fn position(p: WritePosition) -> Position {
    (
        p.archive_offset,
        p.entry_count,
        p.page_count,
        p.page_bytes,
        p.descriptor_bytes,
    )
}

/// Archive paths are checked before anything is read or written.
pub fn check_path(ruby: &Ruby, path: ArchivePath) -> Result<(), Error> {
    gaga_core::check_path(&path.0).or_raise(ruby)
}
