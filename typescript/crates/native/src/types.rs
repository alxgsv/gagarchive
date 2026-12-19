//! Values that cross the boundary. Every u64 becomes a bigint.

use gaga_core::{Error, ErrorKind};
use napi::bindgen_prelude::*;
use napi_derive::napi;

/// The TypeScript side has checked the range. Never truncate regardless.
pub fn exact(value: &BigInt) -> napi::Result<u64> {
    match value.get_u64() {
        (false, value, true) => Ok(value),
        _ => Err(crate::errors::raise(Error::new(
            ErrorKind::ResourceLimit,
            "represent a 64-bit value",
        ))),
    }
}

pub fn optional(value: Option<BigInt>) -> napi::Result<Option<u64>> {
    value.as_ref().map(exact).transpose()
}

pub fn uuid(id: &[u8; 16]) -> String {
    let hex = u128::from_be_bytes(*id);
    let text = format!("{hex:032x}");
    [
        &text[..8],
        &text[8..12],
        &text[12..16],
        &text[16..20],
        &text[20..],
    ]
    .join("-")
}

#[napi(object, object_from_js = false)]
pub struct ArchiveInfo {
    pub archive_id: String,
    pub archive_size: u64,
    pub index_size: u64,
    pub entry_count: u64,
    pub page_count: u64,
}

impl From<gaga_core::ArchiveInfo> for ArchiveInfo {
    fn from(info: gaga_core::ArchiveInfo) -> Self {
        Self {
            archive_id: uuid(&info.archive_id),
            archive_size: info.archive_size,
            index_size: info.index_size,
            entry_count: info.entry_count,
            page_count: info.page_count,
        }
    }
}

#[napi(object, object_from_js = false)]
pub struct Progress {
    pub completed_entries: u64,
    pub input_bytes: u64,
    pub output_bytes: u64,
}

impl From<gaga_app::Progress> for Progress {
    fn from(progress: gaga_app::Progress) -> Self {
        Self {
            completed_entries: progress.completed_entries,
            input_bytes: progress.input_bytes,
            output_bytes: progress.output_bytes,
        }
    }
}
