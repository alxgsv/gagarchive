# 13. Bind both public APIs for Python

**Outcome.** A Python service can write an archive from generated data or
run a resumable directory upload without launching `gaga`.

**Delivery.** Follow the [post-release sequence](01-workspace.md#after-the-first-release).
Keep cross-archive search optional for consumers of the bindings.

## Format API

**Depends on** [02](02-reader.md) and [03](03-writer.md).

- [ ] Use PyO3 and maturin to bind `gaga-core`. Expose context-managed
  archive and index handles, exact lookup, batched entry iteration, streamed
  reads, sequential writing, and verification. Support bytes and suitable
  file-like objects. Document resource ownership and finalization.
- [ ] Preserve 64-bit values, unknown metadata, and original path spelling.
  Map errors to Python exceptions, including failures at end of stream.
  Provide an example that builds an archive from ordered in-memory entries.
- [ ] Release the GIL during native work that does not access Python objects.
  Batch data and notifications across the language boundary. Document when
  input streams require Python callbacks or copies.

## Application API

**Depends on** [04](04-local-cli.md) for local operations. Add optional
features as [S3](07-direct-s3.md), [jobs](08-resumability.md),
[restore](09-restore.md), and [catalogs](10-catalog.md) become available.

- [ ] Share literal and glob selections between listing and extraction.
  Expose restore planning, explicit submission and status by S3 archive
  and version independently of selected paths and local jobs.

- [ ] Bind `gaga-app` for directory packing, index generation, listing,
  safe extraction, and verification.
  Pass the whole request to Rust so a directory upload needs no Python loop
  over its files. Allow local use without AWS tooling or credentials.
- [ ] Expose optional cloud operations, source search, and job handles.
  Support progress, pause, cancellation, and resume by ID. Keep authentication
  per client and surface expired sessions as actionable exceptions.

## Acceptance

Install a built wheel into a clean environment without the CLI. Run the
[shared vectors](../tests/vectors/manifest.json). Also test short reads
and checksum failures using file-like sources. Cross-read archives with
the Rust library. With cloud features enabled, interrupt a simulated upload
from Python and resume it from a new Python process. Compare the resulting
archive with the original tree and measure overhead against the Rust API.
