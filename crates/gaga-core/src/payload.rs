//! Decode one validated file in bounded chunks. No output is committed here.

use crate::index::malformed;
use crate::{AsyncByteSource, Codec, Entry, Error, ErrorKind, Result};
use sha2::{Digest, Sha256};
use std::io::Write;
use zstd_safe::{DCtx, DParameter, InBuffer, OutBuffer};

pub(crate) const CHUNK: usize = 64 * 1024;

struct Output<'a, W: ?Sized> {
    sink: &'a mut W,
    remaining: u64,
    digest: Sha256,
}

impl<W: Write + ?Sized> Output<'_, W> {
    fn emit(&mut self, bytes: &[u8]) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(bytes.len() as u64)
            .ok_or_else(|| malformed("bound decoded output"))?;
        self.sink.write_all(bytes).map_err(|e| {
            Error::new(ErrorKind::Unavailable, "write decoded bytes").with_source(e)
        })?;
        self.digest.update(bytes);
        Ok(())
    }
}

fn decode_error(code: usize) -> Error {
    use zstd_safe::zstd_sys::ZSTD_ErrorCode::*;
    let kind = match code.wrapping_neg() {
        n if n == ZSTD_error_checksum_wrong as usize => ErrorKind::Integrity,
        n if n == ZSTD_error_memory_allocation as usize => ErrorKind::ResourceLimit,
        _ => ErrorKind::Malformed,
    };
    Error::new(kind, zstd_safe::get_error_name(code))
}

fn decoder(prefix: &[u8], expected: u64) -> Result<DCtx<'static>> {
    // RFC 8878 section 3.1.1.1. Reject even a dictionary ID field set to
    // zero. Check the declared window before passing any bytes to the decoder.
    if prefix.len() < 6 || !prefix.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) || prefix[4] & 3 != 0 {
        return Err(malformed("check Zstandard frame header"));
    }
    // libzstd also returns None for an explicitly encoded u64::MAX.
    // Only the frame descriptor tells us whether the field was omitted.
    let single_segment = prefix[4] & 0x20 != 0;
    let has_size = single_segment || prefix[4] >> 6 != 0;
    let size = zstd_safe::get_frame_content_size(prefix)
        .map_err(|_| malformed("read Zstandard frame size"))?;
    if size != has_size.then_some(expected) {
        return Err(malformed("check Zstandard frame size"));
    }
    // Window descriptors are monotone. Exponent 13 and mantissa 0 mean 8 MiB.
    if (single_segment && expected > 1 << 23) || (!single_segment && prefix[5] > 13 << 3) {
        return Err(malformed("check Zstandard window"));
    }
    let mut decoder = DCtx::try_create()
        .ok_or_else(|| Error::new(ErrorKind::ResourceLimit, "allocate Zstandard decoder"))?;
    decoder
        .set_parameter(DParameter::WindowLogMax(23))
        .map_err(decode_error)?;
    Ok(decoder)
}

