# Gagarchive

Gagarchive is a proposed archive format for storing many files in one
immutable object. If you know a file's path, you can retrieve it over HTTP
without downloading the whole archive. Each file is stored as-is or
compressed independently with Zstandard.

The [version 1 format specification](docs/format-v1.md) is a draft.
The Rust [Format API](crates/gaga-core/src/lib.rs) can write archives, browse
detached indexes, stream individual files, and verify a complete archive.
Directory traversal and CLI commands are still [planned](plan/04-local-cli.md).
See [CONTRIBUTING.md](CONTRIBUTING.md) for build instructions.

## Writing an archive in Rust

Run the [writer example](crates/gaga-core/examples/write.rs) with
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
After any failure discard incomplete outputs. Publish complete outputs only
after finalization succeeds, with the archive first.

## Reading an archive in Rust

Run the [in-memory example](crates/gaga-core/examples/read.rs) with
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

## Testing an implementation

Start with the [binary test vectors](tests/vectors/) and compare your
reader's output with the [expected results](tests/vectors/manifest.json).
[Appendix D](docs/format-v1.md#appendix-d-binary-conformance-tests) covers
valid archives, damaged inputs, and checks for mismatched archive/index pairs.

Run `python3 tests/generate_vectors.py --check` with Python 3.10 or newer
to check that the fixtures match the generator. Omit `--check` to regenerate
them. The generator uses only the Python standard library.

## Archive and index

| File | Purpose |
| --- | --- |
| `photos.gga` | Self-contained archive with file data and an embedded index. |
| `photos.ggi` | Optional copy of the index for browsing while the archive is offline. |

One index describes exactly one archive. To keep the pair together, place
both files in the same directory with the same base name. For example,
`photos.2024.gga` pairs with `photos.2024.ggi`.

To search across many archives, an application can build a local catalog
from their `.ggi` files. The catalog is optional and can be rebuilt from the
indexes at any time.

## Proposed CLI

The planned command-line tool is called `gaga`. These examples show the
intended workflow. The commands are not yet implemented.

```sh
# Create a self-contained archive.
gaga pack ./photos -o photos.gga

# Copy its embedded index to photos.ggi.
gaga index photos.gga

# Browse the external index, even with the archive offline.
gaga ls photos.ggi

# Retrieve one file from the available archive.
gaga extract photos.gga 2024/birthday.jpg
```

## Storing archives in Amazon S3

Keep the archive and index under the same prefix so you can find them
together. Choose a storage class for each object based on how soon you
need to read it.

| Example object key | Storage class | Purpose |
| --- | --- | --- |
| `archives/photos.2024.gga` | S3 Glacier Deep Archive | Long-term storage of the complete archive |
| `archives/photos.2024.ggi` | S3 Standard | Immediate access to paths, sizes, and file locations |

### Find and restore a file

1. To discover indexes recursively, paginate [ListObjectsV2](https://docs.aws.amazon.com/AmazonS3/latest/API/API_ListObjectsV2.html)
   with `Prefix=archives/` and omit `Delimiter`. Filter the returned keys
   for the `.ggi` suffix in the client.
2. Search the indexes or a local catalog to find the archive containing
   the requested path. Keep indexes and catalog backups private if file
   names or other metadata are sensitive.
3. For [S3 Glacier Deep Archive](https://docs.aws.amazon.com/AmazonS3/latest/userguide/archival-storage.html),
   request restoration of the **entire archive object** and wait for the
   temporary copy. Even a range read of the footer requires restoration.
4. [Check that the index matches the archive](docs/format-v1.md#63-matching-an-external-index).
   Then use HTTP range requests to download just the bytes needed to
   extract and verify the file.

### Optional metadata for offline matching

When uploading the `.gga` object, you can set two fields in its
[S3 object metadata](https://docs.aws.amazon.com/AmazonS3/latest/userguide/UsingMetadata.html).
They let a client check a candidate index against the recorded values via
[`HeadObject`](https://docs.aws.amazon.com/AmazonS3/latest/API/API_HeadObject.html)
while the archive is offline.

| Header | Value |
| --- | --- |
| `x-amz-meta-gagarchive-id` | Archive UUID in canonical text form |
| `x-amz-meta-gagarchive-index-sha256` | Lowercase hexadecimal SHA-256 of the entire `.ggi` file, including its magic and footer |

The footer's `root_digest` covers only the index root. Omit the whole-index
hash if the index exceeds SHA-256's input length limit. Matching metadata
helps identify a candidate archive. The reader still needs to check the
archive itself before extraction.

## Why group small files?

Object stores charge for requests as well as storage. Consider the example
from the [original README](https://github.com/alxgsv/gagarchive/blob/66fbcb0ccadc072fae806f2123fe7f48386eccb1/README.md),
first committed on December 13, 2017. At an illustrative price of $0.005 per
1,000 PUT requests, storing 1 TB of data costs the following in initial
upload requests.

| Layout | PUT requests | Request cost |
| --- | ---: | ---: |
| Individual 10 KB files | 100,000,000 | $500.00 |
| 100 MB archives with embedded indexes | 10,000 | $0.05 |
| The same archives plus one external index per archive | 20,000 | $0.10 |

This estimate uses decimal units and one PUT per object. It ignores
compression, index overhead, multipart uploads, storage, and retrieval fees.
