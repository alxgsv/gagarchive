# 08. Resume interrupted local and S3 jobs

**Depends on** [04](04-local-cli.md) and [07](07-direct-s3.md).
**Outcome.** After a network outage, reboot, or expired session, a user can
continue the same job without retransmitting confirmed, matching parts.

```sh
gaga jobs
gaga pause <job-id>
gaga resume <job-id>
gaga cancel <job-id>
```

## First increment — existing local archives to S3

The experimental [job API](../crates/gaga-app/src/s3/jobs.rs) and
[CLI](../docs/s3.md#resume-an-existing-archive-upload) support
`gaga upload --resumable`.

- [x] Create a durable job after verifying the local archive. Save its
  identity, expected output, profile reference, embedded index and part size.
- [x] Persist upload IDs and ordered receipts in SQLite. Keep one synced
  pending part and commit its receipt before freeing the space.
- [x] List, pause, resume or cancel by job ID. Enforce a single active
  worker and reacquire SDK credentials in a new CLI process.
- [x] Reconcile paginated part listings, replay lost acknowledgments and
  check object identity, class, length and composite checksum after
  ambiguous completion. Protect uncertain completion and allow cancellation after a confirmed foreign conflict.
- [x] Exercise [library failures](../crates/gaga-app/tests/upload.rs) and
  [process termination](../crates/gaga-cli/tests/upload.rs) against the
  loopback endpoint, including a killed worker and an expired upload ID.

## Second increment — local packing

The [local job API](../crates/gaga-app/src/pack/jobs.rs) and
[CLI](../docs/cli.md#resume-local-packing) support `gaga pack --resumable`
with a local output path, including builds without AWS support.

- [x] Freeze the inventory and keep the archive UUID, encoder settings,
  completed entries, payload boundaries and durable output digest in SQLite.
- [x] Verify the saved prefix, discard uncommitted output, rebuild index
  pages from complete entries and compare replayed Store or Zstandard
  bytes within an interrupted file.
- [x] Verify the complete archive and optional index before publication.
  Retry a missing sidecar without replacing either destination.
- [x] Exercise [interruption and corruption](../crates/gaga-app/tests/pack_jobs.rs)
  and [restart in a fresh process](../crates/gaga-cli/tests/pack_jobs.rs).

## Third increment — direct packing to S3

The [direct worker](../crates/gaga-app/src/s3/jobs/worker/direct.rs) and
[CLI](../docs/s3.md#resume-direct-packing-to-s3) support
`gaga pack --resumable -o s3://bucket/key.gga`.

- [x] Share frozen inventory traversal and index rebuilding between local
  and remote packing. Keep the v1 archive and index format unchanged.
- [x] Journal completed entries, incomplete part checksums, interrupted
  entry or index prefixes, and multipart receipts independently. Keep a
  single part on disk. Stop if a confirmed remote part is lost or changed.
- [x] Exercise Store and Zstandard replay, interruption inside the embedded
  index, source changes, damaged local data and a failed journal transaction
  in [the Application API tests](../crates/gaga-app/tests/upload.rs).
- [x] Kill a worker after the loopback endpoint accepts a part. Restart
  with a different test signing key and verify the published pair in
  [the CLI tests](../crates/gaga-cli/tests/upload.rs).

## Fourth increment — index recovery without a local journal

The [recovery API](../crates/gaga-app/src/s3/recovery.rs) and
[CLI](../docs/s3.md#recover-an-index-without-a-local-journal) repair a
missing sibling after archive completion from a trusted staging URI.

- [x] Pin the staging object, validate the detached index and match archive
  metadata without reading or restoring the archive. New stages include
  the archive composite checksum. Older stages use the available checks.
- [x] Publish only a missing sibling and verify any existing sibling before
  removing the stage. Preserve the stage on conflicts and verification
  failures. Retry safely after an uncertain publication response.
- [x] Test lost local state, changed archives, mismatched job metadata,
  corrupted indexes, multipart indexes, retries and versioned staging
  objects using the loopback endpoint and a fresh CLI process.

## Fifth increment — job controls and failure recovery

- [x] Exercise real filesystem exhaustion during local and direct S3
  packing with [opt-in macOS tests](../CONTRIBUTING.md#local-workflow-tests).
  Check durable checkpoints and reuse of confirmed parts after freeing space.
- [x] Exercise expired sessions, a rotating container role and bounded
  part retries with the AWS SDK and [loopback fixtures](../tests/support/upload.rs).
  Resume in a fresh CLI process without static credentials or a home directory.
- [x] Persist cancellation before aborting uploads or removing local files.
  Retry interrupted cleanup with `cancel` and reject `resume` while cancelling.
  Keep earlier local journals with incomplete cancellation recoverable.

## Application API

- [x] Expose job creation, listing, status, progress subscription, pause,
  resume, and cancellation from `gaga-app`. Use durable job IDs so another
  process can reopen a job after the originating client exits.
- [x] Define [job states and repeated requests](../docs/cli.md#resumable-job-states)
  for both backends in the [job API](../crates/gaga-app/src/job.rs).
  Distinguish dropping a listener, pausing work, and discarding a job.
  Expose a stable error for an operation that cannot be resumed.
  Keep replay logic and journal storage outside `gaga-core`.
- [x] Have the CLI map Ctrl+C to pause for resumable jobs. Keep explicit
  cancellation separate. Headless callers invoke the same methods directly.

## Persist progress

- [x] Give each job a private working directory and a single-writer lock.
  Use a versioned SQLite journal separate from the rebuildable search
  catalog. Store the input inventory, UUID, output identity, profile
  reference, encoder settings, multipart upload ID, part receipts, and
  paths to durable spool files. Exclude credentials.
- [x] Track the writer position and upload receipts independently. Record
  verified file boundaries, emitted prefix checksums, archive byte positions
  and the contiguous confirmed output range. Rebuild index spools on
  restart from complete entries. The current uploader sends one part at
  a time and a file can span multiple parts.
- [x] Flush spool bytes before committing a checkpoint that references them.
  Keep the exact bytes of unacknowledged parts. Commit receipts before
  releasing part files. Apply backpressure when the spool budget is full.
  On local restart verify and truncate the incomplete output and rebuild
  the index at the checkpoint. Never append to an already published archive.

## Recover safely

- [x] Use bounded SDK retries with backoff for transient part failures.
  Reload credentials on resume and confirm the destination identity.
  Reconcile all pages of [ListParts](https://docs.aws.amazon.com/AmazonS3/latest/API/API_ListParts.html)
  against the journal. Retain matching receipts. If an acknowledgment was
  lost, resend the exact buffered part with its original number and persist
  the returned ETag. Use the journal for completion, as recommended in the
  [multipart guide](https://docs.aws.amazon.com/AmazonS3/latest/userguide/mpuoverview.html).
- [x] Freeze the initial file list. Ignore later additions. Preserve completed
  files already represented by durable data. Pause on missing or changed
  pending inputs. For an interrupted file, re-read and verify the prefix
  needed to rebuild hashing and compression state. For Zstandard, replay
  from the file boundary with the recorded encoder and verify emitted bytes
  against prior checksums. Stop on divergence. Never join two revisions.
- [x] Persist distinct phases for writing, staging the index, completing the
  archive, publishing the index, and cleanup. On an ambiguous completion
  response check object identity, size, and available checksums before
  retrying. Recover a missing final index from staging, including after loss
  of the local journal. Check collisions before publishing.
- [x] Distinguish cancellation, missing upload IDs, expired credentials, and
  unavailable inputs. If lifecycle cleanup removed the upload, explain why
  a new upload is required. Explicit cancellation aborts unfinished uploads
  and cleans up owned temporary data. Preserve published objects and the
  only recoverable external index.

## Acceptance

Inject each failure through the public Application API. Reopen paused jobs
from a fresh process using only the job ID and configured workspace. Compare
the restored tree with the original fixture and validate the archive and index.

| Interruption | Required result |
| --- | --- |
| Network drop during a part | Retry that part without restarting the archive |
| Process death after S3 accepts a part, before receipt commit | Reconcile uncertainty without skipping or duplicating data |
| Reboot in a large Store file or Zstandard frame | Rebuild state and reuse matching confirmed output |
| Source mutation during downtime | Stop before mixing file versions |
| Disk full or truncated local spool | Roll back safely or report what cannot be recovered |
| Session expires or machine role rotates | Reacquire access without persisting credentials |
| Completion response lost or final index write interrupted | Reconcile the archive and publish only the missing index |
| Two workers resume one job | Only one worker proceeds |
| Explicit cancel or remote lifecycle cleanup | No false success, no deletion of a completed archive |

Verify bounded disk use, bytes reread locally, and bytes retransmitted
separately. Resume state belongs to the implementation. The v1 format stays
unchanged.
