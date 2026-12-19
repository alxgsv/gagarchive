//! Public reader behavior beyond the static conformance corpus.

use gaga_core::{
    AsyncByteSource, ByteSource, Codec, Error, ErrorKind, FileSource, ReadOptions, Reader, Result,
    Writer,
};
use std::cell::Cell;
use std::task::{Context, Poll, Waker};

const SINGLE: &[u8] = include_bytes!("../../../tests/vectors/single.gga");
const INDEX: &[u8] = include_bytes!("../../../tests/vectors/single.ggi");
const DIRS: &[u8] = include_bytes!("../../../tests/vectors/directories.gga");

#[test]
fn caller_supplied_file_can_use_an_in_memory_index() -> Result<()> {
    let file = std::fs::File::open(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/vectors/single.gga"
    ))
    .unwrap();
    let archive = FileSource::new(file)?;
    let reader = Reader::open_pair(&archive, INDEX, ReadOptions::default())?;
    let mut output = Vec::new();
    reader.read_to("a", &mut output)?;
    assert_eq!(output, b"abc");
    reader.verify()
}

#[test]
fn pair_check_is_distinct_from_full_comparison() -> Result<()> {
    let mut archive = SINGLE.to_vec();
    archive[43] ^= 1; // Damage an embedded page without touching either footer.
    let reader = Reader::open_pair(&archive[..], INDEX, ReadOptions::default())?;
    reader.read_to("a", &mut std::io::sink())?;
    assert_eq!(reader.verify().unwrap_err().kind(), ErrorKind::Integrity);
    Ok(())
}

#[test]
fn output_is_provisional_and_sink_errors_are_propagated() -> Result<()> {
    let mut archive = SINGLE.to_vec();
    archive[32] ^= 1;
    let reader = Reader::open(&archive[..], ReadOptions::default())?;
    let mut bytes = Vec::new();
    let error = reader.read_to("a", &mut bytes).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Integrity);
    assert_eq!(bytes.len(), 3);
    let mut too_small = &mut [0; 2][..];
    let error = reader.read_to("a", &mut too_small).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unavailable);
    assert!(
        std::error::Error::source(&error)
            .unwrap()
            .is::<std::io::Error>()
    );
    Ok(())
}

#[test]
fn local_limits_apply_before_output_and_across_files() -> Result<()> {
    let mut options = ReadOptions {
        max_output_bytes: 2,
        ..Default::default()
    };
    let reader = Reader::open(SINGLE, options)?;
    let mut bytes = Vec::new();
    assert_eq!(
        reader.read_to("a", &mut bytes).unwrap_err().kind(),
        ErrorKind::ResourceLimit
    );
    assert!(bytes.is_empty());
    options.max_output_bytes = 3;
    let reader = Reader::open(DIRS, options)?;
    reader.read_to("d/sub/a", &mut bytes)?;
    assert_eq!(
        reader.verify().unwrap_err().kind(),
        ErrorKind::ResourceLimit
    );
    options.max_directory_bytes = 0;
    let reader = Reader::open(DIRS, options)?;
    assert_eq!(
        reader.verify().unwrap_err().operation(),
        "retain directory paths"
    );
    Ok(())
}

struct Delayed(&'static [u8]);

impl AsyncByteSource for Delayed {
    fn size(&self) -> u64 {
        self.0.byte_len()
    }
    async fn read_range(&self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        let mut first = true;
        std::future::poll_fn(|cx| {
            if std::mem::take(&mut first) {
                cx.waker().wake_by_ref();
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        })
        .await;
        self.0.read_exact_at(offset, buffer)
    }
}

#[test]
fn asynchronous_adapter_can_suspend_on_every_range() {
    let mut future = std::pin::pin!(async {
        let source = Delayed(SINGLE);
        let reader = Reader::open_async(&source, Default::default()).await?;
        let mut entries = reader.entries("")?;
        assert_eq!(entries.next_async().await.unwrap()?.path, "a");
        assert!(entries.next_async().await.is_none());
        let mut bytes = Vec::new();
        reader.read_to_async("a", &mut bytes).await?;
        assert_eq!(bytes, b"abc");
        reader.verify_async().await
    });
    let mut cx = Context::from_waker(Waker::noop());
    for poll in 0..20 {
        if let Poll::Ready(result) = future.as_mut().poll(&mut cx) {
            result.unwrap();
            assert!(poll > 1);
            return;
        }
    }
    panic!("reader made no progress");
}

const MIB: u64 = 1 << 20;

/// One read of this archive decodes to 4 MiB.
fn compressible() -> Vec<u8> {
    use std::io::Read;
    let mut archive = Vec::new();
    let mut writer = Writer::new(&mut archive, Default::default()).unwrap();
    let zeros = std::io::repeat(0).take(4 * MIB);
    let entry = writer
        .add_file("zeros", Default::default(), Codec::Zstandard, zeros)
        .unwrap();
    assert!(entry.stored_size < 64 * 1024);
    writer.finish().unwrap();
    archive
}

/// Stop after this many checkpoints.
struct Limited<'a>(&'a [u8], Cell<u64>);

impl ByteSource for Limited<'_> {
    fn byte_len(&self) -> u64 {
        self.0.byte_len()
    }
    fn read_exact_at(&self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        self.0.read_exact_at(offset, buffer)
    }
    fn checkpoint(&self) -> Result<()> {
        let Some(left) = self.1.get().checked_sub(1) else {
            return Err(Error::new(ErrorKind::Cancelled, "stop here"));
        };
        self.1.set(left);
        Ok(())
    }
}

