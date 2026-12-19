mod support;

use gaga_core::{ByteSource, ErrorKind, Footer, ObjectKind, ReadOptions};
use sha2::{Digest, Sha256};
use support::{RecordingSource, fixture, manifest};

const OPTIONS: ReadOptions = ReadOptions::new(1 << 20);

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
    let source = RecordingSource::new(index.byte_len(), &index);
    source.short_read.set(true);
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

use gaga_core::{Codec, EntryKind, Pairing, Reader};

#[test]
fn read_every_valid_archive_index_and_pair() {
    for (name, expected) in manifest().valid {
        let archive = fixture(&format!("{name}.gga"));
        let index = fixture(&format!("{name}.ggi"));
        let embedded = Reader::open(&archive[..], OPTIONS).unwrap();
        let offline = Reader::open_index(&index[..], OPTIONS).unwrap();
        let pair = Reader::open_pair(&archive[..], &index[..], OPTIONS).unwrap();
        assert_eq!(embedded.pairing(), Pairing::Embedded);
        assert_eq!(offline.pairing(), Pairing::Unchecked);
        assert_eq!(pair.pairing(), Pairing::Matched);
        assert_eq!(offline.verify().unwrap_err().kind(), ErrorKind::Unavailable);
        assert_eq!(
            offline.read_to("a", &mut Vec::new()).unwrap_err().kind(),
            ErrorKind::Unavailable
        );
        embedded.verify().unwrap_or_else(|e| panic!("{name}: {e}"));
        pair.verify().unwrap();
        for reader in [&embedded, &offline, &pair] {
            let info = reader.info();
            assert_eq!(info.archive_size, expected.archive_size);
            assert_eq!(info.index_size, expected.index_size);
            assert_eq!(
                hex::encode(info.archive_id),
                expected.archive_id.replace('-', "")
            );
            assert_eq!(
                info.page_count,
                expected.entries.last().map_or(0, |e| e.page)
            );
            assert_eq!(info.entry_count, expected.entries.len() as u64);
            let listing = reader
                .entries("")
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(listing.len(), expected.entries.len());
            for (entry, item) in listing.iter().zip(&expected.entries) {
                let path = item.path();
                assert_eq!(entry.path, path);
                assert_eq!(entry, &reader.lookup(&path).unwrap());
                assert_eq!(
                    entry.kind,
                    if item.kind == 0 {
                        EntryKind::File
                    } else {
                        EntryKind::Directory
                    }
                );
                assert_eq!(
                    entry.codec,
                    if item.codec == 0 {
                        Codec::Store
                    } else {
                        Codec::Zstandard
                    }
                );
                assert_eq!(entry.mode.unwrap_or(u16::MAX), item.mode);
                assert_eq!(entry.mtime_ns.unwrap_or(i64::MIN), item.timestamp());
                assert_eq!(entry.data_offset, item.data_offset);
                assert_eq!(entry.original_size, item.original_size);
                assert_eq!(entry.stored_size, item.stored_size);
                assert_eq!(hex::encode(entry.content_digest), item.content_digest);
                if reader.pairing() != Pairing::Unchecked
                    && let Some(data) = &item.data_hex
                {
                    let mut buffer = Vec::new();
                    reader.read_to(&path, &mut buffer).unwrap();
                    assert_eq!(&hex::encode(buffer), data);
                }
            }
            for (dir, paths) in &expected.subtrees {
                let children: Vec<_> = reader
                    .entries(dir)
                    .unwrap()
                    .map(|entry| entry.unwrap().path)
                    .collect();
                assert_eq!(&children, paths);
            }
            for path in &expected.absent {
                assert_eq!(reader.lookup(path).unwrap_err().kind(), ErrorKind::NotFound);
            }
        }
    }
}

#[test]
fn reject_all_invalid_archives_with_specific_categories() {
    for (name, case) in manifest().invalid {
        let archive = fixture(&format!("invalid/{name}.gga"));
        let result = Reader::open(&archive[..], OPTIONS).and_then(|reader| reader.verify());
        let expected = match name.as_str() {
            "uuid" | "content" | "page" | "root" | "footer" | "checksum" => ErrorKind::Integrity,
            _ => ErrorKind::Malformed,
        };
        assert_eq!(
            result.unwrap_err().kind(),
            expected,
            "{name}: {}",
            case.reject
        );
    }
}

#[test]
fn reject_pairs_and_invalid_records_after_a_lookup_hit() {
    let cases = manifest();
    for [archive, index] in cases.reject_pairs {
        let bytes = fixture(&archive);
        let sidecar = fixture(&index);
        let expected = if matches!(archive.as_str(), "invalid/uuid.gga" | "invalid/footer.gga") {
            ErrorKind::Integrity
        } else {
            ErrorKind::Malformed
        };
        let result = Reader::open_pair(&bytes[..], &sidecar[..], OPTIONS);
        assert_eq!(result.err().unwrap().kind(), expected, "{archive}");
    }
    let lookup = cases.reject_lookup;
    let archive = fixture(&lookup.archive);
    let reader = Reader::open(&archive[..], OPTIONS).unwrap();
    assert_eq!(
        reader.lookup(&lookup.path).unwrap_err().kind(),
        ErrorKind::Malformed
    );
}

