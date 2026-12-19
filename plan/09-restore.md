# 09. Restore an S3 archive and select files

**Depends on** [04](04-local-cli.md), [05](05-http.md) and
[06](06-aws-access.md). **Outcome.** A user can preview files offline,
restore an entire archive, then extract selected entries in a new session
or on another machine. S3 tracks the temporary copy. No local job is needed.

## Archive availability

- [x] Expose [restore planning, submission and status](../crates/gaga-app/src/s3/restore.rs)
  through `S3Client`. Accept a `.gga` URI and an optional object version.
  Keep file paths, indexes and the job store out of the restore request.
- [x] Use [HeadObject](https://docs.aws.amazon.com/AmazonS3/latest/API/API_HeadObject.html)
  for `gaga status` and `gaga restore --dry-run`. Report storage class,
  archive size, version, availability and expiration. Distinguish online,
  cold, restoring, restored and explicitly expired copies. An absent
  restore header on a cold storage class gives no history. Return errors
  on inaccessible objects, version mismatches or invalid restore metadata.
- [x] Only an explicit `gaga restore` may initiate a billable
  [RestoreObject](https://docs.aws.amazon.com/AmazonS3/latest/API/API_RestoreObject.html).
  Check current state before submission, pin the available version,
  support Bulk and Standard retrieval and a positive temporary copy duration.
  Skip available and pending copies. Treat a concurrent restore in progress
  as pending and avoid automatically retrying an ambiguous submission.
- [x] Allow later status checks and range reads with `--version-id`.
  Read the embedded index when the external copy is missing. Match a
  supplied index against the archive before extraction.

## File selection

- [x] Share [selection](../crates/gaga-app/src/selection.rs) between
  `ls` and `extract` for local, HTTP and S3 sources. Accept multiple paths
  and globs by default. Support `*`, `**`, `?`, character classes, ranges,
  negation, escapes and `--literal`. Preserve Unicode spelling and case.
- [x] Use direct lookups for exact files. Select a named directory with
  its subtree. Stream glob matches in index order, deduplicate overlaps
  and keep a single extraction budget. Preserve relative paths, create
  required parents safely and verify each file before publication.

## Acceptance

[Library tests](../crates/gaga-app/tests/s3.rs) and
[CLI tests](../crates/gaga-cli/tests/s3.rs) use loopback S3. Preview and
status use only HEAD. A second restore during the same pending request
sends no additional POST. Simulate expiry of the login session, switch
credentials, check status from a new workspace and extract the pinned
version without a sidecar. Test lost responses, access errors and a race.

Compare [selection results](../crates/gaga-app/tests/selection.rs) with
[offline CLI previews](../crates/gaga-cli/tests/local.rs). Check Unicode,
overlap, literal metacharacters, unmatched paths, resource limits and
symlink safety. Verify [HTTP reads](../crates/gaga-app/tests/http.rs)
skip unselected payloads. Keep live paid operations outside automated tests.
