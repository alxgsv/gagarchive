//! The writer is exercised through the public API with sequential output.
use gaga_core::{Codec, EntryMetadata, ErrorKind, Reader, Result, WriteOptions, Writer};
use std::io::{self, Cursor, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const META: EntryMetadata = EntryMetadata {
    mode: None,
    mtime_ns: None,
};

#[test]
fn fresh_id_per_archive_and_no_output_with_invalid_options() -> Result<()> {
    let writer = Writer::new(io::sink(), Default::default())?;
    let id = writer.archive_id();
    assert_eq!(id[6] >> 4, 4);
    assert_eq!(id[8] >> 6, 2);
    assert_eq!(writer.finish()?.archive_id, id);
    assert_ne!(
        Writer::new(io::sink(), Default::default())?.archive_id(),
        id
    );
    for options in [
        WriteOptions {
            archive_id: Some([0; 16]),
            ..Default::default()
        },
        WriteOptions {
            page_size: 0,
            ..Default::default()
        },
        WriteOptions {
            page_size: (1 << 20) + 1,
            ..Default::default()
        },
        WriteOptions {
            zstd_level: i32::MAX,
            ..Default::default()
        },
    ] {
        let mut bytes = Vec::new();
        assert!(Writer::new(&mut bytes, options).is_err());
        assert!(bytes.is_empty());
    }
    Ok(())
}

#[test]
fn rejects_bad_paths_metadata_missing_parents_and_duplicate_entries() -> Result<()> {
    for path in [
        "",
        "/a",
        "a/",
        ".",
        "..",
        "d/../x",
        "C:file",
        "a\\b",
        "x\0y",
        "p/x",
        &"a".repeat(65536),
    ] {
        let mut w = Writer::new(io::sink(), Default::default())?;
        assert_eq!(
            w.add_directory(path, META).unwrap_err().kind(),
            ErrorKind::Malformed
        );
        assert!(w.finish().is_err());
    }
    for second in ["p", "a", "p/file"] {
        let mut w = Writer::new(io::sink(), Default::default())?;
        w.add_file("p", META, Codec::Store, io::empty())?;
        assert_eq!(
            w.add_directory(second, META).unwrap_err().kind(),
            ErrorKind::Malformed
        );
    }
    for metadata in [
        EntryMetadata {
            mode: Some(0o1000),
            ..META
        },
        EntryMetadata {
            mtime_ns: Some(i64::MIN),
            ..META
        },
    ] {
        let mut w = Writer::new(io::sink(), Default::default())?;
        assert_eq!(
            w.add_directory("p", metadata).unwrap_err().kind(),
            ErrorKind::Malformed
        );
    }
    Ok(())
}

#[test]
fn checkpoints_track_both_spools_and_file_boundaries() -> Result<()> {
    let mut pages = Cursor::new(Vec::new());
    let mut descriptors = Cursor::new(Vec::new());
    let mut archive = Vec::new();
    let mut w = Writer::with_spools(
        &mut archive,
        Default::default(),
        &mut pages,
        &mut descriptors,
    )?;
    assert_eq!(w.position().archive_offset, 32);
    let a = w.add_file("a", META, Codec::Store, &b"abc"[..])?;
    assert_eq!((a.data_offset, a.stored_size), (32, 3));
    assert_eq!(w.position().buffered_page_bytes, 73);
    let pos = w.checkpoint()?;
    assert_eq!(pos.archive_offset, 35);
    assert_eq!((pos.entry_count, pos.page_count), (1, 1));
    assert_eq!(
        (
            pos.page_bytes,
            pos.descriptor_bytes,
            pos.buffered_page_bytes
        ),
        (73, 57, 0)
    );
    assert_eq!(pos, w.checkpoint()?);
    let empty = w.add_file("b", META, Codec::Zstandard, io::empty())?;
    assert_eq!(
        (empty.codec, empty.data_offset, empty.stored_size),
        (Codec::Store, 35, 0)
    );
    let mut sidecar = Vec::new();
    let info = w.finish_with_index(&mut sidecar)?;
    assert_eq!(info.page_count, 2);
    assert_eq!(&sidecar[8..154], pages.get_ref());
    assert_eq!(&sidecar[218..332], descriptors.get_ref());
    assert!(archive.ends_with(&sidecar));
    Reader::open(&archive[..], Default::default())?.verify()
}

#[test]
fn mixed_pages_stream_multichunk_files_and_exact_unicode_paths() -> Result<()> {
    use sha2::{Digest, Sha256};
    let mut archive = Vec::new();
    let mut index = Vec::new();
    let options = WriteOptions {
        page_size: 80,
        ..Default::default()
    };
    let mut writer = Writer::new(&mut archive, options)?;
    let random: Vec<u8> = (0u32..10000)
        .flat_map(|n| Sha256::digest(n.to_le_bytes()))
        .collect();
    writer.add_directory("p", META)?;
    writer.add_file("p-", META, Codec::Store, &b"x"[..])?;
    writer.add_directory("p/empty", META)?;
    writer.add_file("p/файл", META, Codec::Zstandard, &random[..])?;
    let filled = writer.add_file("p/🪿", META, Codec::Zstandard, io::repeat(42).take(1 << 20))?;
    assert!(filled.stored_size < filled.original_size);
    let info = writer.finish_with_index(&mut index)?;
    assert_eq!(info.page_count, 5);
    let reader = Reader::open_pair(&archive[..], &index[..], Default::default())?;
    reader.verify()?;
    let mut output = Vec::new();
    reader.read_to("p/файл", &mut output)?;
    assert_eq!(output, random);
    assert_eq!(reader.entries("p")?.count(), 3);
    Ok(())
}

struct Broken;
impl Read for Broken {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("read failure"))
    }
}