#[test]
fn lookup_reads_only_the_candidate_page_and_no_empty_payload() {
    let archive = fixture("multipage.gga");
    let source = RecordingSource::new(archive.byte_len(), &archive);
    let reader = Reader::open(&source, OPTIONS).unwrap();
    source.requests.borrow_mut().clear();
    assert_eq!(reader.lookup("p/x").unwrap().path, "p/x");
    // Header + 3 payload bytes + marker + first page ("p", "p-").
    assert_eq!(*source.requests.borrow(), [(32 + 3 + 8 + 73 + 74, 75)]);
    source.requests.borrow_mut().clear();
    reader.read_to("q", &mut Vec::new()).unwrap();
    assert_eq!(
        *source.requests.borrow(),
        [(32 + 3 + 8 + 73 + 74 + 75, 148)]
    );
}

#[test]
fn index_validation_skips_data_and_streaming_an_item_skips_metadata() {
    let archive = fixture("single.gga");
    let source = RecordingSource::new(archive.byte_len(), &archive);
    let reader = Reader::open(&source, OPTIONS).unwrap();
    source.requests.borrow_mut().clear();
    reader.verify_index().unwrap();
    assert_eq!(*source.requests.borrow(), [(43, 73)]);

    let mut entries = reader.entries("").unwrap();
    let item = entries.next_item().unwrap().unwrap();
    assert_eq!(item.metadata().path, "a");
    assert!(entries.next().is_none());
    source.requests.borrow_mut().clear();
    let mut bytes = Vec::new();
    item.read_to(&mut bytes).unwrap();
    assert_eq!(&bytes, b"abc");
    assert_eq!(*source.requests.borrow(), [(32, 3)]);
}

#[test]
fn oversized_root_and_failed_page_reads_cannot_look_empty() {
    let case = manifest().oversized_root;
    let suffix = hex::decode(case.footer_hex).unwrap();
    let len = case.index_size.parse().unwrap();
    let source = RecordingSource::new(len, &suffix);
    assert_eq!(
        Reader::open_index(&source, OPTIONS).err().unwrap().kind(),
        ErrorKind::Malformed
    );
    assert_eq!(*source.requests.borrow(), [(len - 64, 64)]);

    let index = fixture("single.ggi");
    let source = RecordingSource::new(index.byte_len(), &index);
    let reader = Reader::open_index(&source, OPTIONS).unwrap();
    source.short_read.set(true);
    let mut entries = reader.entries("").unwrap();
    assert_eq!(
        entries.next().unwrap().unwrap_err().kind(),
        ErrorKind::Unavailable
    );
    assert!(entries.next().is_none());
    assert_eq!(
        reader.lookup("a").unwrap_err().kind(),
        ErrorKind::Unavailable
    );
}

#[test]
fn writer_reproduces_store_vectors_and_round_trips_both_codecs() {
    use gaga_core::{EntryMetadata, WriteOptions, Writer};
    for (name, expected) in manifest().valid {
        let mut archive = Vec::new();
        let mut index = Vec::new();
        let id = hex::decode(expected.archive_id.replace('-', ""))
            .unwrap()
            .try_into()
            .unwrap();
        let options = WriteOptions {
            archive_id: Some(id),
            ..Default::default()
        };
        let mut writer = Writer::new(&mut archive, options).unwrap();
        let mut entries = Vec::new();
        let mut page = 1;
        for item in &expected.entries {
            if item.page != page {
                writer.checkpoint().unwrap();
                page = item.page;
            }
            let metadata = EntryMetadata {
                mode: (item.mode != u16::MAX).then_some(item.mode),
                mtime_ns: (item.timestamp() != i64::MIN).then_some(item.timestamp()),
            };
            let path = item.path();
            let result = match &item.data_hex {
                None => writer.add_directory(&path, metadata),
                Some(data) => {
                    let codec = if item.codec == 0 {
                        Codec::Store
                    } else {
                        Codec::Zstandard
                    };
                    writer.add_file(&path, metadata, codec, &hex::decode(data).unwrap()[..])
                }
            };
            entries.push(result.unwrap());
        }
        let info = writer.finish_with_index(&mut index).unwrap();
        assert!(archive.ends_with(&index));
        if expected.entries.iter().all(|item| item.codec == 0) {
            assert_eq!(archive, fixture(&format!("{name}.gga")), "{name}");
            assert_eq!(index, fixture(&format!("{name}.ggi")), "{name}");
        }
        let reader = Reader::open_pair(&archive[..], &index[..], OPTIONS).unwrap();
        reader.verify().unwrap();
        assert_eq!(reader.info(), &info);
        assert_eq!(
            reader
                .entries("")
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap(),
            entries
        );
        for item in &expected.entries {
            if let Some(data) = &item.data_hex {
                let mut output = Vec::new();
                reader.read_to(&item.path(), &mut output).unwrap();
                assert_eq!(&hex::encode(output), data);
            }
        }
    }
}
