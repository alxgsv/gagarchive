use super::{Cancel, add_size, check_cancel, io_error};
use crate::payload::CHUNK;
use crate::{Codec, Entry, Error, ErrorKind, Result};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use zstd_safe::{CCtx, CParameter, InBuffer, OutBuffer};

fn encode_error(code: usize) -> Error {
    let kind = if code.wrapping_neg()
        == zstd_safe::zstd_sys::ZSTD_ErrorCode::ZSTD_error_memory_allocation as usize
    {
        ErrorKind::ResourceLimit
    } else {
        ErrorKind::Unavailable
    };
    Error::new(kind, zstd_safe::get_error_name(code))
}

fn encoder(level: i32) -> Result<CCtx<'static>> {
    let mut ctx = CCtx::try_create()
        .ok_or_else(|| Error::new(ErrorKind::ResourceLimit, "allocate Zstandard encoder"))?;
    ctx.set_parameter(CParameter::CompressionLevel(level))
        .map_err(encode_error)?;
    // Streaming defaults through level 19 already fit v1. WindowLog is
    // an override and would enlarge the window at lower levels.
    if level > 19 {
        ctx.set_parameter(CParameter::WindowLog(23))
            .map_err(encode_error)?;
    }
    Ok(ctx)
}

/// Encode a single independent frame. Delay initialization until we know
/// whether the file has data. Empty files must never emit a frame.
pub(super) fn file(
    source: &mut dyn Read,
    sink: &mut impl Write,
    entry: &mut Entry,
    level: i32,
    cached: &mut Option<CCtx<'static>>,
    cancel: &Cancel,
) -> Result<()> {
    let mut digest = Sha256::new();
    let mut raw = vec![0; CHUNK];
    let mut encoded = Vec::new();
    let mut context = None;
    let mut offset = entry.data_offset;
    let mut emit = |bytes: &[u8]| -> Result<()> {
        check_cancel(cancel)?;
        offset = add_size(offset, bytes.len() as u64)?;
        sink.write_all(bytes)
            .map_err(io_error("write file payload"))
    };

    loop {
        check_cancel(cancel)?;
        let size = match source.read(&mut raw) {
            Ok(0) => break,
            Ok(n) => n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(io_error("read file payload")(error)),
        };
        entry.original_size = add_size(entry.original_size, size as u64)?;
        if entry.original_size >= 1 << 61 {
            return Err(Error::new(ErrorKind::ResourceLimit, "hash original file"));
        }
        let bytes = &raw[..size];
        digest.update(bytes);
        if entry.codec == Codec::Store {
            emit(bytes)?;
            continue;
        }

        let ctx = match &mut context {
            Some(ctx) => ctx,
            None => {
                encoded.resize(CHUNK, 0);
                let ctx = match cached.take() {
                    Some(mut ctx) => {
                        ctx.reset(zstd_safe::ResetDirective::SessionOnly)
                            .map_err(encode_error)?;
                        ctx
                    }
                    None => encoder(level)?,
                };
                context.insert(ctx)
            }
        };
        let mut input = InBuffer { src: bytes, pos: 0 };
        while input.pos < size {
            let mut out = OutBuffer::around(&mut encoded[..]);
            ctx.compress_stream(&mut out, &mut input)
                .map_err(encode_error)?;
            let n = out.pos();
            emit(&encoded[..n])?;
        }
    }
    if let Some(mut ctx) = context {
        loop {
            let mut out = OutBuffer::around(&mut encoded[..]);
            let remaining = ctx.end_stream(&mut out).map_err(encode_error)?;
            let n = out.pos();
            emit(&encoded[..n])?;
            if remaining == 0 {
                break;
            }
        }
        *cached = Some(ctx);
    } else {
        entry.codec = Codec::Store;
    }
    entry.stored_size = offset - entry.data_offset;
    entry.content_digest = digest.finalize().into();
    Ok(())
}
