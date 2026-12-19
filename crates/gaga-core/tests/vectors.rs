mod support;

use gaga_core::{ByteSource, ErrorKind, Footer, ObjectKind, ReadOptions};
use sha2::{Digest, Sha256};
use support::{RecordingSource, fixture, manifest};

const OPTIONS: ReadOptions = ReadOptions {
    max_root_bytes: 1 << 20,
};

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[test]
fn valid_pairs_match_manifest_and_have_identical_footers() {
    let cases = manifest();
    assert_eq!(cases.version, 1);
    assert_eq!(cases.valid.len(), 9);
    for (name, expected) in cases.valid {
        let archive = fixture(&format!("{name}.gga"));
        let index = fixture(&format!("{name}.ggi"));
        assert_eq!(digest(&archive), expected.archive_sha256, "{name}");
        assert_eq!(digest(&index), expected.index_sha256, "{name}");
        assert_eq!(archive.byte_len(), expected.archive_size);
        assert_eq!(index.byte_len(), expected.index_size);
        assert_eq!(
            hex::encode(&archive[16..32]),
            expected.archive_id.replace('-', "")
        );
        assert!(archive.ends_with(&index));

        let footer = Footer::read(&archive[..], ObjectKind::Archive, OPTIONS).unwrap();
        let external = Footer::read(&index[..], ObjectKind::ExternalIndex, OPTIONS).unwrap();
        assert_eq!(footer, external, "{name}");
        assert_eq!(footer.index_size, expected.index_size);
        assert_eq!(footer.root_size, expected.root_size);
        let end = index.len() - Footer::SIZE;
        let root = &index[end - footer.root_size as usize..end];
        assert_eq!(digest(root), hex::encode(footer.root_digest));
    }
}

#[test]
fn manifest_decodes_exact_paths_timestamps_and_payloads() {
    let cases = manifest();
    assert_eq!(cases.valid["single"].entries[0].timestamp(), i64::MIN);
    assert_eq!(cases.valid["directories"].entries[4].timestamp(), -1);
    assert!(cases.valid["bom"].entries[1].path().starts_with('\u{feff}'));
    for expected in cases.valid.values() {
        let paths: Vec<_> = expected.entries.iter().map(|entry| entry.path()).collect();
        assert!(paths.is_sorted_by(|a, b| a < b));
        for missing in &expected.absent {
            assert!(!paths.contains(missing));
        }
        for (parent, listing) in &expected.subtrees {
            let prefix = if parent.is_empty() {
                String::new()
            } else {
                format!("{parent}/")
            };
            let children: Vec<_> = paths
                .iter()
                .filter(|path| path.starts_with(&prefix))
                .cloned()
                .collect();
            assert_eq!(&children, listing);
        }
        for entry in &expected.entries {
            assert!(entry.page >= 1);
            assert!(entry.mode == u16::MAX || entry.mode <= 0o777);
            entry.timestamp();
            assert!(entry.data_offset >= 32);
            assert!(
                entry.data_offset.checked_add(entry.stored_size).unwrap()
                    <= expected.archive_size - expected.index_size
            );
            match &entry.data_hex {
                None => assert_eq!(entry.kind, 1),
                Some(data) => {
                    assert_eq!(entry.kind, 0);
                    assert!(matches!(entry.codec, 0 | 1));
                    let bytes = hex::decode(data).unwrap();
                    assert_eq!(bytes.byte_len(), entry.original_size);
                    assert_eq!(digest(&bytes), entry.content_digest);
                }
            }
        }
    }
}

#[test]
fn negative_inputs_match_manifest_and_references_resolve() {
    let cases = manifest();
    assert_eq!(cases.invalid.len(), 21);
    for (name, expected) in cases.invalid {
        let bytes = fixture(&format!("invalid/{name}.gga"));
        assert_eq!(digest(&bytes), expected.archive_sha256, "{name}");
        assert!(!expected.reject.is_empty());
    }
    assert_eq!(cases.reject_pairs.len(), 4);
    for [archive, index] in cases.reject_pairs {
        assert!(!fixture(&archive).is_empty());
        assert!(!fixture(&index).is_empty());
    }
    assert!(!fixture(&cases.reject_lookup.archive).is_empty());
    assert_eq!(cases.reject_lookup.path, "a");
}

#[test]
fn oversized_root_is_rejected_from_the_footer_alone() {
    let case = manifest().oversized_root;
    let len: u64 = case.index_size.parse().unwrap();
    assert_eq!(len, (1 << 61) + 136);
    let suffix = hex::decode(case.footer_hex).unwrap();
    let source = RecordingSource::new(len, &suffix);
    let error = Footer::read(&source, ObjectKind::ExternalIndex, OPTIONS).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Malformed);
    assert_eq!(*source.requests.borrow(), [(len - 64, 64)]);
}

#[test]
fn short_read_is_unavailable_even_if_the_prefix_looks_valid() {
    let index = fixture("single.ggi");
    let mut source = RecordingSource::new(index.byte_len(), &index);
    source.short_read = true;
    let error = Footer::read(&source, ObjectKind::ExternalIndex, OPTIONS).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unavailable);
    assert_eq!(*source.requests.borrow(), [(202, 64)]);
}

#[test]
#[should_panic(expected = "read past supplied suffix")]
fn out_of_range_request_cannot_wrap_back_into_the_suffix() {
    let source = RecordingSource::new(1, &[0]);
    source.read_exact_at(1 << 32, &mut [0]).unwrap();
}
