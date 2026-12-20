# Rust libraries

| Crate | Purpose |
| --- | --- |
| [gaga-core](../crates/gaga-core/src/lib.rs) | Format API. Write archives, browse detached indexes, stream individual files and verify a complete archive. |
| [gaga-app](../crates/gaga-app/src/lib.rs) | Application API. Pack, list, verify and extract directories, run resumable jobs, and read over HTTP(S) and S3. |

The crates are not on crates.io yet. Build them from this repository with
Rust 1.94.1+ and a C toolchain. In `gaga-app`, HTTP and S3 are optional
features named `http` and `s3`.

## Writing an archive in Rust

Run the [writer example](../crates/gaga-core/examples/write.rs) with
`cargo run -p gaga-core --example write`. The archive destination only
needs `std::io::Write`. Supply a byte slice or a `Read` stream for each file.

```rust
use gaga_core::{Codec, EntryMetadata, Writer};

fn archive_note() -> gaga_core::Result<(Vec<u8>, Vec<u8>)> {
    let mut archive = Vec::new();
    let mut index = Vec::new();
    let mut writer = Writer::new(&mut archive, Default::default())?;
    let metadata = EntryMetadata::default();
    writer.add_directory("notes", metadata)?;
    writer.add_file("notes/a.txt", metadata, Codec::Store, &b"abc"[..])?;
    writer.finish_with_index(&mut index)?;
    Ok((archive, index))
}
```

Add every parent directory explicitly. Sort complete paths by UTF-8 bytes,
including separators. For instance, `p`, `p-`, `p/x` is the correct order.
Select `Codec::Store` or `Codec::Zstandard` per file. Empty files always use
Store. The writer generates a new UUIDv4 by default.