pub(crate) async fn copy(
    source: &(impl AsyncByteSource + ?Sized),
    entry: &Entry,
    sink: &mut (impl Write + ?Sized),
    budget: &mut u64,
) -> Result<()> {
    *budget = budget
        .checked_sub(entry.original_size)
        .ok_or_else(|| Error::new(ErrorKind::ResourceLimit, "check decoded byte limit"))?;
    // Empty files have already had their digests checked during page parsing.
    if entry.original_size == 0 {
        return Ok(());
    }

    let mut output = Output {
        sink,
        remaining: entry.original_size,
        digest: Sha256::new(),
    };
    let mut encoded = vec![0; entry.stored_size.min(CHUNK as u64) as usize];
    let mut decoded = Vec::new();
    let mut context = None;
    let mut remaining = entry.stored_size;
    let mut offset = entry.data_offset;
    let mut stream = source.blocking_payload(offset..offset + remaining)?;
    while remaining != 0 {
        let size = remaining.min(CHUNK as u64) as usize;
        let bytes = &mut encoded[..size];
        match &mut stream {
            Some(read) => read(bytes)?,
            None => source.read_range(offset, bytes).await?,
        }
        offset += size as u64;
        remaining -= size as u64;
        if entry.codec == Codec::Store {
            output.emit(bytes)?;
            continue;
        }

        let decoder = match &mut context {
            Some(decoder) => decoder,
            None => {
                decoded.resize(entry.original_size.min(CHUNK as u64) as usize, 0);
                context.insert(decoder(bytes, entry.original_size)?)
            }
        };
        let mut input = InBuffer { src: bytes, pos: 0 };
        loop {
            let before = input.pos;
            let mut chunk = OutBuffer::around(decoded.as_mut_slice());
            let hint = decoder
                .decompress_stream(&mut chunk, &mut input)
                .map_err(decode_error)?;
            let n = chunk.pos();
            output.emit(&decoded[..n])?;
            source.checkpoint_async().await?;
            if hint == 0 {
                if remaining != 0 || input.pos != size {
                    return Err(malformed("reject trailing Zstandard bytes"));
                }
                break;
            }
            if input.pos == size && n < decoded.len() {
                if remaining == 0 {
                    return Err(malformed("read complete Zstandard frame"));
                }
                break;
            }
            if before == input.pos && n == 0 {
                return Err(malformed("make Zstandard decoding progress"));
            }
        }
    }
    if output.remaining != 0 {
        return Err(malformed("check decoded length"));
    }
    if <[u8; 32]>::from(output.digest.finalize()) != entry.content_digest {
        return Err(Error::new(ErrorKind::Integrity, "verify file digest"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EntryKind, source::immediate};

    fn decode(encoded: &[u8], original: &[u8], codec: Codec) -> Result<Vec<u8>> {
        let entry = Entry {
            path: "file".into(),
            kind: EntryKind::File,
            codec,
            mode: None,
            mtime_ns: None,
            data_offset: 0,
            stored_size: encoded.len() as u64,
            original_size: original.len() as u64,
            content_digest: Sha256::digest(original).into(),
        };
        let mut bytes = Vec::new();
        let mut budget = entry.original_size;
        immediate(copy(encoded, &entry, &mut bytes, &mut budget))?;
        Ok(bytes)
    }

    fn compress(data: &[u8]) -> Vec<u8> {
        let mut encoded = Vec::with_capacity(zstd_safe::compress_bound(data.len()));
        zstd_safe::compress(&mut encoded, data, 1).unwrap();
        encoded
    }

    #[test]
    fn stored_and_compressed_payloads_cross_chunk_boundaries() {
        let mut data = Vec::new();
        for i in 0u32..8192 {
            data.extend_from_slice(&Sha256::digest(i.to_le_bytes()));
        }
        assert_eq!(decode(&data, &data, Codec::Store).unwrap(), data);
        let encoded = compress(&data);
        assert!(encoded.len() > CHUNK);
        assert_eq!(decode(&encoded, &data, Codec::Zstandard).unwrap(), data);
        let repeated = vec![42; CHUNK * 4 + 3];
        assert_eq!(
            decode(&compress(&repeated), &repeated, Codec::Zstandard).unwrap(),
            repeated
        );
    }

    fn check_explicit_unknown_size(descriptor: u8) {
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, descriptor];
        if descriptor & 0x20 == 0 {
            frame.push(0); // Smallest window descriptor.
        }
        frame.extend_from_slice(&u64::MAX.to_le_bytes());
        frame.extend_from_slice(&[9, 0, 0, b'a']); // Final raw block.
        let error = decode(&frame, b"a", Codec::Zstandard).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Malformed);
        assert_eq!(error.operation(), "check Zstandard frame size");
    }

    #[test]
    fn reject_explicit_unknown_size_with_window_descriptor() {
        check_explicit_unknown_size(0xc0);
    }

    #[test]
    fn reject_explicit_unknown_size_before_single_segment_decoding() {
        check_explicit_unknown_size(0xe0);
    }

    #[test]
    fn reject_noncanonical_frames_and_excess_output() {
        let frame = compress(b"abc");
        let mut dictionary = frame.clone();
        dictionary[4] |= 1;
        dictionary.insert(5, 0);
        let mut trailing = frame.clone();
        trailing.push(0);
        for bytes in [
            dictionary,
            trailing,
            frame.repeat(2),
            frame[..frame.len() - 1].to_vec(),
            vec![0x50, 0x2a, 0x4d, 0x18, 0, 0, 0, 0],
        ] {
            assert_eq!(
                decode(&bytes, b"abc", Codec::Zstandard).unwrap_err().kind(),
                ErrorKind::Malformed
            );
        }
        assert_eq!(
            decode(&frame, b"ab", Codec::Zstandard).unwrap_err().kind(),
            ErrorKind::Malformed
        );
        // Raw block with no content size and an 8 MiB window.
        let no_size = [
            0x28, 0xb5, 0x2f, 0xfd, 0, 0x68, 0x19, 0, 0, b'a', b'b', b'c',
        ];
        assert_eq!(
            decode(&no_size, b"ab", Codec::Zstandard)
                .unwrap_err()
                .kind(),
            ErrorKind::Malformed
        );
    }
}
