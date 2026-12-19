# 14. Bind both APIs for Node.js and the reader for browsers

**Outcome.** A TypeScript caller can choose low-level archive operations or
a complete native workflow. A browser can browse remote archives and read
a single file without downloading the entire object.

**Delivery.** Follow the [post-release sequence](01-workspace.md#after-the-first-release).
Keep cross-archive search optional for consumers of the bindings.

**Status.** The [packages](../typescript/README.md) build from source and cover
both APIs except source search, which waits for [10](10-catalog.md).
Prebuilt native modules for each platform belong to the release checks in
[15](15-release.md). Creating buckets stays with `gaga init`.

**Packages.** `gagarchive` covers the format, directories, local jobs and HTTP
for Node.js. S3 support is a second package, `gagarchive-s3`, with a complete
native module that replaces the first one. Both must have exactly the same
version. `gagarchive-browser` holds only the reader.

**Zstandard in browsers.** The codec of `gaga-core` builds for
`wasm32-unknown-unknown` and needs no replacement. The C compiler and archiver
must support WebAssembly, which those of Xcode do not.

## Format API

**Depends on** [02](02-reader.md) and [03](03-writer.md). Remote reads
also use the transport contract from [05](05-http.md).

- [x] Bind `gaga-core` using napi-rs for Node.js. Provide typed async
  iteration, lookup, streaming reads, sequential writing, and validation.
  Accept buffers and streams with backpressure. Propagate final digest errors.
- [x] Target the format reader through WebAssembly for browsers. Test codec
  compatibility early. Use Blob and Fetch adapters with the same lookup
  semantics as Node.js. Keep native dependencies out of the browser bundle.
- [x] Preserve 64-bit values with `bigint` or an equivalent exact type.
  Check conversions at platform boundaries. Compare UTF-8 bytes and preserve
  U+FEFF. Keep display ordering independent of lookup order.
- [x] Document CORS requirements, request cancellation, immutable URLs,
  and the handling of expired signed URLs. Do not embed AWS secrets in
  browser code.

## Application API for Node.js

**Depends on** [04](04-local-cli.md) for local operations. Add optional
features as [S3](07-direct-s3.md), [jobs](08-resumability.md),
[restore](09-restore.md), and [catalogs](10-catalog.md) become available.

- [x] Share literal and glob selections between listing and extraction.
  Expose restore planning, explicit submission and status by S3 archive
  and version independently of selected paths and local jobs.

- [x] Expose directory packing, index generation, listing, verification,
  safe extraction, upload, restoration, and resumable jobs
  through `gaga-app`. Keep traversal, compression, retries, and scheduling
  in Rust. Return typed results and errors.
- [x] Run long operations off the event loop. Batch progress notifications
  and expose explicit pause, resume, and cancel requests. Closing a listener
  must not discard a job.
- [ ] Expose source search once `gaga-app` has the [catalog](10-catalog.md).

## Acceptance

Run the [reader vectors](../tests/vectors/manifest.json) in Node.js and a
browser. Check Unicode order, the oversized index, and timestamp precision.
Verify a Node.js-produced archive in Rust. With no CLI installed, interrupt
and resume a simulated S3 upload while the event loop remains responsive.
A browser network trace shows bounded reads for a known path and safe
handling of HTTP 200. The browser build requires no local job database.

The [tests](../typescript/tests/) cover these checks on installed packages.
They pass on macOS on arm64 with Node.js 26 and Chrome 159. One portable suite
runs the vectors against the native module, against WebAssembly in Node.js and
in the browser. It also passed once by hand in Firefox 162 and WebKit, the engine
of Safari. The upload test aborts a transfer after S3 has confirmed a
part, resumes it and compares the archive with the original tree. Another one
kills the process and resumes with new credentials. Cloud tests use loopback
fixtures, never AWS.

Opening a remote archive takes two requests, for its end and its header, and
reading a known file one more. A server that answers with HTTP 200 is
disconnected before its body is read.

## Limits

One stored block of 64 KiB can expand to gigabytes. `gaga-core` therefore calls
`checkpoint` on the source after each decoded chunk of at most 64 KiB. The
command line and the bindings check for cancellation there. WebAssembly also
hands the chunk over and lets the page work, about every 10 ms, because it
decodes on the thread of the page. Set `maxOutputBytes` for untrusted archives.
