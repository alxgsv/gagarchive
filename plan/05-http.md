# 05. Read remote archives over HTTP

**Depends on** [02](02-reader.md) for the adapter and [04](04-local-cli.md)
for Application API integration. **Outcome.** A user can list a remote
index and retrieve a known file without a full archive download.

## Work

- [x] Implement the Format API byte source in an optional HTTP(S) adapter.
  Accept an explicit remote source and optional index URL in `gaga-app`.
  Let library users pass the adapter directly to the format reader.
- [x] Pin reads to a stable version or strong validator. Request the identity
  representation and validate status, range, length, and body size as in
  [Appendix B](../docs/format-v1.md#appendix-b-reading-the-example-over-http).
- [x] Start with a bounded suffix read. Reuse any root bytes already present.
  Cache the verified root and accessed pages by object identity and version.
  Invalidate them on a version change.
- [x] Bound retries and timeouts. Cancel a whole-object response to a range
  request before consuming the body. Redact signed URLs from diagnostics.
- [x] Isolate range planning and cache invalidation for reuse by the S3
  adapter. Keep transport failures distinct from a missing archive entry.
- [ ] Connect the S3 adapter to the shared range planner in
  [step 06](06-aws-access.md).

## Acceptance

Drive the public API against a local HTTP test server that records requests.
Run the same lookup through the CLI and compare results. Check the Appendix B
intervals, a root larger than the initial suffix, a truncated response,
a server ignoring ranges, and an object changing between two reads.
With a cached verified location and a pinned version, opening one nonempty
file needs only its payload range. Confirm this from the request trace.

## Implementation and checks

The optional [HTTP source](../crates/gaga-app/src/http.rs) pins a strong
ETag. The [range planner](../crates/gaga-app/src/remote.rs) holds the
suffix, header, up to 64 MiB of root data and up to 8 MiB of pages per
open object. The reader validates metadata on every use. A changed
validator or total length invalidates all clones. A new open starts with
a fresh cache. Each payload stream belongs to a single read.

The [API tests](../crates/gaga-app/tests/http.rs) record the following
ranges for Appendix B. The [CLI tests](../crates/gaga-cli/tests/http.rs)
compare the cold request trace and output bytes against the library.

| Case | Ranges in order |
| --- | --- |
| First extraction | `-64`, `0-31`, `116-236`, `35-115`, `32-34` |
| Same pinned source with metadata cached | `32-34` |
| Lookup with a 100-byte suffix | `-100`, `0-31`, `116-200`, `35-115` |
| Detached index listing | `-64`, `81-201`, `0-80` |
