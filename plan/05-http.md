# 05. Read remote archives over HTTP

**Depends on** [02](02-reader.md) for the adapter and [04](04-local-cli.md)
for Application API integration. **Outcome.** A user can list a remote
index and retrieve a known file without a full archive download.

## Work

- [ ] Implement the Format API byte source in an optional HTTP(S) adapter.
  Accept an explicit remote source and optional index URL in `gaga-app`.
  Let library users pass the adapter directly to the format reader.
- [ ] Pin reads to a stable version or strong validator. Request the identity
  representation and validate status, range, length, and body size as in
  [Appendix B](../docs/format-v1.md#appendix-b-reading-the-example-over-http).
- [ ] Start with a bounded suffix read. Reuse any root bytes already present.
  Cache the verified root and accessed pages by object identity and version.
  Invalidate them on a version change.
- [ ] Bound retries and timeouts. Cancel a whole-object response to a range
  request before consuming the body. Redact signed URLs from diagnostics.
- [ ] Share range planning and cache invalidation with the S3 adapter.
  Keep transport failures distinct from a missing archive entry.

## Acceptance

Drive the public API against a local HTTP test server that records requests.
Run the same lookup through the CLI and compare results. Check the Appendix B
intervals, a root larger than the initial suffix, a truncated response,
a server ignoring ranges, and an object changing between two reads.
With a cached verified location and a pinned version, opening one nonempty
file needs only its payload range. Confirm this from the request trace.
