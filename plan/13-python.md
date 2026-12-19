# 13. Bind both public APIs for Python

**Outcome.** A Python service can write an archive from generated data or
run a resumable directory upload without launching `gaga`.

**Delivery.** Follow the [post-release sequence](01-workspace.md#after-the-first-release).
Keep cross-archive search optional for consumers of the bindings.

**Status.** The [package](../python/README.md) builds from source and covers
both APIs except source search, which waits for [10](10-catalog.md).
Published wheels for each platform belong to the release checks in
[15](15-release.md). Creating buckets stays with `gaga init`.

**Packages.** `gagarchive` covers the format, directories, local jobs and
HTTP. S3 support is a second package, installed as `gagarchive[s3]`, so that
users of the format do not download the AWS SDK. Release both together with
the same version. The second one holds a complete native module, because two
native modules cannot share Python types.

## Format API

**Depends on** [02](02-reader.md) and [03](03-writer.md).

- [x] Use PyO3 and maturin to bind `gaga-core`. Expose context-managed
  archive and index handles, exact lookup, batched entry iteration, streamed
  reads, sequential writing, and verification. Support bytes and suitable
  file-like objects. Document resource ownership and finalization.
- [x] Preserve 64-bit values, unknown metadata, and original path spelling.
  Map errors to Python exceptions, including failures at end of stream.
  Provide an example that builds an archive from ordered in-memory entries.
- [x] Release the GIL during native work that does not access Python objects.
  Batch data and notifications across the language boundary. Document when
  input streams require Python callbacks or copies.

## Application API

**Depends on** [04](04-local-cli.md) for local operations. Add optional
features as [S3](07-direct-s3.md), [jobs](08-resumability.md),
[restore](09-restore.md), and [catalogs](10-catalog.md) become available.

- [x] Share literal and glob selections between listing and extraction.
  Expose restore planning, explicit submission and status by S3 archive
  and version independently of selected paths and local jobs.

- [x] Bind `gaga-app` for directory packing, index generation, listing,
  safe extraction, and verification.
  Pass the whole request to Rust so a directory upload needs no Python loop
  over its files. Allow local use without AWS tooling or credentials.
- [x] Expose optional cloud operations and job handles.
  Support progress, pause, cancellation, and resume by ID. Keep authentication
  per client and surface expired sessions as actionable exceptions.
- [ ] Expose source search once `gaga-app` has the [catalog](10-catalog.md).

## Acceptance

Install a built wheel into a clean environment without the CLI. Run the
[shared vectors](../tests/vectors/manifest.json). Also test short reads
and checksum failures using file-like sources. Cross-read archives with
the Rust library. With cloud features enabled, interrupt a simulated upload
from Python and resume it from a new Python process. Compare the resulting
archive with the original tree and measure overhead against the Rust API.

The [tests](../python/tests/) cover these checks on a built wheel and pass on
macOS and Linux, both on arm64. The upload test kills the first process after
S3 stores a part whose confirmation it never received. The second process
reuses the confirmed part and sends the other one again. Cloud tests use
loopback fixtures, never AWS.

## Overhead

Local release builds on an Apple M3 Pro with 18 GiB of RAM, macOS 27.3 and
Python 3.15. The [benchmark](../python/tests/bench.py) alternates between the
Rust API and the installed wheel on the same files. The table shows medians
of seven runs after one warm-up run, with input in the file cache. Rust times
exclude starting the process.

| Workload | Rust (ms) | Python (ms) | Ratio |
| --- | ---: | ---: | ---: |
| Write 100,000 files of 1 KiB, one call per file | 436 | 480 | 1.10 |
| List 100,000 entries and read their sizes | 22.9 | 30.2 | 1.32 |
| Look up and read 2,000 of those files | 375 | 383 | 1.02 |
| Stream a 1 GiB file from a path | 2,342 | 2,385 | 1.02 |
| Stream a 1 GiB file from a Python file object | 2,349 | 2,418 | 1.03 |
| Verify a 1 GiB archive | 2,334 | 2,354 | 1.01 |
| Pack a directory of 10,000 files of 16 KiB | 1,272 | 1,242 | 0.98 |

All large data uses Store, so hashing dominates. For the file object row
the Rust side reads the same file directly. Peak RSS of a separate Python
process grew from 17.5 MB after imports to 23.4 MB while streaming the
1 GiB file and to 18.7 MB while writing one from a file object. The process
maximum came from `getrusage`.

## Package size

Release builds use fat LTO, one codegen unit and no local symbols. These are
macOS arm64 wheels. `gagarchive[s3]` installs both.

| Wheel | Download (MB) | Native library (MB) |
| --- | ---: | ---: |
| `gagarchive` | 3.6 | 6.9 |
| `gagarchive-s3` | 7.3 | 14.6 |
| `gagarchive` built without HTTP | 2.0 | 4.1 |
