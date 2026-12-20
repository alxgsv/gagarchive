# 07. Stream an archive directly into S3

**Depends on** [03](03-writer.md) and [06](06-aws-access.md). **Outcome.**
A user with 50 GiB free can pack a 2 TiB folder of ordinary photos without
first creating a 2 TiB local archive.

```sh
gaga pack ./photos -o s3://my-archive/backups/photos.gga
gaga upload ./photos.gga s3://my-archive/backups/
```

## Work

- [x] Extend the Application API's `pack` operation with an S3 destination
  and expose `upload` for existing archives. Return a transfer handle with
  structured progress and completion. Both CLI commands use these operations.
- [x] Route direct packing and upload of an existing archive through the
  same bounded multipart sink. Estimate an upper bound for encoded bytes,
  including compression overhead and the complete index. Choose part size
  before starting. Check [S3 limits](https://docs.aws.amazon.com/AmazonS3/latest/userguide/qfacts.html)
  and available scratch space. At 256 MiB per part, exactly 2 TiB of
  **output** needs 8,192 parts. Source size and output size can differ.
- [x] Set the archive storage class explicitly, defaulting to `DEEP_ARCHIVE`
  for this workflow. Set the archive UUID at multipart initiation. Omit the
  optional whole-index hash if unknown then. Keep the external index in
  `STANDARD`. Expose both destinations and the transfer estimate through
  a read-only planning call before writing.
- [x] Cap queued parts, concurrent uploads, and disk usage. Use replayable
  part bodies and checksums. Record part number, byte interval, checksum,
  and returned ETag. Multipart boundaries may split any format structure.
- [x] Persist the finished index locally and stage a private Standard copy
  under a unique job key outside normal `.ggi` discovery **before** completing
  the archive. Retain enough metadata to recover the final index key and
  UUID without the original computer. Support large indexes too.
- [x] Complete the archive using the ordered receipts. Confirm its identity
  and length, publish the final sibling index, verify its size and digest,
  and remove staging data. Use [conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html)
  to avoid replacing either destination. Treat a conflict as an explicit
  outcome. Never assume the two publications are atomic.

## Acceptance

- A Rust application calls both operations against a local S3 test double
  without launching `gaga`. The double reconstructs the byte stream. The
  reader validates the archive and checks that the external index matches
  its suffix, even for parts splitting a frame.
  Check tiny archives, the short final part, and the part limit.
- A simulated 2 TiB transfer reports the actual peak queue and spool usage.
  A small opt-in cloud test confirms storage classes and collision handling.
- A failure after archive completion leaves a discoverable staged index and
  an incomplete job. [08](08-resumability.md) makes that state recoverable
  before this workflow is considered ready for personal archives.

## Implementation and checks

The [transfer API](../crates/gaga-app/src/s3/transfer.rs) supports both
operations. The [multipart writer](../crates/gaga-app/src/s3/multipart.rs)
sends one part at a time. The 2 TiB simulation drives the same part sizing
and buffering counters without writing 2 TiB of data. It reports 8,192
parts, one queued or in flight and 256 MiB peak part space. Index files
and the SQLite inventory consume additional disk space.

The [library](../crates/gaga-app/tests/upload.rs) and
[CLI](../crates/gaga-cli/tests/upload.rs) use a loopback S3 endpoint.
An opt-in [cloud test](../CONTRIBUTING.md#s3-workflow-tests) remains
unverified against real AWS. See the [usage and limitations](../docs/s3.md#storing-archives-in-amazon-s3).