`Writer::new` buffers the index in memory. For large indexes, pass two empty,
private, seekable scratch files to `Writer::with_spools`. A checkpoint closes
the current page and flushes buffers. The caller handles durable storage.
Call `finish()` for the archive alone or `finish_with_index()` for a pair.
Publish complete outputs only after finalization succeeds, with the archive
first. Discard incomplete outputs unless you keep a verified checkpoint.
`Writer::with_payload_prefix` rebuilds the index using the original header
and ordered entries for a complete payload prefix. The caller verifies the
bytes and positions the sink at the end of that prefix. For local jobs,
[`PackJobs`](cli.md#resume-local-packing) handles these steps.

## Reading an archive in Rust

Run the [in-memory example](../crates/gaga-core/examples/read.rs) with
`cargo run -p gaga-core --example read`. A caller with a file handle can use
the same API through `FileSource`.

```rust
use gaga_core::{FileSource, Reader, ReadOptions};
use std::fs::File;

fn read_photo(file: File) -> gaga_core::Result<Vec<u8>> {
    let source = FileSource::new(file)?;
    let options = ReadOptions { max_output_bytes: 64 << 20, ..Default::default() };
    let reader = Reader::open(&source, options)?;
    let mut photo = Vec::new();
    reader.read_to("2024/birthday.jpg", &mut photo)?;
    Ok(photo)
}
```

Use `Reader::open_index` to browse a detached index with `entries("")` or
`lookup(path)`. Use `Reader::open_pair` when both objects are available.
Keep sources immutable for the reader's lifetime. For large files, stream
to a temporary destination and publish it only after `read_to` succeeds.
A checksum failure can occur after the last byte has been written.

## Work with directories

Call `gaga_app::pack`, `index`, `list`, `verify` and `extract`. Pass an `OperationContext` for progress and cancellation. The
[local API test](../crates/gaga-app/tests/local.rs) demonstrates the same
round trip without a CLI process.

For paths and globs, reuse [`Selection::new`](../crates/gaga-app/src/selection.rs)
with `selection.list(...)` and `selection.extract(...)`. Use
`Selection::literal` for names returned by a catalog or UI. The original
single-path `list` and `extract` functions retain literal semantics.

## Resumable jobs

Local packing, direct S3 packing and uploads share the same
[job states](cli.md#resumable-job-states).

For local archives, use [`gaga_app::PackJobs`](../crates/gaga-app/src/pack/jobs.rs)
with `create_pack`, `list`, `status`, `pause`, `resume` and `cancel`.
`OperationContext` reports cumulative progress. Cancelling its token stops
the worker and keeps the job available for resume.

To pack directly to S3, call [`UploadJobs::create_pack`](../crates/gaga-app/src/s3/jobs.rs)
with `PackOptions::s3`, transfer settings and profile or region hints.
Leave `TransferOptions::work_dir` unset. Use `UploadJobs::resume` with a
freshly configured client. Both direct jobs and existing archive uploads
share the same status and cancellation methods.

`UploadJobs` also has `create_upload` for existing archives, `list`, `status`,
`pause`, `resume` and `cancel`. Supply an S3 client on each run and use `OperationContext` for progress.
See the [step 08 acceptance tests](../plan/08-resumability.md#acceptance).

## HTTP in Rust

Enable the `http` feature of `gaga-app`. Pass an
[`HttpSource`](../crates/gaga-app/src/http.rs) directly to `gaga_core::Reader`,
or pass it to `ArchiveOptions::http` for listing, verification or extraction.
The [HTTP tests](../crates/gaga-app/tests/http.rs) exercise both APIs.

```rust
use gaga_app::{ArchiveOptions, HttpSource, OperationContext};

fn list_remote(url: &str) -> gaga_app::Result<()> {
    let archive = ArchiveOptions::http(HttpSource::open(url)?, None);
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    gaga_app::list(&archive, None, &mut ctx, |entry| {
        println!("{}", entry.path);
        Ok(())
    })?;
    Ok(())
}
```

Clone the source to reuse its in-memory metadata cache across operations
in one process. Each payload has its own response stream. A warm lookup
can fetch just the requested file. Cache hits describe the pinned version
and do not poll the server for changes. `HttpSource::open_with` accepts
`HttpOptions` for suffix length, retries and timeouts. By default a transient
failure before a response gets one retry, with 30-second connection,
response-header and individual I/O timeouts. A truncated body fails the
operation. A failed file never appears at its final extraction path.

## S3 in Rust

Enable the `s3` feature of `gaga-app`. The blocking
[`S3Client`](../crates/gaga-app/src/s3/mod.rs) accepts per-client options,
a refreshable credential provider, a shared AWS SDK configuration or a
configured S3 client. Use `S3Client::from_config` to include STS identity
lookup. In an async host, run the operation on a blocking worker.

```rust
use gaga_app::{ArchiveOptions, OperationContext, s3::{AwsOptions, S3Client}};

fn browse(uri: &str) -> gaga_app::Result<()> {
    let client = S3Client::new(AwsOptions::default())?;
    let object = client.open(&uri.parse()?)?;
    let archive = ArchiveOptions::s3(object, None);
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    gaga_app::list(&archive, None, &mut ctx, |entry| {
        println!("{}", entry.path);
        Ok(())
    })?;
    Ok(())
}
```

Use `gaga_app::s3::AwsError::from_error(&error)` to distinguish authentication,
authorization, region and storage-state failures. A missing archive entry
remains `ErrorKind::NotFound`. For direct Format API use, pass the opened
`S3Source` to `gaga_core::Reader`. See the [S3 integration tests](../crates/gaga-app/tests/s3.rs).

### Upload from Rust

Both `S3Client::pack` and
`S3Client::upload` return a single-use [transfer](../crates/gaga-app/src/s3/transfer.rs).
Inspect the plan before calling `execute`. Dropping an unused transfer
discards its local workspace.

```rust
use gaga_app::{OperationContext, PackOptions, Result, s3::{S3Client, Transfer}};

fn plan_photos(client: &S3Client, ctx: &OperationContext<'_>) -> Result<Transfer> {
    let options = PackOptions::s3("./photos", "s3://my-archive/photos.gga".parse()?);
    let transfer = client.pack(&options, Default::default(), ctx)?;
    println!("Up to {} archive bytes", transfer.plan().max_archive_bytes);
    Ok(transfer)
}
```

See the [integration tests](../crates/gaga-app/tests/upload.rs) for execution,
part receipts, validation and failure handling.

### Set up a bucket

The [setup API](../crates/gaga-app/src/s3/setup.rs) exposes the operations of
`gaga init` for callers with an STS-enabled `S3Client`. Inspect with
`client.inspect_setup(&prefix, &token)`, then call
`inspection.plan(SetupAction::UseExisting)` or
`inspection.plan(SetupAction::CreateBucket)`. Planning is local. Present
`plan.location()`, `plan.action()` and `plan.required_permissions()` to the
operator. Drop the plan to cancel or call `plan.apply(&token)` once after
approval. A create plan rechecks the identity and destination before writing.

### Restore and recover

The [restore API](../crates/gaga-app/src/s3/restore.rs) exposes
`S3Client::plan_restore`, `restore` and `restore_status`. Use
`open_version` to pin a later read. [Index pairing](format-v1.md#63-matching-an-external-index)
and file verification run during extraction. A metadata check alone cannot
verify the archive contents.

To recover an index, use [`S3Client::recover_index`](../crates/gaga-app/src/s3/recovery.rs)
with a staging `S3Uri`, `RecoveryOptions` and `OperationContext`.
`RecoveryReport::already_published` records whether the command found and
verified a previously published index.