#[test]
fn a_source_can_stop_the_decoder_between_two_reads() -> Result<()> {
    let archive = compressible();
    let source = Limited(&archive, Cell::new(3));
    let reader = Reader::open(&source, Default::default())?;
    let error = reader.verify().unwrap_err();
    assert_eq!(
        (error.kind(), error.operation()),
        (ErrorKind::Cancelled, "stop here")
    );
    source.1.set(3);
    let mut output = Vec::new();
    let error = reader.read_to("zeros", &mut output).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Cancelled);
    assert!((1..=4 * 64 * 1024).contains(&output.len()));

    source.1.set(u64::MAX);
    reader.verify()?;
    assert!(u64::MAX - source.1.get() >= 4 * MIB / (64 * 1024));
    Ok(())
}

/// Suspend at every checkpoint, but never in a read.
struct Suspending(Vec<u8>);

impl AsyncByteSource for Suspending {
    fn size(&self) -> u64 {
        self.0.len() as u64
    }
    async fn read_range(&self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        self.0[..].read_exact_at(offset, buffer)
    }
    async fn checkpoint_async(&self) -> Result<()> {
        let mut first = true;
        std::future::poll_fn(|_| match std::mem::take(&mut first) {
            true => Poll::Pending,
            false => Poll::Ready(Ok(())),
        })
        .await
    }
}

#[test]
fn an_asynchronous_source_can_suspend_the_decoder() {
    let source = Suspending(compressible());
    let mut future = std::pin::pin!(async {
        let reader = Reader::open_async(&source, Default::default()).await?;
        reader.verify_async().await
    });
    let mut cx = Context::from_waker(Waker::noop());
    let mut polls = 0;
    loop {
        polls += 1;
        if let Poll::Ready(result) = future.as_mut().poll(&mut cx) {
            break result.unwrap();
        }
    }
    assert!(polls > 4 * MIB / (64 * 1024), "{polls} polls");
}

// Appendix A has a single page at [43, 116) and its root at [116, 237).
// Recompute both hashes so malformed metadata reaches the structural checks.
fn rehash(archive: &mut [u8]) {
    use sha2::{Digest, Sha256};
    let page = Sha256::digest(&archive[43..116]);
    archive[204..236].copy_from_slice(&page);
    let root = Sha256::digest(&archive[116..237]);
    archive[269..301].copy_from_slice(&root);
}

#[test]
fn hashed_but_invalid_metadata_cannot_drive_unbounded_reads() {
    for (offset, size) in [
        (116 + 56, 8), // page count
        (180, 8),      // page offset
        (180 + 8, 8),  // page size
        (180 + 16, 4), // record count
        (180 + 20, 4), // descriptor key length
        (43, 4),       // entry path length
        (43 + 16, 8),  // data offset
        (43 + 24, 8),  // stored size
        (43 + 32, 8),  // original size
    ] {
        let mut archive = SINGLE.to_vec();
        archive[offset..offset + size].fill(0xff);
        rehash(&mut archive);
        let result =
            Reader::open(&archive[..], Default::default()).and_then(|reader| reader.lookup("a"));
        assert_eq!(
            result.unwrap_err().kind(),
            ErrorKind::Malformed,
            "offset {offset}"
        );
    }
}

#[test]
fn page_checks_distinguish_unknown_features_and_invalid_records() {
    for (offset, value, expected) in [
        (4, 2, ErrorKind::Unsupported),
        (5, 2, ErrorKind::Unsupported),
        (7, 0x02, ErrorKind::Malformed),
        (72, b'b', ErrorKind::Malformed),
    ] {
        let mut archive = SINGLE.to_vec();
        archive[43 + offset] = value;
        rehash(&mut archive);
        let reader = Reader::open(&archive[..], Default::default()).unwrap();
        assert_eq!(reader.lookup("a").unwrap_err().kind(), expected);
    }
}

#[test]
fn file_and_slice_enforce_the_same_range_bounds() -> Result<()> {
    let file = std::fs::File::open(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/vectors/single.gga"
    ))
    .unwrap();
    let source = FileSource::new(file)?;
    let end = source.byte_len();
    for (offset, len) in [
        (end, 0),
        (end - 1, 1),
        (end + 1, 0),
        (end, 1),
        (u64::MAX, 2),
    ] {
        let mut bytes = vec![0; len];
        let expected = SINGLE
            .read_exact_at(offset, &mut bytes)
            .map_err(|e| e.kind());
        let actual = source
            .read_exact_at(offset, &mut bytes)
            .map_err(|e| e.kind());
        assert_eq!(actual, expected, "offset={offset}, len={len}");
    }
    Ok(())
}
