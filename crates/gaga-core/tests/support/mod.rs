//! Shared test inputs. All expectations come from the independent v1 vectors.

mod source;

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

pub use source::RecordingSource;

pub fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/vectors")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
}

pub fn manifest() -> Manifest {
    serde_json::from_slice(&fixture("manifest.json")).unwrap()
}

#[derive(Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub valid: BTreeMap<String, Valid>,
    pub invalid: BTreeMap<String, Invalid>,
    pub reject_pairs: Vec<[String; 2]>,
    pub reject_lookup: Lookup,
    pub oversized_root: OversizedRoot,
}

#[derive(Deserialize)]
pub struct Valid {
    pub archive_id: String,
    pub archive_size: u64,
    pub index_size: u64,
    pub root_size: u64,
    pub archive_sha256: String,
    pub index_sha256: String,
    pub entries: Vec<Entry>,
    #[serde(default)]
    pub subtrees: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub absent: Vec<String>,
}

#[derive(Deserialize)]
pub struct Entry {
    pub path_hex: String,
    pub page: u64,
    pub kind: u8,
    pub codec: u8,
    pub mode: u16,
    pub mtime_ns: String,
    pub data_offset: u64,
    pub stored_size: u64,
    pub original_size: u64,
    pub content_digest: String,
    pub data_hex: Option<String>,
}

impl Entry {
    pub fn path(&self) -> String {
        String::from_utf8(hex::decode(&self.path_hex).unwrap()).unwrap()
    }

    pub fn timestamp(&self) -> i64 {
        self.mtime_ns.parse().unwrap()
    }
}

#[derive(Deserialize)]
pub struct Invalid {
    pub archive_sha256: String,
    pub reject: String,
}

#[derive(Deserialize)]
pub struct Lookup {
    pub archive: String,
    pub path: String,
}

#[derive(Deserialize)]
pub struct OversizedRoot {
    pub index_size: String,
    pub footer_hex: String,
}