#[test]
fn failed_read_or_write_invalidates_writer() -> Result<()> {
    for codec in [Codec::Store, Codec::Zstandard] {
        let mut w = Writer::new(io::sink(), Default::default())?;
        let error = w
            .add_file("a", META, codec, (&b"x"[..]).chain(Broken))
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Unavailable);
        assert!(w.add_directory("b", META).is_err());
        assert!(w.finish().is_err());
    }
    let mut bytes = [0; 33];
    let mut w = Writer::new(&mut bytes[..], Default::default())?;
    assert!(w.add_file("a", META, Codec::Store, &b"abc"[..]).is_err());
    assert!(w.finish().is_err());
    Ok(())
}

#[test]
fn abort_mid_file_or_during_finalization() -> Result<()> {
    use std::sync::atomic::AtomicUsize;
    let mut w = Writer::new(io::sink(), Default::default())?;
    let polls = AtomicUsize::new(0);
    w.set_cancel_check(move || polls.fetch_add(1, Ordering::Relaxed) >= 4);
    let error = w
        .add_file("a", META, Codec::Store, io::repeat(0).take(1 << 20))
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Cancelled);
    assert!(w.finish().is_err());

    let mut w = Writer::new(io::sink(), Default::default())?;
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancelled);
    w.set_cancel_check(move || flag.load(Ordering::Relaxed));
    w.add_directory("ok", META)?;
    cancelled.store(true, Ordering::Relaxed);
    assert_eq!(w.finish().unwrap_err().kind(), ErrorKind::Cancelled);
    Ok(())
}

#[test]
fn partial_footer_or_sidecar_is_never_success() -> Result<()> {
    let mut archive = [0; 167];
    let writer = Writer::new(&mut archive[..], Default::default())?;
    assert_eq!(writer.finish().unwrap_err().kind(), ErrorKind::Unavailable);
    let mut sidecar = [0; 135];
    let writer = Writer::new(io::sink(), Default::default())?;
    assert_eq!(
        writer
            .finish_with_index(&mut sidecar[..])
            .unwrap_err()
            .kind(),
        ErrorKind::Unavailable
    );
    Ok(())
}

#[derive(Default)]
struct ShortSink {
    bytes: Vec<u8>,
    fail_flush: bool,
}
impl Write for ShortSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = bytes.len().min(3);
        self.bytes.extend_from_slice(&bytes[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        if self.fail_flush {
            Err(io::Error::other("flush failure"))
        } else {
            Ok(())
        }
    }
}

#[test]
fn retry_short_writes_and_report_flush_errors() -> Result<()> {
    let mut sink = ShortSink::default();
    let mut w = Writer::new(&mut sink, Default::default())?;
    w.add_file("a", META, Codec::Store, &b"hello"[..])?;
    w.finish()?;
    Reader::open(&sink.bytes[..], Default::default())?.verify()?;
    let broken = ShortSink {
        fail_flush: true,
        ..Default::default()
    };
    assert!(Writer::new(broken, Default::default())?.finish().is_err());
    Ok(())
}

#[test]
fn reject_nonempty_storage_and_propagate_spool_failures() -> Result<()> {
    let mut output = Vec::new();
    let result = Writer::with_spools(
        &mut output,
        Default::default(),
        Cursor::new(vec![1]),
        Cursor::new(Vec::new()),
    );
    assert!(result.is_err());
    assert!(output.is_empty());

    // Both empty slices are seekable but have no capacity for writes.
    let mut writer = Writer::with_spools(
        io::sink(),
        Default::default(),
        Cursor::new(&mut [][..]),
        Cursor::new(&mut [][..]),
    )?;
    writer.add_directory("d", META)?;
    assert_eq!(
        writer.checkpoint().unwrap_err().kind(),
        ErrorKind::Unavailable
    );
    assert!(writer.finish().is_err());
    Ok(())
}

