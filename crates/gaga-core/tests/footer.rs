use gaga_core::{ByteSource, ErrorKind, Footer, ObjectKind, ReadOptions};

const EMPTY: &[u8] = include_bytes!("../../../tests/vectors/empty.ggi");
const OPTIONS: ReadOptions = ReadOptions { max_root_bytes: 64 };

#[test]
fn suffix_parser_rejects_invalid_fields_before_applying_local_limits() {
    let original: [u8; Footer::SIZE] = EMPTY.last_chunk().copied().unwrap();
    for (offset, value, expected) in [
        (0, 0, ErrorKind::Malformed),
        (8, 2, ErrorKind::Unsupported),
        (12, 1, ErrorKind::Malformed),
        (16, 0, ErrorKind::Malformed),
        (24, 63, ErrorKind::Malformed),
        (24, 65, ErrorKind::Malformed),
    ] {
        let mut bytes = original;
        bytes[offset] = value;
        let error = Footer::parse(
            &bytes,
            EMPTY.byte_len(),
            ObjectKind::ExternalIndex,
            ReadOptions { max_root_bytes: 0 },
        )
        .unwrap_err();
        assert_eq!(error.kind(), expected, "offset {offset}");
    }
}

#[test]
fn footer_must_fit_the_specified_object_kind() {
    let footer = EMPTY.last_chunk().unwrap();
    for (kind, len) in [
        (ObjectKind::ExternalIndex, 135),
        (ObjectKind::ExternalIndex, 137),
        (ObjectKind::Archive, 0),
        (ObjectKind::Archive, 167),
    ] {
        let error = Footer::parse(footer, len, kind, OPTIONS).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Malformed);
    }
    let archive = Footer::parse(footer, 168, ObjectKind::Archive, OPTIONS).unwrap();
    let index = Footer::read(EMPTY, ObjectKind::ExternalIndex, OPTIONS).unwrap();
    assert_eq!(archive, index);
}

#[test]
fn short_objects_and_unrepresentable_ranges_do_not_wrap() {
    for len in [0, 63, 64, 135] {
        let error = Footer::read(&EMPTY[..len], ObjectKind::ExternalIndex, OPTIONS).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Malformed);
    }
    let error = EMPTY.read_exact_at(u64::MAX, &mut [0; 1]).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unavailable);
}

#[test]
fn truncated_object_takes_precedence_over_an_unknown_version() {
    let mut bytes = EMPTY[1..].to_vec();
    let footer: &mut [u8; Footer::SIZE] = bytes.last_chunk_mut().unwrap();
    footer[8] = 2;
    let kind = ObjectKind::ExternalIndex;
    let parsed = Footer::parse(footer, 135, kind, OPTIONS).unwrap_err();
    let read = Footer::read(&bytes[..], kind, OPTIONS).unwrap_err();
    assert_eq!(parsed.kind(), ErrorKind::Malformed);
    assert_eq!(read.kind(), parsed.kind());
}
