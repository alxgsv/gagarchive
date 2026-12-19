# 09. Restore one file from a cold archive

**Depends on** [06](06-aws-access.md) and [08](08-resumability.md).
**Outcome.** A user can find a path offline, request one archive restore,
close the application, and extract the file in a later session.

## Work

- [ ] Expose a read-only restore plan in `gaga-app` for paths resolved from
  a local or S3 Standard index. Return the requested file sizes separately
  from the total bytes to restore. Explain that [S3 Glacier
  Deep Archive restores the object](https://docs.aws.amazon.com/AmazonS3/latest/userguide/archival-storage.html)
  before any payload range becomes available.
- [ ] Implement explicit restore and status operations over the shared job
  API. Accept tier and temporary copy duration. Return availability and
  expiration. Map these calls to `gaga restore` and `gaga status`.
  Listing, searching, and previewing metadata never trigger a paid restore.
- [ ] Use object metadata to distinguish online, cold, restoring, restored,
  expired, and unavailable states. Reconcile before submitting a request.
  Coalesce selections for the same bucket, key, and version.
- [ ] Save pending requests across restarts. Refresh status after signing
  back in. Once available, verify the pair, fetch only required ranges, and
  publish verified output through the Application API's extraction operation.
  Offer an explicit full-object recovery path if the external index is lost.

## Acceptance

Simulate a restore lasting longer than the login session. Restart the
process, renew access, and recover the selected file. Two requests for
files in one version result in one restoration. An expired copy, an
unavailable index, and a replaced archive are reported distinctly.
Verify the index remains browsable offline throughout. A headless caller
can inspect the plan without triggering restoration and track an explicitly
requested restore without parsing terminal output.