#[test]
fn large_index_replays_pages_and_descriptors_across_buffer_boundaries() -> Result<()> {
    let mut archive = Vec::new();
    let mut index = Vec::new();
    let options = WriteOptions {
        page_size: 1,
        ..Default::default()
    };
    let mut writer = Writer::new(&mut archive, options)?;
    for i in 0..1200 {
        writer.add_directory(&format!("d{i:04}"), META)?;
    }
    let position = writer.position();
    assert!(position.descriptor_bytes > 65536 && position.page_bytes > 65536);
    assert_eq!(position.page_count, 1200);
    let info = writer.finish_with_index(&mut index)?;
    assert_eq!(info.index_size, index.len() as u64);
    assert!(archive.ends_with(&index));
    Reader::open_pair(&archive[..], &index[..], Default::default())?.verify()
}

#[test]
fn failed_page_write_preserves_last_successful_position() -> Result<()> {
    for directory in [false, true] {
        let options = WriteOptions {
            page_size: 146,
            ..Default::default()
        };
        let mut writer = Writer::with_spools(
            io::sink(),
            options,
            Cursor::new(&mut [][..]),
            Cursor::new(&mut [][..]),
        )?;
        writer.add_file("a", META, Codec::Store, &b"one"[..])?;
        let before = writer.position();
        let failed = if directory {
            writer.add_directory("b", META)
        } else {
            writer.add_file("b", META, Codec::Store, &b"two"[..])
        };
        assert_eq!(failed.unwrap_err().kind(), ErrorKind::Unavailable);
        assert_eq!(writer.position(), before);
        assert!(writer.finish().is_err());
    }
    Ok(())
}

#[test]
fn independent_frames_keep_smaller_windows_and_cap_large_ones() -> Result<()> {
    for (level, max_descriptor) in [(1, 0x48), (3, 0x58), (19, 0x68), (20, 0x68), (22, 0x68)] {
        let mut archive = Vec::new();
        let options = WriteOptions {
            zstd_level: level,
            ..Default::default()
        };
        let mut writer = Writer::new(&mut archive, options)?;
        let a = writer.add_file("a", META, Codec::Zstandard, &b"first"[..])?;
        let empty = writer.add_file("b", META, Codec::Zstandard, io::empty())?;
        assert_eq!(empty.codec, Codec::Store);
        writer.add_file("c", META, Codec::Store, &b"plain"[..])?;
        let d = writer.add_file("d", META, Codec::Zstandard, &b"last"[..])?;
        writer.finish()?;
        for file in [a, d] {
            let start = file.data_offset as usize;
            assert_eq!(archive[start + 4] & 0x20, 0);
            assert!(archive[start + 5] <= max_descriptor, "level {level}");
        }
        Reader::open(&archive[..], Default::default())?.verify()?;
    }
    Ok(())
}

#[test]
fn restore_payload_prefix_rebuilds_index_without_rewriting_payloads() -> Result<()> {
    let mut bytes = Vec::new();
    let mut writer = Writer::new(&mut bytes, WriteOptions::default())?;
    let dir = writer.add_directory("a", META)?;
    let file = writer.add_file("a/b", META, Codec::Zstandard, &b"original"[..])?;
    let settings = WriteOptions {
        archive_id: Some(writer.archive_id()),
        ..Default::default()
    };
    drop(writer);
    let header = bytes[..32].try_into().unwrap();
    let end = bytes.len() as u64;
    let spool = || Cursor::new(Vec::new());
    let mut gap = file.clone();
    gap.data_offset += 1;
    let mut wrong = settings;
    wrong.archive_id.as_mut().unwrap()[0] ^= 1;
    for (opts, size, entries) in [
        (settings, end, vec![file.clone()]),
        (settings, end, vec![dir.clone(), gap]),
        (settings, end + 1, vec![dir.clone(), file.clone()]),
        (settings, end - 1, vec![dir.clone(), file.clone()]),
        (wrong, end, vec![dir.clone(), file.clone()]),
        (settings, end, vec![dir.clone(), dir.clone(), file.clone()]),
    ] {
        assert!(
            Writer::with_payload_prefix(
                &mut bytes,
                opts,
                spool(),
                spool(),
                &header,
                size,
                entries.into_iter().map(Ok)
            )
            .is_err()
        );
        assert_eq!(bytes.len() as u64, end);
    }
    let original = bytes.clone();
    let mut resumed = Writer::with_payload_prefix(
        &mut bytes,
        settings,
        spool(),
        spool(),
        &header,
        end,
        [Ok(dir), Ok(file)],
    )?;
    resumed.add_file("a/c", META, Codec::Store, &b"new"[..])?;
    let mut index = Vec::new();
    resumed.finish_with_index(&mut index)?;
    assert!(bytes.starts_with(&original));
    let reader = Reader::open_pair(&bytes[..], &index[..], Default::default())?;
    reader.verify()?;
    let mut payload = Vec::new();
    reader.read_to("a/b", &mut payload)?;
    reader.read_to("a/c", &mut payload)?;
    assert_eq!(payload, b"originalnew");
    Ok(())
}
