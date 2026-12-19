# 17. Bind both public APIs for Ruby

**Outcome.** A Ruby service can write an archive from generated data, read
single files back, or run a resumable directory upload without launching
`gaga`.

**Delivery.** Follow the [post-release sequence](01-workspace.md#after-the-first-release).
Keep cross-archive search optional for consumers of the bindings.

**Status.** The [gems](../ruby/README.md) build from source and cover both APIs
except source search, which waits for [10](10-catalog.md). Published gems for
each platform belong to the release checks in [15](15-release.md). Creating
buckets stays with `gaga init`.

**Packages.** `gagarchive` covers the format, directories, local jobs and
HTTP. S3 support is a second gem, `gagarchive-s3`, so that users of the format
do not download the AWS SDK. Release both together with the same version. The
second one holds a complete native module that replaces the first one, because
two native modules cannot share Ruby types. Exactly one of them is loaded.

**Versions.** The minimum is Ruby 3.3, the oldest version with upstream
support. A native module fits one minor version of Ruby, so a gem holds one
module for each version it supports. Gems contain compiled modules and no Rust
sources, because those would need both workspaces and libclang to build.

**Callbacks.** An exception in Ruby is a `longjmp`, which skips Rust
destructors. Therefore native code never calls Ruby code and stores no Ruby
objects. It suspends with a request, such as a read from an IO object. Ruby
code answers it and continues. Exceptions of IO objects and blocks so pass
only through Ruby frames, and the collector has nothing to mark. One small
module calls `rb_thread_call_without_gvl2`, which magnus does not wrap. It is
the only exception to the ban on unsafe code.

**Fork.** Readers of paths and strings hold no thread and work in a child
process. Everything with a thread, a connection or an unfinished output
belongs to the process that created it. A child gets `UnsupportedError`
instead of a hang and leaves the files of the parent alone. The AWS runtime
of `gaga-app` is a static variable with threads, so a child of a process that
has used S3 cannot use it.

## Format API

**Depends on** [02](02-reader.md) and [03](03-writer.md).

- [x] Use magnus and rb-sys to bind `gaga-core`. Expose readers for an
  archive, a detached index or both, exact lookup, entry iteration with
  `Enumerator` and batches, streamed reads, sequential writing, verification
  and limits. Support paths, binary strings and IO-like objects. Document
  resource ownership and finalization.
- [x] Preserve 64-bit values, unknown metadata, nanoseconds and original path
  spelling. Return contents as `ASCII-8BIT` and paths as UTF-8. Map errors to
  one class hierarchy, including failures at the end of a stream. Provide an
  example that builds an archive from ordered in-memory entries.
- [x] Release the VM lock during native work. Let Ctrl+C, `Thread#kill`,
  `Thread#raise` and `Timeout.timeout` stop it promptly, with their own
  exception and without skipping Rust destructors.
- [x] Define what happens to open handles in a forked process.

## Application API

**Depends on** [04](04-local-cli.md) for local operations. Add optional
features as [S3](07-direct-s3.md), [jobs](08-resumability.md),
[restore](09-restore.md), and [catalogs](10-catalog.md) become available.

- [x] Share literal and glob selections between listing and extraction.
  Expose restore planning, explicit submission and status by S3 archive
  and version independently of selected paths and local jobs.
- [x] Bind `gaga-app` for directory packing, index generation, listing,
  safe extraction, verification and HTTP reads. Pass the whole request to
  Rust. Allow local use without AWS tooling or credentials.
- [x] Expose optional cloud operations and job handles. Support progress,
  pause, cancellation, and resume by ID. Keep authentication per client and
  surface expired sessions as actionable exceptions.
- [ ] Expose source search once `gaga-app` has the [catalog](10-catalog.md).

## Acceptance

Install both built gems into a clean gem directory without the CLI. Run the
[shared vectors](../tests/vectors/manifest.json). Also test short reads and
checksum failures of IO objects, every way to interrupt a thread, garbage
collection under stress, and `fork`. Cross-read archives with the Rust
library. Interrupt a simulated upload from Ruby and resume it from a new Ruby
process. Compare the resulting archive with the original tree and measure
overhead against the Rust API.

The [tests](../ruby/tests/) cover these checks on installed gems and refuse to
run against the source directory. They pass on macOS on arm64 with Ruby 3.4.
Each long operation is stopped by Ctrl+C, `Thread#kill`, `Thread#raise` and
`Timeout.timeout`. Cases that could crash or hang, such as collection at every
allocation, compaction and `fork`, run in processes of their own. The upload
test kills a process after S3 has confirmed a part, resumes in another one and
compares the archive with the original tree. Cloud tests use loopback fixtures,
never AWS. The CI job for Ruby 3.3 on Linux has not run yet.

The signatures are compared with every call that the tests make. The tests of
interrupts, `fork`, digests, short reads and module loading were seen to fail
with the matching code removed.

## Overhead

Local release builds on an Apple M3 Pro with 18 GiB of RAM, macOS 27.3 and
Ruby 3.4.13. The [benchmark](../ruby/tests/bench.rb) alternates between the
Rust API and the installed gem on the same files. The table shows medians of
seven runs after one warm-up run, with input in the file cache. Rust times
exclude starting the process.

| Workload | Rust (ms) | Ruby (ms) | Ratio |
| --- | ---: | ---: | ---: |
| Write 100,000 files of 1 KiB, one call per file | 356 | 476 | 1.34 |
| List 100,000 entries and read their sizes | 21.7 | 30.1 | 1.39 |
| Look up and read 2,000 of those files | 339 | 340 | 1.00 |
| Stream a 1 GiB file from a path | 2,183 | 2,268 | 1.04 |
| Stream a 1 GiB file from a Ruby `File` | 2,211 | 2,335 | 1.06 |
| Verify a 1 GiB archive | 2,204 | 2,202 | 1.00 |
| Pack a directory of 10,000 files of 16 KiB | 1,177 | 1,162 | 0.99 |

All large data uses Store, so hashing dominates. For the `File` row the Rust
side reads the same file directly. The process used 18 MB after loading and 96
MB while streaming, the same after one file of 1 GiB as after four. Most of it
is garbage that Ruby has not collected yet. Reading the file with `File#read`
in pieces of the same size takes 83 MB.

## Package size

Release builds use fat LTO, one codegen unit and no local symbols. These are
macOS arm64 gems with the module for one version of Ruby. `gagarchive-s3` needs
both.

| Gem | Download (MB) | Native module (MB) |
| --- | ---: | ---: |
| `gagarchive` | 3.4 | 6.8 |
| `gagarchive-s3` | 6.9 | 14.4 |
